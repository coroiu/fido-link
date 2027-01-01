#[allow(dead_code)]
mod fake_authenticator;

use std::collections::VecDeque;

use bridge_core::ctap2::{
    Client, CredentialId, Error, HidError, HidTransport, Info, Permissions, Pin, PinError,
    PinRetries, Protocol, ReportPipe, Status, Token, Transport, MAX_REPORTS,
};
use bridge_core::ctaphid::{
    error_packet, keepalive_packet, Capabilities, Command, ErrorCode, ExchangeError, Fragmenter,
    InitResponse, KeepaliveStatus, Packet, Report,
};
use bridge_core::link::{Entropy, EntropyUnavailable};
use fake_authenticator::{cred, sha, Fake, Pipe};

const CM: Permissions = Permissions::CREDENTIAL_MANAGEMENT;

/// Predictable, and different on every draw.
struct TestEntropy(u8);

impl Entropy for TestEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        self.0 = self.0.wrapping_add(1);
        out.fill(self.0);
        Ok(())
    }
}

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&mut self, _: &mut [u8]) -> Result<(), EntropyUnavailable> {
        Err(EntropyUnavailable)
    }
}

type TestClient = Client<Fake, TestEntropy>;

fn client(fake: Fake) -> (TestClient, Info) {
    let mut client = Client::new(fake, TestEntropy(0));
    let info = client.get_info().unwrap();
    (client, info)
}

/// The same fake for protocol one, protocol two and a CTAP 2.0 key without a
/// list.
fn every_protocol() -> [(Fake, Protocol); 3] {
    let with = |protocols: &[u8]| Fake {
        protocols: protocols.to_vec(),
        ..Fake::new()
    };
    [
        (with(&[1]), Protocol::One),
        (with(&[2, 1]), Protocol::Two),
        (with(&[]), Protocol::One),
    ]
}

fn pin(pin: &str) -> Pin<'_> {
    Pin::new(pin).unwrap()
}

fn token(client: &mut TestClient, info: &Info) -> Token {
    client
        .pin_token(info, &pin("1234").hash(), CM, None)
        .unwrap()
}

fn names(client: &mut TestClient, info: &Info, token: &Token) -> Vec<(String, Vec<String>)> {
    let mut rps = Vec::new();
    client
        .enumerate_rps(info, token, |rp| rps.push(*rp))
        .unwrap();
    rps.iter()
        .map(|rp| {
            let mut users = Vec::new();
            client
                .enumerate_credentials(info, token, &rp.id_hash, |c| {
                    users.push(c.user_name.as_str().to_string())
                })
                .unwrap();
            (rp.id.as_str().to_string(), users)
        })
        .collect()
}

#[test]
fn get_info_reads_what_management_needs() {
    let (_, info) = client(Fake::new());
    assert_eq!(info.aaguid, [0xaa; 16]);
    assert!(info.versions.u2f_v2 && info.versions.fido_2_1 && !info.versions.fido_2_0);
    assert_eq!(info.client_pin, Some(false));
    assert!(info.pin_uv_auth_token && info.cred_mgmt && !info.cred_mgmt_preview);
    assert_eq!(info.protocol, Some(Protocol::Two));
    assert_eq!(info.min_pin_length, 4);
    assert_eq!(info.max_msg_size, 1024);
    assert_eq!(info.firmware_version, Some(0x0005_0403));
    assert_eq!(info.uv, None);
}

#[test]
fn unknown_protocols_are_passed_over() {
    for (list, expected) in [
        (vec![9, 1], Some(Protocol::One)),
        (vec![1, 2], Some(Protocol::One)),
        (vec![9], None),
    ] {
        let (mut client, info) = client(Fake {
            protocols: list,
            ..Fake::new()
        });
        assert_eq!(info.protocol, expected);
        if expected.is_none() {
            assert_eq!(client.pin_retries(&info), Err(Error::Unsupported));
        }
    }
}

#[test]
fn set_change_and_use_a_pin() {
    for (fake, protocol) in every_protocol() {
        let (mut client, info) = client(fake);
        client.set_pin(&info, pin("1234")).unwrap();
        assert_eq!(
            client.set_pin(&info, pin("5678")),
            Err(Error::Status(Status::PIN_AUTH_INVALID))
        );
        let info = client.get_info().unwrap();
        assert_eq!(info.client_pin, Some(true));

        // Longest PIN there is, and not ASCII.
        let long = format!("{}ab\u{e9}", "x".repeat(59));
        assert_eq!(long.len(), 63);
        client
            .change_pin(&info, &pin("1234").hash(), pin(&long))
            .unwrap();
        let got = client
            .pin_token(&info, &pin(&long).hash(), CM, None)
            .unwrap();
        assert_eq!(got.protocol(), protocol);
        // The authenticator accepts it, so both hold the same token.
        client.credentials_metadata(&info, &got).unwrap();
        assert_eq!(client.transport().token_scope(), Some((0x04, None)));
    }
}

#[test]
fn wrong_pins_count_down_block_and_reset() {
    let (mut client, info) = client(Fake::with_pin("1234"));
    let wrong = pin("0000").hash();
    let attempt = |client: &mut TestClient| {
        client
            .pin_token(&info, &wrong, CM, None)
            .map(|_| ())
            .unwrap_err()
    };
    for expected in [
        Status::PIN_INVALID,
        Status::PIN_INVALID,
        Status::PIN_AUTH_BLOCKED,
        Status::PIN_AUTH_BLOCKED,
    ] {
        assert_eq!(attempt(&mut client), Error::Status(expected));
    }
    assert_eq!(
        client.pin_retries(&info),
        Ok(PinRetries {
            retries: 5,
            power_cycle_needed: true
        })
    );
    client.transport().power_cycle();
    // The right PIN restores the count.
    token(&mut client, &info);
    assert_eq!(client.pin_retries(&info).unwrap().retries, 8);

    for _ in 0..2 {
        client.transport().power_cycle();
        for _ in 0..3 {
            attempt(&mut client);
        }
    }
    client.transport().power_cycle();
    attempt(&mut client);
    assert_eq!(attempt(&mut client), Error::Status(Status::PIN_BLOCKED));
    assert_eq!(client.pin_retries(&info).unwrap().retries, 0);

    client.reset().unwrap();
    assert_eq!(client.get_info().unwrap().client_pin, Some(false));
    assert_eq!(client.pin_retries(&info).unwrap().retries, 8);
}

#[test]
fn a_wrong_current_pin_does_not_change_it() {
    let (mut client, info) = client(Fake::with_pin("1234"));
    assert_eq!(
        client.change_pin(&info, &pin("0000").hash(), pin("5678")),
        Err(Error::Status(Status::PIN_INVALID))
    );
    token(&mut client, &info);
}

#[test]
fn a_short_new_pin_is_not_sent() {
    let (mut client, info) = client(Fake {
        min_pin_length: 6,
        ..Fake::new()
    });
    assert_eq!(
        client.set_pin(&info, pin("12345")),
        Err(Error::Pin(PinError::TooShort))
    );
    assert_eq!(client.transport().log, [(0x04, 0)]);
    client.set_pin(&info, pin("123456")).unwrap();
}

#[test]
fn a_forced_pin_change_is_reported() {
    let (mut client, info) = client(Fake {
        force_pin_change: true,
        ..Fake::with_pin("1234")
    });
    assert!(info.force_pin_change);
    let result = client.pin_token(&info, &pin("1234").hash(), CM, None);
    assert_eq!(
        result.map(|_| ()),
        Err(Error::Status(Status::PIN_POLICY_VIOLATION))
    );
    client
        .change_pin(&info, &pin("1234").hash(), pin("5678"))
        .unwrap();
}

#[test]
fn permissions_and_rp_id_reach_the_authenticator() {
    let (mut client, info) = client(Fake::with_pin("1234"));
    let permissions = Permissions::GET_ASSERTION;
    let narrow = client
        .pin_token(&info, &pin("1234").hash(), permissions, Some("webauthn.io"))
        .unwrap();
    assert_eq!(
        client.transport().token_scope(),
        Some((0x02, Some("webauthn.io")))
    );
    assert_eq!(
        client.credentials_metadata(&info, &narrow),
        Err(Error::Status(Status::PIN_AUTH_INVALID))
    );
}

fn populated(mut fake: Fake) -> Fake {
    fake.pin = Fake::with_pin("1234").pin;
    fake.credentials = vec![
        cred("example.com", "alice", 64),
        cred("example.com", "bob", 128),
        cred("webauthn.io", "carol", 256),
    ];
    fake
}

#[test]
fn list_and_delete_credentials() {
    let preview = Fake {
        preview: true,
        protocols: vec![1],
        ..Fake::new()
    };
    let fakes = every_protocol()
        .into_iter()
        .map(|(fake, _)| fake)
        .filter(|fake| !fake.protocols.is_empty())
        .chain([preview]);
    for fake in fakes {
        let command = if fake.preview { 0x41 } else { 0x0a };
        let (mut client, info) = client(populated(fake));
        let token = token(&mut client, &info);
        let metadata = client.credentials_metadata(&info, &token).unwrap();
        assert_eq!((metadata.existing, metadata.max_remaining), (3, 20));
        assert_eq!(
            names(&mut client, &info, &token),
            [
                ("example.com".into(), vec!["alice".into(), "bob".into()]),
                ("webauthn.io".into(), vec!["carol".into()]),
            ]
        );
        assert!(client.transport().log.contains(&(command, 5)));

        let mut found = Vec::new();
        client
            .enumerate_credentials(&info, &token, &sha(b"webauthn.io"), |c| found.push(*c))
            .unwrap();
        assert_eq!(found[0].id.as_bytes().len(), 256);
        assert_eq!(found[0].user_id.as_bytes(), b"carol");
        assert_eq!(found[0].display_name.as_str(), "carol");
        assert_eq!(found[0].cred_protect, Some(1));

        client
            .delete_credential(&info, &token, &found[0].id)
            .unwrap();
        assert_eq!(
            client.delete_credential(&info, &token, &found[0].id),
            Err(Error::Status(Status::NO_CREDENTIALS))
        );
        assert_eq!(names(&mut client, &info, &token).len(), 1);
    }
}

#[test]
fn a_ctap_2_0_key_gets_the_old_token_command() {
    let (mut client, info) = client(Fake {
        preview: true,
        protocols: vec![1],
        ..Fake::with_pin("1234")
    });
    assert!(info.cred_mgmt_preview && !info.pin_uv_auth_token && info.versions.fido_2_1_pre);
    client
        .pin_token(&info, &pin("1234").hash(), CM, Some("example.com"))
        .unwrap();
    assert_eq!(client.transport().log.last(), Some(&(0x06, 5)));
    assert_eq!(client.transport().token_scope(), Some((0x03, None)));
}

#[test]
fn an_empty_key_lists_nothing() {
    for empty_list_is_ok in [false, true] {
        let (mut client, info) = client(Fake {
            empty_list_is_ok,
            ..Fake::with_pin("1234")
        });
        let token = token(&mut client, &info);
        assert_eq!(names(&mut client, &info, &token), []);
        client
            .enumerate_credentials(&info, &token, &[0; 32], |_| panic!("none"))
            .unwrap();
    }
}

#[test]
fn a_long_name_is_cut_at_a_character() {
    let mut fake = Fake::with_pin("1234");
    fake.credentials = vec![cred("example.com", &"\u{e9}".repeat(32), 32)];
    fake.credentials[0].user_name = format!("a{}", "\u{e9}".repeat(40));
    let (mut client, info) = client(fake);
    let token = token(&mut client, &info);
    let users = names(&mut client, &info, &token).remove(0).1;
    assert_eq!(users[0], format!("a{}", "\u{e9}".repeat(31)));
}

#[test]
fn an_oversized_credential_id_is_an_error() {
    let mut fake = Fake::with_pin("1234");
    fake.credentials = vec![cred("example.com", "alice", 257)];
    let (mut client, info) = client(fake);
    let token = token(&mut client, &info);
    let result = client.enumerate_credentials(&info, &token, &sha(b"example.com"), |_| {});
    assert_eq!(result, Err(Error::TooLong));
    assert!(CredentialId::new(&[0; 257]).is_none());
}

#[test]
fn missing_features_are_unsupported() {
    let (mut client, info) = client(Fake {
        cred_mgmt: false,
        ..Fake::with_pin("1234")
    });
    let refused = client.pin_token(&info, &pin("1234").hash(), CM, None);
    assert_eq!(
        refused.map(|_| ()),
        Err(Error::Status(Status::UNAUTHORIZED_PERMISSION))
    );
    let token = client
        .pin_token(&info, &pin("1234").hash(), Permissions::GET_ASSERTION, None)
        .unwrap();
    assert_eq!(
        client.enumerate_rps(&info, &token, |_| {}),
        Err(Error::Unsupported)
    );

    let no_pin_support = Info {
        client_pin: None,
        ..info
    };
    assert_eq!(
        client.set_pin(&no_pin_support, pin("1234")),
        Err(Error::Unsupported)
    );
}

#[test]
fn no_entropy_sends_no_secret() {
    let mut client = Client::new(Fake::with_pin("1234"), NoEntropy);
    let info = client.get_info().unwrap();
    let result = client.pin_token(&info, &pin("1234").hash(), CM, None);
    assert_eq!(result.map(|_| ()), Err(Error::EntropyUnavailable));
    assert_eq!(client.transport().log, [(0x04, 0), (0x06, 2)]);
}

#[test]
fn pins_are_checked_and_never_printed() {
    let error = |s: &str| Pin::new(s).unwrap_err();
    assert_eq!(error("123"), PinError::TooShort);
    // Four bytes, two code points.
    assert_eq!(error("\u{e9}\u{e9}"), PinError::TooShort);
    assert_eq!(error(&"1".repeat(64)), PinError::TooLong);
    assert_eq!(error("1234\0"), PinError::Nul);
    assert_eq!(format!("{:?}", pin("7391")), "Pin(..)");
    assert_eq!(format!("{:?}", pin("7391").hash()), "PinHash(..)");
    let (mut client, info) = client(Fake::with_pin("1234"));
    assert_eq!(format!("{:?}", token(&mut client, &info)), "Token(..)");
}

/// Answers with fixed bytes.
struct Canned(Vec<u8>);

impl Transport for Canned {
    type Error = ();

    fn transact<O>(&mut self, _: &[u8], read: impl FnOnce(&[u8]) -> O) -> Result<O, ()> {
        Ok(read(&self.0))
    }
}

#[test]
fn damaged_responses_are_errors_not_panics() {
    let (_, info) = client(Fake::new());
    let mut fake = Fake::new();
    let good = fake.handle(&[0x04]);
    for end in 0..good.len() {
        let mut client = Client::new(Canned(good[..end].to_vec()), TestEntropy(0));
        assert_eq!(client.get_info(), Err(Error::Malformed), "cut at {end}");
    }
    for garbage in [
        &[0x00][..],
        &[0x00, 0xbf, 0xff],
        &[0x00, 0x80],
        &[0x00, 0xbb, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        // A key twice.
        &[0x00, 0xa2, 0x05, 0x01, 0x05, 0x01],
    ] {
        let mut client = Client::new(Canned(garbage.to_vec()), TestEntropy(0));
        assert_eq!(client.get_info(), Err(Error::Malformed));
        assert_eq!(client.pin_retries(&info), Err(Error::Malformed));
        assert_eq!(
            client.set_pin(&info, pin("1234")),
            Err(Error::Malformed),
            "key agreement"
        );
    }
}

/// A key agreement key off the curve must not reach ECDH.
#[test]
fn an_invalid_authenticator_key_is_rejected() {
    let mut response = vec![0x00, 0xa1, 0x01, 0xa5, 0x01, 0x02, 0x03, 0x38, 0x18];
    response.extend([0x20, 0x01, 0x21, 0x58, 0x20]);
    response.extend([1; 32]);
    response.extend([0x22, 0x58, 0x20]);
    response.extend([1; 32]);
    let (_, info) = client(Fake::new());
    let mut client = Client::new(Canned(response), TestEntropy(0));
    assert_eq!(client.set_pin(&info, pin("1234")), Err(Error::Malformed));
}

type HidClient = Client<HidTransport<Pipe, 2048>, TestEntropy>;

fn hid(pipe: Pipe) -> HidClient {
    let cid = pipe.cid;
    Client::new(HidTransport::new(pipe, cid), TestEntropy(0))
}

#[test]
fn management_over_hid_reports() {
    let mut pipe = Pipe::new(populated(Fake::new()));
    pipe.keepalives = 3;
    let mut client = hid(pipe);
    let info = client.get_info().unwrap();
    let token = client
        .pin_token(&info, &pin("1234").hash(), CM, None)
        .unwrap();
    let mut rps = 0;
    client.enumerate_rps(&info, &token, |_| rps += 1).unwrap();
    assert_eq!(rps, 2);
    let mut found = Vec::new();
    client
        .enumerate_credentials(&info, &token, &sha(b"webauthn.io"), |c| found.push(c.id))
        .unwrap();
    // Longer than one report in both directions.
    client.delete_credential(&info, &token, &found[0]).unwrap();
    client.reset().unwrap();
}

#[test]
fn a_cancelled_request_reports_it() {
    let mut pipe = Pipe::new(Fake::new());
    pipe.keepalives = 3;
    pipe.cancel_on_keepalive = true;
    let mut client = hid(pipe);
    assert_eq!(client.reset(), Err(Error::Status(Status::KEEPALIVE_CANCEL)));
    assert_eq!(client.transport().pipe().cancels, 1);
}

#[test]
fn silence_and_endless_keepalives_time_out() {
    for keepalives in [0, MAX_REPORTS as usize + 1] {
        let mut pipe = Pipe::new(Fake::new());
        pipe.silent = keepalives == 0;
        pipe.keepalives = keepalives;
        let mut client = hid(pipe);
        assert_eq!(client.reset(), Err(Error::Transport(HidError::Timeout)));
        assert_eq!(client.transport().pipe().cancels, 1);
        client.transport().pipe().silent = false;
        client.transport().pipe().keepalives = 0;
        client.get_info().unwrap();
    }
}

/// What a [`Scripted`] pipe does with one `receive`.
enum Step {
    Report(Report),
    Silence,
    Broken,
}

/// Each message sent releases the next batch of reads.
#[derive(Default)]
struct Scripted {
    batches: VecDeque<Vec<Step>>,
    inbox: VecDeque<Step>,
    /// Command of every message sent.
    sent: Vec<Command>,
}

impl ReportPipe for Scripted {
    type Error = ();

    fn send(&mut self, report: &Report) -> Result<(), ()> {
        if let Packet::Init { command, .. } = Packet::parse(report) {
            self.sent.push(command);
            // CANCEL gets no reply of its own.
            if command != Command::CANCEL {
                self.inbox
                    .extend(self.batches.pop_front().unwrap_or_default());
            }
        }
        Ok(())
    }

    fn receive(&mut self, _: u32) -> Result<Option<Report>, ()> {
        match self.inbox.pop_front() {
            Some(Step::Report(report)) => Ok(Some(report)),
            Some(Step::Silence) | None => Ok(None),
            Some(Step::Broken) => Err(()),
        }
    }
}

const CID: u32 = 7;

fn message(command: Command, data: &[u8]) -> Vec<Step> {
    Fragmenter::new(CID, command, data)
        .unwrap()
        .map(Step::Report)
        .collect()
}

/// The reply to the `n`th resynchronization.
fn init_reply(n: u64) -> Vec<Step> {
    let reply = InitResponse {
        nonce: n.to_be_bytes(),
        channel: CID,
        protocol_version: 2,
        device_version: [0; 3],
        capabilities: Capabilities::default(),
    };
    message(Command::INIT, &reply.encode())
}

fn scripted(batches: Vec<Vec<Step>>) -> HidTransport<Scripted, 256> {
    let pipe = Scripted {
        batches: batches.into(),
        ..Scripted::default()
    };
    HidTransport::new(pipe, CID)
}

fn status(transport: &mut HidTransport<Scripted, 256>) -> Result<Vec<u8>, HidError<()>> {
    transport.transact(&[0x07], <[u8]>::to_vec)
}

#[test]
fn every_failed_transaction_is_cancelled() {
    let mut bad_keepalive = keepalive_packet(CID, KeepaliveStatus::UP_NEEDED);
    bad_keepalive[6] = 2;
    let cases = [
        (vec![Step::Silence], HidError::Timeout),
        (vec![Step::Broken], HidError::Pipe(())),
        (
            vec![Step::Report(bad_keepalive)],
            HidError::Exchange(ExchangeError::Malformed),
        ),
        (
            vec![Step::Report(error_packet(CID, ErrorCode::CHANNEL_BUSY))],
            HidError::Exchange(ExchangeError::Device(ErrorCode::CHANNEL_BUSY)),
        ),
        (
            message(Command::PING, &[]),
            HidError::Exchange(ExchangeError::UnexpectedCommand(Command::PING)),
        ),
    ];
    for (steps, expected) in cases {
        let mut transport = scripted(vec![steps]);
        assert_eq!(status(&mut transport), Err(expected));
        assert_eq!(transport.pipe().sent, [Command::CBOR, Command::CANCEL]);
    }
}

#[test]
fn a_late_answer_is_not_the_next_requests() {
    // A keepalive and a success, short or several reports long, that only
    // show up once the channel is being resynchronized.
    for late in [&[0][..], &[0; 200]] {
        let mut resync = vec![Step::Report(keepalive_packet(
            CID,
            KeepaliveStatus::UP_NEEDED,
        ))];
        resync.extend(message(Command::CBOR, late));
        resync.extend(init_reply(1));
        let mut transport = scripted(vec![
            vec![Step::Silence],
            resync,
            message(Command::CBOR, &[0x30]),
            message(Command::CBOR, &[0x31]),
        ]);
        assert_eq!(status(&mut transport), Err(HidError::Timeout));
        assert_eq!(status(&mut transport), Ok(vec![0x30]));
        // Back in step: no second INIT.
        assert_eq!(status(&mut transport), Ok(vec![0x31]));
        assert_eq!(
            transport.pipe().sent,
            [
                Command::CBOR,
                Command::CANCEL,
                Command::INIT,
                Command::CBOR,
                Command::CBOR
            ]
        );
    }
}

#[test]
fn nothing_is_sent_until_the_channel_is_resynchronized() {
    let mut old = init_reply(1);
    old.extend(message(Command::CBOR, &[0]));
    old.extend(init_reply(2));
    let mut transport = scripted(vec![
        vec![Step::Silence],
        // No reply to the first INIT.
        vec![Step::Silence],
        old,
        message(Command::CBOR, &[0x30]),
    ]);
    assert_eq!(status(&mut transport), Err(HidError::Timeout));
    assert_eq!(status(&mut transport), Err(HidError::NotSynchronized));
    assert_eq!(
        transport.pipe().sent,
        [Command::CBOR, Command::CANCEL, Command::INIT]
    );
    // The first INIT's reply, arriving now, is not the second's.
    assert_eq!(status(&mut transport), Ok(vec![0x30]));
}
