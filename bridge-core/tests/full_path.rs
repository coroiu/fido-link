//! The whole path of a report on the PC: computer, `DongleRelay`,
//! `DongleTunnel`, a radio that loses, repeats and damages, `KeyTunnel`,
//! `KeyRelay` and a fake key, with disconnects, late replies and re-pairing.
//!
//! The queues and the order of calls follow `dongle/src/{ble,relay}.rs` and
//! `key-unit/src/ble.rs`.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::time::Duration;

use bridge_core::ctaphid::{
    error_packet, keepalive_packet, Command, ErrorCode, Fragmenter, KeepaliveStatus, Reassembler,
    Report, FRAME_TIMEOUT_MS,
};
use bridge_core::link::{Entropy, EntropyUnavailable, PairingRecord, PairingStore};
use bridge_core::pairing::{HostStep, PairingDevice, PairingHost, Reports};
use bridge_core::relay::{DongleRelay, FromHost};
use bridge_core::tunnel::{DongleTunnel, Fault, KeyTunnel, Step, KEY_HANDSHAKE_TIMEOUT_MS};
use bridge_core::wire::MAX_PACKET_LEN;
use key_unit_logic::relay::KeyRelay;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

const CHANNELS: usize = 3;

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

#[derive(Default)]
struct Flash(Option<PairingRecord>);

impl PairingStore for Flash {
    type Error = Infallible;

    fn load(&mut self) -> Result<PairingRecord, Infallible> {
        // `expect`: every rig is paired before the radio is used.
        Ok(self.0.clone().expect("paired"))
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Infallible> {
        self.0 = Some(record.clone());
        Ok(())
    }
}

/// Pairs over the cable.
fn pair(entropy: &mut Counter) -> (Flash, Flash) {
    let (mut host, begin) = PairingHost::start(entropy).unwrap();
    let mut device = PairingDevice::new();
    let mut dongle = Flash::default();
    let mut to_host: Vec<Report> = Vec::new();
    let feed = |device: &mut PairingDevice, dongle: &mut Flash, reports: Reports| {
        let mut back = Vec::new();
        for report in reports.into_iter().flatten() {
            if let Some(reply) = device.on_report(&report, 100, dongle) {
                back.extend(reply.reports.into_iter().flatten());
            }
        }
        back
    };
    to_host.extend(feed(&mut device, &mut dongle, begin));
    for (now, button) in [(0, false), (10, true), (50, true)] {
        if let Some(reply) = device.tick(now, button, entropy) {
            to_host.extend(reply.reports.into_iter().flatten());
        }
    }
    let mut at = 0;
    while at < to_host.len() {
        match host.on_report(&to_host[at]).unwrap() {
            HostStep::Commit(commit) => {
                let back = feed(&mut device, &mut dongle, commit);
                to_host.extend(back);
            }
            HostStep::Paired(record) => return (Flash(Some(record)), dongle),
            HostStep::Pending | HostStep::PressButton => {}
        }
        at += 1;
    }
    panic!("pairing did not finish");
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Passes the approval gate.
    Info,
    /// Has to be approved.
    Assert,
    Ping,
}

/// The data of request number `tag`, unlike that of any other.
fn request_data(kind: Kind, tag: u32, pad: usize) -> Vec<u8> {
    let mut body = tag.to_be_bytes().to_vec();
    body.resize(4 + pad, 0x5A);
    match kind {
        Kind::Ping => body,
        Kind::Info => [vec![0x04], body].concat(),
        Kind::Assert => {
            // {1: "example.com", 7: body}
            let mut data = vec![0x02, 0xa2, 0x01, 0x6b];
            data.extend(b"example.com");
            data.extend([0x07, 0x59]);
            data.extend(u16::try_from(body.len()).unwrap().to_be_bytes());
            data.extend(body);
            data
        }
    }
}

fn command_of(kind: Kind) -> Command {
    match kind {
        Kind::Ping => Command::PING,
        Kind::Info | Kind::Assert => Command::CBOR,
    }
}

struct Channel {
    cid: u32,
    /// The request the computer waits for.
    awaiting: Option<(Kind, Vec<u8>)>,
    reassembler: Reassembler<1024>,
}

/// An authenticator that works on one request at a time and answers it with
/// the request's own data: a `PING` at once, a `CBOR` request when told to,
/// with keepalives until then.
#[derive(Default)]
struct FakeKey {
    reassembler: Reassembler<1024>,
    busy: Option<(u32, Command, Vec<u8>)>,
    to_host: VecDeque<Report>,
    last_packet: u64,
    last_keepalive: u64,
    /// Data of the requests taken in whole.
    taken: Vec<Vec<u8>>,
}

impl FakeKey {
    /// The frame timeout: a message whose rest does not come is given up.
    fn tick(&mut self, now: u64) {
        if let Some((cid, _, _)) = self.busy {
            if now.saturating_sub(self.last_keepalive) >= 100 {
                self.last_keepalive = now;
                let status = KeepaliveStatus::PROCESSING;
                self.to_host.push_back(keepalive_packet(cid, status));
            }
        }
        if now.saturating_sub(self.last_packet) < u64::from(FRAME_TIMEOUT_MS) {
            return;
        }
        if let Some(cid) = self.reassembler.pending_cid() {
            self.reassembler.reset();
            self.to_host
                .push_back(error_packet(cid, ErrorCode::MSG_TIMEOUT));
        }
    }

    fn receive(&mut self, report: &Report, now: u64) {
        self.last_packet = now;
        let message = match self.reassembler.push(report) {
            Ok(Some(message)) => message,
            Ok(None) => return,
            Err(e) => return self.to_host.push_back(error_packet(e.cid, e.code)),
        };
        let (cid, command, data) = (message.cid, message.command, message.data.to_vec());
        let working_on = self.busy.as_ref().map(|b| b.0);
        match command {
            Command::CANCEL => {
                if working_on == Some(cid) {
                    self.busy = None;
                    self.reply(cid, Command::CBOR, &[0x2d]);
                }
            }
            _ if working_on.is_some() => self
                .to_host
                .push_back(error_packet(cid, ErrorCode::CHANNEL_BUSY)),
            Command::PING => {
                self.taken.push(data.clone());
                self.reply(cid, command, &data);
            }
            _ => {
                self.taken.push(data.clone());
                self.busy = Some((cid, command, data));
            }
        }
    }

    fn reply(&mut self, cid: u32, command: Command, data: &[u8]) {
        self.to_host
            .extend(Fragmenter::new(cid, command, data).unwrap());
    }

    /// Finishes the request.
    fn work(&mut self) {
        if let Some((cid, command, data)) = self.busy.take() {
            self.reply(cid, command, &[&[0], &data[..]].concat());
        }
    }
}

struct Rig {
    now: u64,
    entropy: Counter,
    dongle: DongleRelay,
    dongle_tunnel: DongleTunnel,
    dongle_store: Flash,
    key: KeyRelay,
    key_tunnel: KeyTunnel<Flash>,
    key_deadline: u64,
    connected: bool,
    /// Which ends have yet to notice that the connection is gone.
    key_stale: bool,
    dongle_stale: bool,
    to_dongle: VecDeque<Vec<u8>>,
    to_key: VecDeque<Vec<u8>>,
    /// Everything ever put on the air, and which way.
    air: Vec<(bool, Vec<u8>)>,
    /// Sealed messages that have given a report.
    opened: HashSet<Vec<u8>>,
    channels: Vec<Channel>,
    /// Reports the computer has yet to write.
    outbox: VecDeque<Report>,
    yubikey: FakeKey,
    tag: u32,
    /// Every request the computer made, and whether the user has allowed it.
    made: Vec<(Kind, Vec<u8>, bool)>,
    /// Successful responses the computer got.
    answered: usize,
}

impl Rig {
    fn new() -> Self {
        let mut entropy = Counter(0);
        let (key_store, dongle_store) = pair(&mut entropy);
        let mut key = KeyRelay::new();
        key.open();
        Self {
            now: 10_000,
            entropy,
            dongle: DongleRelay::new(),
            dongle_tunnel: DongleTunnel::new(),
            dongle_store,
            key,
            key_tunnel: KeyTunnel::new(key_store),
            key_deadline: 0,
            connected: false,
            key_stale: false,
            dongle_stale: false,
            to_dongle: VecDeque::new(),
            to_key: VecDeque::new(),
            air: Vec::new(),
            opened: HashSet::new(),
            channels: (1..=CHANNELS as u32)
                .map(|cid| Channel {
                    cid,
                    awaiting: None,
                    reassembler: Reassembler::new(),
                })
                .collect(),
            outbox: VecDeque::new(),
            yubikey: FakeKey::default(),
            tag: 0,
            made: Vec::new(),
            answered: 0,
        }
    }

    fn time(&self) -> Duration {
        Duration::from_millis(self.now)
    }

    fn up(&self) -> bool {
        self.connected && self.key_tunnel.is_up() && self.dongle.is_up()
    }

    fn on_air(&mut self, to_dongle: bool, message: &[u8]) {
        if !self.connected {
            return;
        }
        self.air.push((to_dongle, message.to_vec()));
        if to_dongle {
            self.to_dongle.push_back(message.to_vec());
        } else {
            self.to_key.push_back(message.to_vec());
        }
    }

    /// The key unit's `to_link`.
    fn key_sends(&mut self, report: Report) {
        let mut out = [0; MAX_PACKET_LEN];
        if let Some(n) = self.key_tunnel.seal(&report, &mut out) {
            self.on_air(true, &out[..n]);
        }
    }

    fn computer_receives(&mut self, report: Report) {
        let channel = self
            .channels
            .iter_mut()
            .find(|c| report.starts_with(&c.cid.to_be_bytes()))
            .expect("a report for a channel nobody has");
        let message = match channel.reassembler.push(&report) {
            Ok(Some(message)) => message,
            Ok(None) => return,
            // A response cut off by a lost report: the computer gives up.
            Err(_) => {
                channel.awaiting = None;
                return;
            }
        };
        match message.command {
            Command::KEEPALIVE => {}
            Command::ERROR => channel.awaiting = None,
            command => {
                if command == Command::CBOR && message.data.first() != Some(&0) {
                    // Refused, denied, cancelled or timed out.
                    assert_eq!(message.data.len(), 1);
                    channel.awaiting = None;
                    return;
                }
                let (kind, data) = channel
                    .awaiting
                    .take()
                    .expect("an answer to a request that is over");
                assert_eq!(command, command_of(kind), "the wrong kind of answer");
                let echoed = match kind {
                    Kind::Ping => message.data,
                    Kind::Info | Kind::Assert => &message.data[1..],
                };
                assert_eq!(echoed, data, "the answer to another request");
                self.answered += 1;
            }
        }
    }

    /// A new request on a channel that has none.
    fn request(&mut self, channel: usize, kind: Kind, pad: usize) {
        if self.channels[channel].awaiting.is_some() {
            return;
        }
        self.tag += 1;
        let data = request_data(kind, self.tag, pad);
        let cid = self.channels[channel].cid;
        self.outbox
            .extend(Fragmenter::new(cid, command_of(kind), &data).unwrap());
        self.made.push((kind, data.clone(), false));
        self.channels[channel].awaiting = Some((kind, data));
        self.channels[channel].reassembler.reset();
    }

    fn cancel(&mut self, channel: usize) {
        let cid = self.channels[channel].cid;
        self.outbox
            .extend(Fragmenter::new(cid, Command::CANCEL, &[]).unwrap());
    }

    fn computer_writes(&mut self) {
        let Some(report) = self.outbox.pop_front() else {
            return;
        };
        match self.dongle.from_host(&report) {
            FromHost::Forward(dropped) => {
                if let Some(error) = dropped {
                    self.computer_receives(error);
                }
                let mut out = [0; MAX_PACKET_LEN];
                let n = self.dongle_tunnel.seal(&report, &mut out);
                let n = n.expect("the relay is up only while the tunnel is");
                self.on_air(false, &out[..n]);
            }
            FromHost::Refuse(Some(error)) => self.computer_receives(error),
            FromHost::Refuse(None) => {}
        }
    }

    fn dongle_receives(&mut self) {
        let Some(message) = self.to_dongle.pop_front() else {
            return;
        };
        let mut out = [0; MAX_PACKET_LEN];
        match self.dongle_tunnel.receive(
            &message,
            self.now,
            &mut self.entropy,
            &mut self.dongle_store,
            &mut out,
        ) {
            Ok(Step::Report(report)) => {
                assert!(self.opened.insert(message), "a message was taken twice");
                if self.dongle.from_key(&report) {
                    self.computer_receives(report);
                }
            }
            Ok(Step::Send(n)) => self.on_air(false, &out[..n]),
            Ok(Step::Up(n)) => {
                self.on_air(false, &out[..n]);
                self.dongle.link_up();
            }
            Ok(Step::Nothing) | Err(Fault::Ignored | Fault::Restart) => {}
            Err(Fault::Broken) => self.disconnect(),
        }
    }

    fn key_receives(&mut self) {
        let Some(message) = self.to_key.pop_front() else {
            return;
        };
        let mut out = [0; MAX_PACKET_LEN];
        match self.key_tunnel.receive(&message, &mut out) {
            Ok(Step::Report(report)) => {
                assert!(self.opened.insert(message), "a message was taken twice");
                if let Some(error) = self.key.from_link(report, self.time()) {
                    self.key_sends(error);
                }
            }
            Ok(Step::Send(n) | Step::Up(n)) => self.on_air(true, &out[..n]),
            Ok(Step::Nothing) | Err(Fault::Ignored) => {}
            Err(Fault::Broken | Fault::Restart) => self.disconnect(),
        }
    }

    fn disconnect(&mut self) {
        if !self.connected {
            return;
        }
        self.connected = false;
        self.key_stale = true;
        self.dongle_stale = true;
        self.to_dongle.clear();
        self.to_key.clear();
    }

    fn key_notices(&mut self) {
        if !std::mem::take(&mut self.key_stale) {
            return;
        }
        self.key_tunnel.reset();
        self.key.link_down(self.time());
    }

    fn dongle_notices(&mut self) {
        if !std::mem::take(&mut self.dongle_stale) {
            return;
        }
        self.dongle_tunnel = DongleTunnel::new();
        let errors: Vec<Report> = self.dongle.link_down().collect();
        for error in errors {
            self.computer_receives(error);
        }
    }

    fn connect(&mut self) {
        if self.connected || self.key_stale || self.dongle_stale {
            return;
        }
        self.connected = true;
        self.key_deadline = self.now + KEY_HANDSHAKE_TIMEOUT_MS;
        let mut out = [0; MAX_PACKET_LEN];
        let n = self
            .key_tunnel
            .hello(&mut self.entropy, &mut out)
            .expect("a hello");
        self.on_air(true, &out[..n]);
    }

    /// One turn of the key unit's loop.
    fn poll(&mut self) {
        self.yubikey.tick(self.now);
        if let Some(report) = self.key.poll(self.time()) {
            self.key_sends(report);
        }
        if self.connected && !self.key_tunnel.is_up() && self.now >= self.key_deadline {
            self.disconnect();
        }
    }

    fn decide(&mut self, allow: bool) {
        let Some(ask) = self.key.asking() else {
            return;
        };
        if allow {
            // Which request is on the screen is not said; all outstanding ones
            // may have been allowed.
            for made in &mut self.made {
                made.2 = true;
            }
        }
        if let Some(report) = self.key.decide(ask.id, allow, self.time()) {
            self.key_sends(report);
        }
    }

    fn yubikey_reads(&mut self) {
        if let Some(report) = self.key.next_to_usb(self.time()) {
            self.yubikey.receive(&report, self.now);
        }
    }

    fn yubikey_replies(&mut self) {
        let Some(report) = self.yubikey.to_host.pop_front() else {
            return;
        };
        if self.key.from_usb(&report, self.time()) {
            self.key_sends(report);
        }
    }

    fn replug_yubikey(&mut self) {
        let errors = self.key.close();
        for error in errors {
            self.key_sends(error);
        }
        self.yubikey.reassembler.reset();
        self.yubikey.busy = None;
        self.yubikey.to_host.clear();
        self.key.open();
    }

    /// Returns the key unit's end of the old pairing.
    fn repair(&mut self) -> KeyTunnel<Flash> {
        // The cable to the dongle takes the authenticator's place.
        self.replug_yubikey();
        let (key, dongle) = pair(&mut self.entropy);
        self.disconnect();
        self.dongle_store = dongle;
        self.key_notices();
        std::mem::replace(&mut self.key_tunnel, KeyTunnel::new(key))
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Request(channel, kind, pad) => self.request(channel, kind, pad),
            Op::Cancel(channel) => self.cancel(channel),
            Op::Pump(times) => {
                for _ in 0..times {
                    self.pump();
                }
            }
            Op::ComputerWrites => self.computer_writes(),
            Op::DongleReceives => self.dongle_receives(),
            Op::KeyReceives => self.key_receives(),
            Op::YubikeyReads => self.yubikey_reads(),
            Op::YubikeyReplies => self.yubikey_replies(),
            Op::Work => self.yubikey.work(),
            Op::Decide(allow) => self.decide(allow),
            Op::Disconnect => self.disconnect(),
            Op::KeyNotices => self.key_notices(),
            Op::DongleNotices => self.dongle_notices(),
            Op::Connect => self.connect(),
            Op::Wait(ms) => self.wait(ms),
            // Not while a request is half way across: see
            // `a_half_read_request_is_answered_when_the_key_goes`.
            Op::Replug if self.outbox.is_empty() && self.to_key.is_empty() => {
                self.replug_yubikey();
            }
            Op::Replug => {}
            Op::Repair => {
                self.repair();
            }
            Op::Lose(to_dongle) => {
                self.queue(to_dongle).pop_front();
            }
            Op::Damage(to_dongle, at, bit) => {
                if let Some(message) = self.queue(to_dongle).front_mut() {
                    let at = at % message.len();
                    message[at] ^= 1 << bit;
                }
            }
            Op::Replay(which) => {
                if self.connected && !self.air.is_empty() {
                    let (to_dongle, message) = self.air[which % self.air.len()].clone();
                    self.queue(to_dongle).push_back(message);
                }
            }
        }
    }

    /// Time passes, and with it the USB side goes on.
    fn wait(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now = end.min(self.now + 100);
            self.poll();
            self.yubikey_reads();
            while !self.yubikey.to_host.is_empty() {
                self.yubikey_replies();
            }
        }
    }

    fn queue(&mut self, to_dongle: bool) -> &mut VecDeque<Vec<u8>> {
        if to_dongle {
            &mut self.to_dongle
        } else {
            &mut self.to_key
        }
    }

    /// Everything that can move, moves once.
    fn pump(&mut self) {
        self.poll();
        self.computer_writes();
        self.key_receives();
        self.yubikey_reads();
        self.yubikey_replies();
        self.dongle_receives();
    }

    /// What may never happen, whatever the radio did.
    fn check(&self) {
        for data in &self.yubikey.taken {
            let made = self.made.iter().find(|m| &m.1 == data);
            let (kind, _, allowed) = made.expect("the key was given what nobody asked");
            assert!(
                *kind != Kind::Assert || *allowed,
                "an unapproved sign-in reached the key"
            );
        }
        let mut seen = HashSet::new();
        for data in &self.yubikey.taken {
            assert!(seen.insert(data), "the key was given a request twice");
        }
    }

    /// Ends the trouble and lets everything settle.
    fn heal(&mut self) {
        for turn in 0..2000 {
            self.key_notices();
            self.dongle_notices();
            self.connect();
            self.pump();
            self.decide(true);
            self.yubikey.work();
            // Past the frame and drain timeouts and the handshake's.
            if turn % 4 == 0 {
                self.now += 100;
            }
        }
        assert!(self.up(), "the link did not come back");
    }

    /// After the trouble, every channel must work again.
    fn every_channel_works(&mut self) {
        for channel in &mut self.channels {
            channel.awaiting = None;
        }
        for channel in 0..CHANNELS {
            let before = self.answered;
            self.request(channel, Kind::Assert, 100);
            for _ in 0..40 {
                self.pump();
                self.decide(true);
                self.yubikey.work();
            }
            assert_eq!(self.answered, before + 1, "channel {channel} is stuck");
        }
    }
}

#[derive(Clone, Debug)]
enum Op {
    Request(usize, Kind, usize),
    Cancel(usize),
    Pump(u8),
    ComputerWrites,
    DongleReceives,
    KeyReceives,
    YubikeyReads,
    YubikeyReplies,
    Work,
    Decide(bool),
    Disconnect,
    KeyNotices,
    DongleNotices,
    Connect,
    Wait(u64),
    Replug,
    Repair,
    Lose(bool),
    Damage(bool, usize, u8),
    Replay(usize),
}

/// Everything a link that only ever delivers in order, or breaks, can do.
fn sound_op() -> impl Strategy<Value = Op> {
    let kind = prop_oneof![Just(Kind::Info), Just(Kind::Assert), Just(Kind::Ping)];
    prop_oneof![
        8 => (0..CHANNELS, kind, 0usize..150).prop_map(|(c, k, p)| Op::Request(c, k, p)),
        2 => (0..CHANNELS).prop_map(Op::Cancel),
        20 => (1u8..8).prop_map(Op::Pump),
        6 => Just(Op::ComputerWrites),
        6 => Just(Op::DongleReceives),
        6 => Just(Op::KeyReceives),
        4 => Just(Op::YubikeyReads),
        4 => Just(Op::YubikeyReplies),
        4 => Just(Op::Work),
        4 => any::<bool>().prop_map(Op::Decide),
        3 => Just(Op::Disconnect),
        3 => Just(Op::KeyNotices),
        3 => Just(Op::DongleNotices),
        4 => Just(Op::Connect),
        4 => (1u64..4000).prop_map(Op::Wait),
        1 => Just(Op::Replug),
        1 => Just(Op::Repair),
    ]
}

fn hostile_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        30 => sound_op(),
        1 => any::<bool>().prop_map(Op::Lose),
        1 => (any::<bool>(), 0usize..100, 0u8..8).prop_map(|(d, a, b)| Op::Damage(d, a, b)),
        2 => any::<usize>().prop_map(Op::Replay),
    ]
}

/// A rig with the link up.
fn connected() -> Rig {
    let mut rig = Rig::new();
    rig.connect();
    for _ in 0..8 {
        rig.pump();
    }
    assert!(rig.up());
    rig
}

fn run(ops: &[Op]) -> Rig {
    let mut rig = connected();
    for op in ops {
        rig.apply(op);
        rig.check();
    }
    rig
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
    #![proptest_config(config(192))]

    /// Disconnects, late replies, cancels, unplugging and re-pairing: every
    /// request is answered or refused, never with another's answer.
    #[test]
    fn a_link_that_breaks_leaves_no_request_hanging(
        ops in prop::collection::vec(sound_op(), 0..150),
    ) {
        let mut rig = run(&ops);
        rig.heal();
        rig.check();
        for channel in &rig.channels {
            prop_assert_eq!(&channel.awaiting, &None, "channel {} is left waiting", channel.cid);
        }
        rig.every_channel_works();
    }

    /// Also lost, damaged and replayed radio messages.
    #[test]
    fn a_hostile_radio_gets_nothing_through_twice_or_to_the_wrong_request(
        ops in prop::collection::vec(hostile_op(), 0..150),
    ) {
        let mut rig = run(&ops);
        rig.heal();
        rig.check();
        rig.every_channel_works();
    }
}

#[test]
fn a_request_of_each_kind_crosses_the_whole_path() {
    let mut rig = connected();
    for (i, kind) in [Kind::Info, Kind::Assert, Kind::Ping]
        .into_iter()
        .enumerate()
    {
        rig.request(0, kind, 150);
        for _ in 0..40 {
            rig.pump();
            rig.decide(true);
            rig.yubikey.work();
        }
        assert_eq!(rig.answered, i + 1);
    }
    rig.check();
}

#[test]
fn a_late_reply_after_a_reconnect_is_dropped_and_the_next_request_answered() {
    let mut rig = connected();
    rig.request(0, Kind::Info, 10);
    for _ in 0..5 {
        rig.pump();
    }
    assert!(rig.yubikey.busy.is_some());
    rig.disconnect();
    rig.key_notices();
    rig.dongle_notices();
    assert_eq!(rig.channels[0].awaiting, None);
    rig.connect();
    // Only the radio moves: the cancel has not reached the key.
    for _ in 0..4 {
        rig.key_receives();
        rig.dongle_receives();
    }
    assert!(rig.up());
    // The old answer is ready now, with the next request already owed on the
    // same channel.
    rig.yubikey.work();
    rig.request(0, Kind::Info, 10);
    for _ in 0..20 {
        rig.pump();
        rig.yubikey.work();
    }
    assert_eq!(rig.answered, 1);
    rig.check();
}

/// With approval on, `KeyRelay` keeps a request's first packets in the gate
/// without counting it as owed, so `close` and `hold` drop it without an error
/// and the computer waits until it gives up.
#[test]
#[ignore = "known gap in key-unit-logic, see fido-link-931.28"]
fn a_half_read_request_is_answered_when_the_key_goes() {
    let mut rig = connected();
    rig.request(0, Kind::Info, 100);
    rig.pump();
    rig.replug_yubikey();
    rig.heal();
    assert_eq!(rig.channels[0].awaiting, None);
}

#[test]
fn old_messages_are_no_good_after_pairing_again() {
    let mut rig = connected();
    rig.request(0, Kind::Info, 100);
    for _ in 0..20 {
        rig.pump();
        rig.yubikey.work();
    }
    assert_eq!(rig.answered, 1);
    let old = rig.air.len();
    let taken = rig.yubikey.taken.len();

    let mut old_key_unit = rig.repair();
    // The dongle has forgotten the pairing before this one.
    let mut out = [0; MAX_PACKET_LEN];
    let n = old_key_unit.hello(&mut rig.entropy, &mut out).unwrap();
    let hello = out[..n].to_vec();
    let answer = DongleTunnel::new().receive(
        &hello,
        rig.now,
        &mut rig.entropy,
        &mut rig.dongle_store,
        &mut out,
    );
    assert_eq!(answer, Err(Fault::Ignored));
    rig.dongle_notices();
    rig.connect();
    for _ in 0..8 {
        rig.pump();
    }
    assert!(rig.up());
    for which in 0..old {
        rig.apply(&Op::Replay(which));
        for _ in 0..4 {
            rig.apply(&Op::KeyNotices);
            rig.apply(&Op::DongleNotices);
            rig.apply(&Op::Connect);
            rig.pump();
        }
    }
    assert_eq!((rig.answered, rig.yubikey.taken.len()), (1, taken));
    rig.heal();
    rig.every_channel_works();
}
