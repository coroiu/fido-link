//! Random and damaged input into everything that reads what came over USB or
//! the radio. Nothing may panic; where there is more to say, it is asserted.

#[allow(dead_code)]
mod fake_authenticator;

use std::convert::Infallible;
use std::time::Duration;

use bridge_core::approval;
use bridge_core::companion::{self, decode_answer, decode_request, DongleCompanion, Inbox};
use bridge_core::ctap2::pin_mode::{rewrite_get_info, Check, PinMode, Profile, RewriteError};
use bridge_core::ctap2::{Client, HidTransport, Permissions, Pin, ReportPipe, Token, Transport};
use bridge_core::ctaphid::{
    Command, Exchange, Fragmenter, InitResponse, Packet, Reassembler, Report, Responder,
};
use bridge_core::link::{
    Entropy, EntropyUnavailable, Identity, PairingRecord, PairingStore, KEY_LEN,
};
use bridge_core::pairing::{self, PairingDevice, PairingHost};
use bridge_core::relay::{DongleRelay, FromHost, Outstanding, CHANNELS};
use bridge_core::tunnel::{DongleTunnel, KeyTunnel, Step};
use bridge_core::wire::{Frame, MAX_PACKET_LEN};
use fake_authenticator::{cred, Fake};
use key_unit_logic::ccid::{BulkPipe, Ccid};
use key_unit_logic::relay::{KeyRelay, QUEUE};
use key_unit_logic::usb_desc;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

struct Counter(u64);

impl Entropy for Counter {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        for chunk in out.chunks_mut(8) {
            self.0 += 1;
            let mixed = self.0.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes();
            chunk.copy_from_slice(&mixed[..chunk.len()]);
        }
        Ok(())
    }
}

struct Flash(PairingRecord);

impl PairingStore for Flash {
    type Error = Infallible;

    fn load(&mut self) -> Result<PairingRecord, Infallible> {
        Ok(self.0.clone())
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Infallible> {
        self.0 = record.clone();
        Ok(())
    }
}

fn bytes(max: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..max)
}

/// Damage to a message: cut short, then bytes changed.
#[derive(Clone, Debug)]
struct Damage {
    keep: Option<usize>,
    changes: Vec<(usize, u8)>,
    extra: Vec<u8>,
}

impl Damage {
    fn apply(&self, message: &mut Vec<u8>) {
        if let Some(keep) = self.keep {
            message.truncate(keep % (message.len() + 1));
        }
        for &(at, value) in &self.changes {
            if !message.is_empty() {
                let at = at % message.len();
                message[at] = value;
            }
        }
        message.extend(&self.extra);
    }
}

fn damage() -> impl Strategy<Value = Damage> {
    (
        prop::option::weighted(0.3, any::<usize>()),
        prop::collection::vec((any::<usize>(), any::<u8>()), 0..4),
        prop_oneof![4 => Just(Vec::new()), 1 => bytes(8)],
    )
        .prop_map(|(keep, changes, extra)| Damage {
            keep,
            changes,
            extra,
        })
}

/// Reports that mostly look like CTAPHID, on few channels, so that they meet.
fn report() -> impl Strategy<Value = Report> {
    let cid = prop_oneof![
        4 => 1u32..4,
        1 => Just(0),
        1 => Just(u32::MAX),
        2 => Just(pairing::CHANNEL),
        1 => any::<u32>(),
    ];
    let kind = prop_oneof![
        4 => prop::sample::select(vec![0x81u8, 0x83, 0x86, 0x90, 0x91, 0xbb, 0xbf, 0xc0]),
        3 => 0u8..4,
        1 => any::<u8>(),
    ];
    let len = prop_oneof![4 => 0u16..130, 1 => any::<u16>()];
    (cid, kind, len, any::<[u8; 57]>()).prop_map(|(cid, kind, len, data)| {
        let mut report = [0; 64];
        report[..4].copy_from_slice(&cid.to_be_bytes());
        report[4] = kind;
        report[5..7].copy_from_slice(&len.to_be_bytes());
        report[7..].copy_from_slice(&data);
        report
    })
}

/// Mostly the companion channel, so that messages come together.
fn companion_report() -> impl Strategy<Value = Report> {
    (
        report(),
        prop::bool::weighted(0.8),
        prop_oneof![3 => Just(0xc1u8), 2 => 0u8..2, 1 => any::<u8>()],
        0u8..120,
    )
        .prop_map(|(mut report, ours, kind, len)| {
            if ours {
                report[..4].copy_from_slice(&companion::CHANNEL.to_be_bytes());
                report[4] = kind;
                if kind & 0x80 != 0 {
                    report[5..7].copy_from_slice(&u16::from(len).to_be_bytes());
                    // Version and a small ID, so that answers match.
                    report[7..10].copy_from_slice(&[companion::VERSION, 0, len & 1]);
                }
            }
            report
        })
}

fn reports() -> impl Strategy<Value = Vec<Report>> {
    prop::collection::vec(report(), 0..80)
}

/// A handshake with one of its messages damaged on the way, then junk.
fn handshake_under_damage(step: usize, damage: &Damage, junk: &[Vec<u8>]) {
    let mut entropy = Counter(0);
    let key = Identity::generate(&mut entropy).unwrap();
    let dongle = Identity::generate(&mut entropy).unwrap();
    let secret = [7; KEY_LEN];
    let mut key_tunnel = KeyTunnel::new(Flash(PairingRecord::new(&key, dongle.public(), secret)));
    let mut store = Flash(PairingRecord::new(&dongle, key.public(), secret));
    let mut dongle_tunnel = DongleTunnel::new();

    let mut out = [0; MAX_PACKET_LEN];
    let n = key_tunnel.hello(&mut entropy, &mut out).unwrap();
    let mut message = out[..n].to_vec();
    // Hello, reply, confirm, ack, first data: to the dongle, then to the key.
    for turn in 0..6 {
        let to_dongle = turn % 2 == 0;
        let mut feed = |message: &[u8], out: &mut [u8; MAX_PACKET_LEN]| {
            if to_dongle {
                dongle_tunnel.receive(message, 0, &mut entropy, &mut store, out)
            } else {
                key_tunnel.receive(message, out)
            }
        };
        if turn == step {
            let mut bad = message.clone();
            damage.apply(&mut bad);
            if bad != message {
                let result = feed(&bad, &mut out);
                assert!(result.is_err(), "damaged message taken: {result:?}");
            }
            for junk in junk {
                let result = feed(junk, &mut out);
                assert!(!matches!(result, Ok(Step::Report(_) | Step::Up(_))));
            }
        }
        match feed(&message, &mut out) {
            Ok(Step::Send(n) | Step::Up(n)) => message = out[..n].to_vec(),
            _ => break,
        }
    }
}

/// Real responses of an authenticator, damaged now and then.
struct Damaged {
    fake: Fake,
    /// Applied to responses in turn; `None` lets one through.
    damage: Vec<Option<Damage>>,
    at: usize,
}

impl Transport for Damaged {
    type Error = ();

    fn transact<O>(&mut self, request: &[u8], read: impl FnOnce(&[u8]) -> O) -> Result<O, ()> {
        let mut response = self.fake.handle(request);
        if let Some(Some(damage)) = self.damage.get(self.at % self.damage.len().max(1)) {
            damage.apply(&mut response);
        }
        self.at += 1;
        Ok(read(&response))
    }
}

struct Pipe(std::vec::IntoIter<Report>);

impl ReportPipe for Pipe {
    type Error = ();

    fn send(&mut self, _: &Report) -> Result<(), ()> {
        Ok(())
    }

    fn receive(&mut self, _: u32) -> Result<Option<Report>, ()> {
        Ok(self.0.next())
    }
}

/// A CCID reader that answers with whatever it was given.
struct Reader(std::vec::IntoIter<Vec<u8>>);

impl BulkPipe for Reader {
    type Error = ();

    fn write(&mut self, _: &[u8]) -> Result<(), ()> {
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
        let next = self.0.next().ok_or(())?;
        let n = next.len().min(buf.len());
        buf[..n].copy_from_slice(&next[..n]);
        Ok(n)
    }
}

/// PIN mode for a fake YubiKey, and a token of it.
fn pin_mode() -> (PinMode, Token) {
    let mut client = Client::new(Fake::with_pin("1234"), Counter(0));
    let response = client.transport().handle(&[0x04]);
    let mut out = [0; 256];
    let (mode, _) = rewrite_get_info(Profile::A, &response, &mut out).unwrap();
    let pin = Pin::new("1234").unwrap().hash();
    let token = client
        .pin_token(mode.info(), &pin, Permissions::GET_ASSERTION, Some("a.b"))
        .unwrap();
    (mode, token)
}

/// What is sent on is the whole request rewritten, or nothing.
fn check_pin_mode(mode: &PinMode, token: &Token, request: &[u8]) -> Result<(), TestCaseError> {
    let check = mode.check(request);
    let mut out = [0; 1100];
    match mode.rewrite(request, token, &mut out) {
        Ok(len) => {
            prop_assert!(matches!(check, Check::Verify(_)));
            prop_assert!(len <= request.len() + 37);
            // It reads as a request that has its `pinUvAuthParam`.
            prop_assert_eq!(mode.check(&out[..len]), Check::Forward);
        }
        Err(RewriteError::TooLarge) => prop_assert!(matches!(check, Check::Verify(_))),
        Err(RewriteError::NotToBeVerified) => {
            prop_assert!(matches!(check, Check::Forward | Check::Invalid));
        }
    }
    Ok(())
}

/// The same cases on every run; `PROPTEST_RNG_SEED` picks others.
fn config(cases: u32) -> ProptestConfig {
    let mut config = ProptestConfig::with_cases(cases);
    if config.rng_seed == RngSeed::Random {
        config.rng_seed = RngSeed::Fixed(931_028);
    }
    config
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn radio_messages_into_fresh_tunnels(messages in prop::collection::vec(bytes(120), 0..20)) {
        let mut entropy = Counter(0);
        let identity = Identity::generate(&mut entropy).unwrap();
        let record = PairingRecord::new(&identity, identity.public(), [1; KEY_LEN]);
        let mut key = KeyTunnel::new(Flash(record.clone()));
        let mut dongle = DongleTunnel::new();
        let mut store = Flash(record);
        let mut out = [0; MAX_PACKET_LEN];
        key.hello(&mut entropy, &mut out).unwrap();
        for (now, message) in messages.iter().enumerate() {
            let now = now as u64 * 500;
            let to_dongle = dongle.receive(message, now, &mut entropy, &mut store, &mut out);
            prop_assert!(!matches!(to_dongle, Ok(Step::Report(_) | Step::Up(_))));
            let to_key = key.receive(message, &mut out);
            prop_assert!(!matches!(to_key, Ok(Step::Report(_) | Step::Up(_))));
            let _ = Frame::decode(message);
        }
    }

    #[test]
    fn damaged_radio_messages_are_not_taken(
        step in 0usize..6,
        damage in damage(),
        junk in prop::collection::vec(bytes(120), 0..4),
    ) {
        handshake_under_damage(step, &damage, &junk);
    }

    /// The dongle's USB side and the key unit's radio side.
    #[test]
    fn reports_from_the_computer(
        reports in reports(),
        approval_on in any::<bool>(),
    ) {
        let mut dongle = DongleRelay::new();
        dongle.link_up();
        let mut key = KeyRelay::new();
        key.set_approval(approval_on);
        key.open();
        let mut device = PairingDevice::new();
        let mut store = {
            let mut entropy = Counter(0);
            let identity = Identity::generate(&mut entropy).unwrap();
            Flash(PairingRecord::new(&identity, identity.public(), [1; KEY_LEN]))
        };
        let mut authenticator = Responder::new();
        let mut now = 0;
        for report in &reports {
            now += 100;
            let time = Duration::from_millis(now);
            if pairing::is_pairing(report) {
                device.on_report(report, now, &mut store);
                continue;
            }
            if let FromHost::Forward(_) = dongle.from_host(report) {
                key.from_link(*report, time);
            }
            key.poll(time);
            if let Some(ask) = key.asking() {
                key.decide(ask.id, report[63] & 1 == 0, time);
            }
            let mut handed = 0;
            while let Some(out) = key.next_to_usb(time) {
                for reply in authenticator.handle(&out, now) {
                    if key.from_usb(&reply, time) {
                        dongle.from_key(&reply);
                    }
                }
                handed += 1;
                prop_assert!(handed <= QUEUE);
            }
        }
        prop_assert!(dongle.link_down().count() <= CHANNELS);
    }

    /// The key unit's USB side and the dongle's radio side.
    #[test]
    fn reports_from_the_authenticator(reports in reports(), cid in 1u32..4) {
        let mut dongle = DongleRelay::new();
        let mut key = KeyRelay::new();
        let mut reassembler = Reassembler::<256>::new();
        let mut exchange = Exchange::<256>::new(cid, Command::CBOR);
        let (mut host, _) = PairingHost::start(&mut Counter(0)).unwrap();
        let mut outstanding = Outstanding::new();
        dongle.link_up();
        key.open();
        for report in &reports {
            outstanding.request(report);
            outstanding.response(report);
            dongle.from_key(report);
            key.from_usb(report, Duration::from_secs(1));
            let _ = reassembler.push(report);
            let _ = exchange.on_report(report);
            let _ = host.on_report(report);
            if let Packet::Init { data, .. } = Packet::parse(report) {
                let _ = InitResponse::parse(data);
            }
        }
    }

    /// The pairing answers come from whatever is on the other end of the cable.
    #[test]
    fn pairing_messages_of_any_content(
        answers in prop::collection::vec(bytes(70), 0..4),
    ) {
        let (mut host, _) = PairingHost::start(&mut Counter(0)).unwrap();
        let mut device = PairingDevice::new();
        let mut store = {
            let identity = Identity::generate(&mut Counter(9)).unwrap();
            Flash(PairingRecord::new(&identity, identity.public(), [1; KEY_LEN]))
        };
        let before = store.0.to_bytes();
        for data in &answers {
            for report in Fragmenter::new(pairing::CHANNEL, pairing::COMMAND, data).unwrap() {
                let _ = host.on_report(&report);
                device.on_report(&report, 0, &mut store);
            }
        }
        // No button was pressed.
        prop_assert!(store.0.to_bytes() == before);
    }

    /// Whatever the page and the key unit send, alone or across a dropping
    /// link.
    #[test]
    fn companion_reports(
        reports in prop::collection::vec((companion_report(), any::<u8>()), 0..60),
    ) {
        let mut dongle = DongleCompanion::new();
        dongle.link_up();
        let mut inbox = Inbox::new();
        for (now, (report, what)) in reports.iter().enumerate() {
            let now = now as u64 * 1000;
            match what % 8 {
                0 => { let _ = dongle.link_down(now); }
                1 => dongle.link_up(),
                2..=4 => { let _ = dongle.from_key(report, now); }
                _ => { let _ = dongle.from_page(report, now); }
            }
            if let Some(message) = inbox.push(report) {
                let _ = decode_request(message.as_bytes());
                let _ = decode_answer(message.as_bytes());
            }
        }
        // At most one request was open.
        let _ = dongle.link_down(0);
        prop_assert!(dongle.link_down(0).is_none());
    }

    /// Bytes with a good header get further than noise.
    #[test]
    fn companion_messages(
        version in prop_oneof![8 => Just(companion::VERSION), 1 => any::<u8>()],
        operation in prop_oneof![8 => prop::sample::select(vec![1u8, 2, 3, 0x10, 0x12, 0x20]), 1 => any::<u8>()],
        body in bytes(130),
    ) {
        let message = [&[version, 0, 1, operation], &body[..]].concat();
        if let Ok((id, request)) = decode_request(&message) {
            let encoded = request.encode(id);
            prop_assert_eq!(encoded.as_bytes(), &message[..]);
        }
        let _ = decode_answer(&message);
    }

    #[test]
    fn requests_the_approval_gate_reads(data in bytes(300)) {
        let _ = approval::ctap2(&data);
        let _ = approval::u2f(&data);
    }

    /// CBOR with a map at the front gets further than noise.
    #[test]
    fn damaged_requests_the_approval_gate_reads(command in 0u8..12, damage in damage()) {
        let mut data = vec![command, 0xa3, 0x01, 0x61, b'a', 0x02, 0xa1, 0x62, b'i', b'd',
            0x61, b'b', 0x05, 0xa1, 0x62, b'u', b'p', 0xf4];
        damage.apply(&mut data);
        let _ = approval::ctap2(&data);
    }

    #[test]
    fn any_requests_in_pin_mode(command in 0u8..4, data in bytes(300)) {
        let (mode, token) = pin_mode();
        check_pin_mode(&mode, &token, &data)?;
        check_pin_mode(&mode, &token, &[&[command], &data[..]].concat())?;
    }

    #[test]
    fn damaged_requests_in_pin_mode(make in any::<bool>(), damage in damage()) {
        let (mode, token) = pin_mode();
        // `clientDataHash`, the relying party and `options` with `uv`.
        let mut request = if make {
            [&[0x01, 0xa3, 0x01, 0x58, 0x20][..], &[5; 32],
                &[0x02, 0xa1, 0x62, b'i', b'd', 0x63, b'a', b'.', b'b'],
                &[0x07, 0xa2, 0x62, b'r', b'k', 0xf5, 0x62, b'u', b'v', 0xf5]].concat()
        } else {
            [&[0x02, 0xa3, 0x01, 0x63, b'a', b'.', b'b', 0x02, 0x58, 0x20][..], &[5; 32],
                &[0x05, 0xa1, 0x62, b'u', b'v', 0xf5]].concat()
        };
        prop_assert!(matches!(mode.check(&request), Check::Verify(_)));
        damage.apply(&mut request);
        check_pin_mode(&mode, &token, &request)?;
    }

    #[test]
    fn damaged_get_info_in_pin_mode(damage in damage(), noise in bytes(200)) {
        let mut response = Fake::with_pin("1234").handle(&[0x04]);
        damage.apply(&mut response);
        for response in [response, noise.clone(), [&[0], &noise[..]].concat()] {
            let mut out = [0; 512];
            if let Some((_, len)) = rewrite_get_info(Profile::A, &response, &mut out) {
                prop_assert!(len <= response.len() + 4);
            }
        }
    }

    /// Everything the key unit reads from the YubiKey while managing it.
    #[test]
    fn damaged_authenticator_responses(
        damage in prop::collection::vec(prop::option::weighted(0.3, damage()), 1..12),
        protocol in 1u8..3,
    ) {
        let mut fake = Fake::with_pin("1234");
        fake.protocols = vec![protocol];
        fake.credentials = vec![cred("a.example", "ann", 32), cred("b.example", "bo", 200)];
        let transport = Damaged { fake, damage, at: 0 };
        let mut client = Client::new(transport, Counter(0));
        let Ok(info) = client.get_info() else {
            return Ok(());
        };
        let _ = client.pin_retries(&info);
        let pin = Pin::new("1234").unwrap();
        let permissions = Permissions::CREDENTIAL_MANAGEMENT;
        if let Ok(token) = client.pin_token(&info, &pin.hash(), permissions, None) {
            let _ = client.credentials_metadata(&info, &token);
            let mut rps = Vec::new();
            let _ = client.enumerate_rps(&info, &token, |rp| rps.push(*rp));
            for rp in rps.iter().take(3) {
                let _ = client.enumerate_credentials(&info, &token, &rp.id_hash, |c| {
                    let _ = (c.user_name.as_str(), c.id.as_bytes());
                });
            }
        }
        let _ = client.set_pin(&info, pin);
    }

    #[test]
    fn any_reports_as_a_transaction(reports in reports(), cid in 1u32..4) {
        let mut transport = HidTransport::<_, 256>::new(Pipe(reports.into_iter()), cid);
        for _ in 0..3 {
            let _ = transport.transact(&[4], |response| response.len());
        }
    }

    #[test]
    fn any_usb_descriptors(raw in bytes(200), descriptors in prop::collection::vec(
        (prop::sample::select(vec![2u8, 4, 5, 0x21]), bytes(12)), 0..12,
    )) {
        // Also well formed lengths around random contents.
        let framed: Vec<u8> = descriptors
            .iter()
            .flat_map(|(kind, body)| [&[body.len() as u8 + 2, *kind], &body[..]].concat())
            .collect();
        for bytes in [&raw, &framed] {
            let _ = usb_desc::device(bytes);
            let _ = usb_desc::string(bytes);
            let _ = usb_desc::is_fido(bytes);
            if let Ok(interfaces) = usb_desc::interfaces(bytes) {
                usb_desc::hid_pairs(&interfaces);
            }
        }
    }

    #[test]
    fn any_ccid_answers(
        answers in prop::collection::vec(
            (prop::sample::select(vec![0x80u8, 0x81]), 0u32..64, any::<[u8; 2]>(), bytes(40)),
            0..8,
        ),
        first in prop_oneof![4 => Just(0u8), 1 => any::<u8>()],
    ) {
        // A header like the reader's, with a length that is mostly right.
        let answers: Vec<Vec<u8>> = answers
            .into_iter()
            .enumerate()
            .map(|(i, (kind, length, status, body))| {
                // The second exchange's number is due from the second answer.
                let sequence = first.wrapping_add(i as u8);
                let length = if length < 32 { body.len() as u32 } else { length };
                let mut answer = vec![kind];
                answer.extend(length.to_le_bytes());
                answer.extend([0, sequence, status[0] & 0xc3, status[1], 0]);
                answer.extend(body);
                answer
            })
            .collect();
        let mut card = Ccid::new(Reader(answers.into_iter()));
        let _ = card.power_on();
        let _ = card.transmit(&[0, 0xa4, 4, 0], &mut || {});
        let _ = card.power_off();
    }
}
