//! The companion channel: its bytes, the dongle's rule and the way through the
//! sealed tunnel. `.planning/decisions/2026-12-31-companion-channel.md`.
//!
//! `vectors/companion.txt` is what the page's JavaScript is tested against.
//! After a deliberate change of the format:
//! `UPDATE_VECTORS=1 cargo test --test companion`.

use std::convert::Infallible;
use std::fmt::Write as _;

use bridge_core::companion::{
    decode_answer, decode_request, Answer, DongleCompanion, FromPage, Inbox, Info, Message,
    Refused, Reports, Request, Status, Wifi, ANSWER_TIMEOUT_MS, ASKING_TIMEOUT_MS, CHANNEL,
    COMMAND, MAX_LEN,
};
use bridge_core::ctaphid::{Fragmenter, Report};
use bridge_core::link::{
    Entropy, EntropyUnavailable, Identity, PairingRecord, PairingStore, KEY_LEN,
};
use bridge_core::tunnel::{DongleTunnel, KeyTunnel, Step};
use bridge_core::wire::{Frame, MAX_FRAME_LEN, MAX_PACKET_LEN};

fn requests() -> Vec<(&'static str, Request)> {
    let wifi = |ssid: &[u8], password: &[u8]| Request::SetWifi(Wifi::new(ssid, password).unwrap());
    vec![
        ("get-info", Request::GetInfo),
        ("set-brightness", Request::SetBrightness(70)),
        ("set-brightness-automatic", Request::SetBrightness(0)),
        ("set-screen-off", Request::SetScreenOff(300)),
        ("approval-on", Request::ApprovalOn),
        ("range-lock-on", Request::RangeLockOn),
        ("set-wifi", wifi(b"Home net", b"correct horse")),
        ("set-wifi-open", wifi(b"Cafe", b"")),
        ("set-wifi-longest", wifi(&[b'n'; 32], &[b'p'; 63])),
        ("clear-wifi", Request::ClearWifi),
        ("approval-off", Request::ApprovalOff),
        ("range-lock-off", Request::RangeLockOff),
    ]
}

fn full_info() -> Info {
    let mut info = Info::new("0.1.0 abc1234");
    info.approval = true;
    info.range_lock = true;
    info.wifi_set = true;
    info.battery_percent = Some(83);
    info.rssi_dbm = Some(-61);
    info.screen_off_s = 30;
    info
}

fn answers() -> Vec<(String, Answer)> {
    let mut all = vec![
        ("info".into(), Answer::info(0x1234, full_info())),
        ("info-unknown".into(), Answer::info(2, Info::new(""))),
        (
            "info-longest".into(),
            Answer::info(3, Info::new(&"v".repeat(40))),
        ),
    ];
    for status in Status::ALL {
        // `ApprovalOn`'s, so that `Ok` has no body.
        let name = format!("status-{status:?}").to_lowercase();
        all.push((name, Answer::new(0x1234, 0x10, status)));
    }
    all
}

/// Requests that cannot be read, as bytes.
fn malformed() -> Vec<(&'static str, Vec<u8>, Status)> {
    use Status::{BadRequest, Unsupported};
    let message = |op: u8, body: &[u8]| [&[1, 0x12, 0x34, op], body].concat();
    let wifi = |ssid: &[u8], password: &[u8]| {
        let mut body = vec![ssid.len() as u8];
        body.extend_from_slice(ssid);
        body.push(password.len() as u8);
        body.extend_from_slice(password);
        message(0x12, &body)
    };
    vec![
        ("empty", vec![], BadRequest),
        ("no-operation", vec![1, 0x12, 0x34], BadRequest),
        ("unknown-version", vec![2, 0x12, 0x34, 0x01], Unsupported),
        ("unknown-operation", message(0x7f, &[]), Unsupported),
        ("body-where-none", message(0x01, &[0]), BadRequest),
        ("brightness-missing", message(0x02, &[]), BadRequest),
        ("brightness-over-100", message(0x02, &[101]), BadRequest),
        ("screen-off-short", message(0x03, &[30]), BadRequest),
        ("screen-off-long", message(0x03, &[0, 30, 0]), BadRequest),
        ("wifi-no-body", message(0x12, &[]), BadRequest),
        ("wifi-name-cut", message(0x12, &[5, b'a']), BadRequest),
        (
            "wifi-no-password-length",
            message(0x12, &[1, b'a']),
            BadRequest,
        ),
        ("wifi-empty-name", wifi(b"", b"password"), BadRequest),
        ("wifi-long-name", wifi(&[b'n'; 33], b"password"), BadRequest),
        ("wifi-short-password", wifi(b"a", b"1234567"), BadRequest),
        ("wifi-long-password", wifi(b"a", &[b'p'; 64]), BadRequest),
        ("wifi-unprintable-name", wifi(b"a\n", b""), BadRequest),
        (
            "wifi-unprintable-password",
            wifi(b"a", &[0xc3; 8]),
            BadRequest,
        ),
        (
            "wifi-trailing",
            [wifi(b"a", b""), vec![0]].concat(),
            BadRequest,
        ),
    ]
}

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".into();
    }
    bytes.iter().fold(String::new(), |mut out, b| {
        write!(out, "{b:02x}").unwrap();
        out
    })
}

fn reports_of(message: &Message) -> Vec<Report> {
    message.reports().into_iter().flatten().collect()
}

fn vectors() -> String {
    let mut out = String::from(
        "# Written by tests/companion.rs. One vector a line:\n\
         # kind, name, message in hex (`-` if empty), then its reports, or for\n\
         # `malformed` the status code it is answered with.\n",
    );
    let mut line = |kind: &str, name: &str, message: &Message| {
        let reports: Vec<String> = reports_of(message).iter().map(|r| hex(r)).collect();
        let message = hex(message.as_bytes());
        writeln!(out, "{kind} {name} {message} {}", reports.join(" ")).unwrap();
    };
    for (name, request) in requests() {
        line("request", name, &request.encode(0x1234));
    }
    for (name, answer) in answers() {
        line("answer", &name, &answer.encode());
    }
    for (name, message, status) in malformed() {
        writeln!(out, "malformed {name} {} {}", hex(&message), status as u8).unwrap();
    }
    out
}

#[test]
fn the_checked_in_vectors_are_current() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/companion.txt");
    let want = vectors();
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        std::fs::write(path, &want).unwrap();
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), want);
}

/// Through the reports, as either board reads them.
fn carried(message: &Message) -> Message {
    let mut inbox = Inbox::new();
    let mut got = None;
    for report in reports_of(message) {
        assert!(got.is_none());
        got = inbox.push(&report);
    }
    got.unwrap()
}

#[test]
fn every_operation_and_answer_survives_its_reports() {
    for (name, request) in requests() {
        let message = carried(&request.encode(0xbeef));
        assert_eq!(
            decode_request(message.as_bytes()),
            Ok((0xbeef, request)),
            "{name}"
        );
    }
    for (name, answer) in answers() {
        let message = carried(&answer.encode());
        assert_eq!(decode_answer(message.as_bytes()), Some(answer), "{name}");
    }
}

#[test]
fn malformed_requests_are_refused_with_their_status() {
    for (name, message, status) in malformed() {
        let refused = decode_request(&message).expect_err(name);
        assert_eq!(refused.status, status, "{name}");
        let (id, operation) = match message[..] {
            [_, hi, lo, operation, ..] => (u16::from_be_bytes([hi, lo]), operation),
            _ => (0, 0),
        };
        assert_eq!(
            refused,
            Refused {
                id,
                operation,
                status
            },
            "{name}"
        );
    }
}

#[test]
fn a_password_is_not_in_debug_output() {
    let request = Request::SetWifi(Wifi::new(b"net", b"hunter2hunter2").unwrap());
    let text = format!("{request:?}");
    assert!(text.contains("net") && !text.contains("hunter"), "{text}");
}

#[test]
fn the_newest_message_wins_over_an_unfinished_one() {
    let long = Request::SetWifi(Wifi::new(&[b'n'; 32], &[b'p'; 63]).unwrap()).encode(1);
    let mut inbox = Inbox::new();
    assert!(inbox.push(&reports_of(&long)[0]).is_none());
    let short = inbox.push(&reports_of(&Request::GetInfo.encode(2))[0]);
    assert_eq!(
        decode_request(short.unwrap().as_bytes()),
        Ok((2, Request::GetInfo))
    );
    // The rest of the first one is nothing now.
    assert!(inbox.push(&reports_of(&long)[1]).is_none());
}

#[test]
fn other_channels_commands_and_lengths_are_not_messages() {
    let mut inbox = Inbox::new();
    let data = [1, 0, 1, 1];
    for (channel, command) in [(1, COMMAND), (CHANNEL, bridge_core::pairing::COMMAND)] {
        for report in Fragmenter::new(channel, command, &data).unwrap() {
            assert!(inbox.push(&report).is_none());
        }
    }
    for report in Fragmenter::new(CHANNEL, COMMAND, &[0; MAX_LEN + 1]).unwrap() {
        assert!(inbox.push(&report).is_none());
    }
}

fn request(id: u16) -> Report {
    reports_of(&Request::ApprovalOn.encode(id))[0]
}

fn answer(id: u16, status: Status) -> Report {
    reports_of(&Answer::new(id, 0x10, status).encode())[0]
}

/// The answer in what goes to the page.
fn read(reports: Reports) -> (u16, Status) {
    let mut inbox = Inbox::new();
    let message = reports
        .into_iter()
        .flatten()
        .find_map(|r| inbox.push(&r))
        .unwrap();
    let answer = decode_answer(message.as_bytes()).unwrap();
    (answer.id, answer.status)
}

fn page(dongle: &mut DongleCompanion, id: u16, now: u64) -> Option<(u16, Status)> {
    match dongle.from_page(&request(id), now) {
        FromPage::Forward(_) => None,
        FromPage::Answer(reports) => Some(read(reports)),
        FromPage::Nothing => panic!("nothing"),
    }
}

fn up() -> DongleCompanion {
    let mut dongle = DongleCompanion::new();
    dongle.link_up();
    dongle
}

#[test]
fn without_a_key_unit_the_dongle_answers_itself() {
    let mut dongle = DongleCompanion::new();
    assert_eq!(page(&mut dongle, 1, 0), Some((1, Status::NoKeyUnit)));
}

#[test]
fn a_two_report_request_is_forwarded_whole() {
    let mut dongle = up();
    let message = Request::SetWifi(Wifi::new(&[b'n'; 32], &[b'p'; 63]).unwrap()).encode(4);
    let reports = reports_of(&message);
    assert_eq!(dongle.from_page(&reports[0], 0), FromPage::Nothing);
    assert_eq!(
        dongle.from_page(&reports[1], 0),
        FromPage::Forward(message.reports())
    );
}

#[test]
fn one_request_at_a_time() {
    let mut dongle = up();
    assert_eq!(page(&mut dongle, 1, 0), None);
    assert_eq!(page(&mut dongle, 2, 0), Some((2, Status::Busy)));
    // An answer to another request is dropped.
    assert_eq!(dongle.from_key(&answer(2, Status::Ok), 0), None);
    let asking = dongle.from_key(&answer(1, Status::Asking), 0).unwrap();
    assert_eq!(read(asking), (1, Status::Asking));
    assert_eq!(page(&mut dongle, 3, 0), Some((3, Status::Busy)));
    let done = dongle.from_key(&answer(1, Status::Ok), 0).unwrap();
    assert_eq!(read(done), (1, Status::Ok));
    assert_eq!(dongle.from_key(&answer(1, Status::Ok), 0), None);
    assert_eq!(page(&mut dongle, 4, 0), None);
}

#[test]
fn a_dropped_link_gives_one_no_key_unit_and_the_late_answer_is_dropped() {
    let mut dongle = up();
    assert_eq!(page(&mut dongle, 7, 0), None);
    assert_eq!(read(dongle.link_down(1).unwrap()), (7, Status::NoKeyUnit));
    assert_eq!(dongle.link_down(2), None);
    assert_eq!(dongle.from_key(&answer(7, Status::Ok), 3), None);
    dongle.link_up();
    assert_eq!(dongle.from_key(&answer(7, Status::Ok), 4), None);
    assert_eq!(dongle.link_down(5), None);
}

#[test]
fn a_key_unit_that_never_answers_does_not_stay_busy() {
    let mut dongle = up();
    assert_eq!(page(&mut dongle, 1, 0), None);
    let last = ANSWER_TIMEOUT_MS - 1;
    assert_eq!(page(&mut dongle, 2, last), Some((2, Status::Busy)));
    assert_eq!(page(&mut dongle, 3, ANSWER_TIMEOUT_MS), None);
    assert_eq!(
        dongle.from_key(&answer(1, Status::Ok), ANSWER_TIMEOUT_MS),
        None
    );
    assert_eq!(dongle.link_down(2 * ANSWER_TIMEOUT_MS), None);
}

#[test]
fn a_question_is_waited_for_longer() {
    let mut dongle = up();
    assert_eq!(page(&mut dongle, 1, 0), None);
    assert!(dongle.from_key(&answer(1, Status::Asking), 10).is_some());
    let last = 10 + ASKING_TIMEOUT_MS - 1;
    assert_eq!(page(&mut dongle, 2, last), Some((2, Status::Busy)));
    assert!(dongle.from_key(&answer(1, Status::Denied), last).is_some());
}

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

#[test]
fn a_companion_frame_crosses_the_sealed_tunnel_both_ways_and_is_no_report() {
    let mut entropy = Counter(0);
    let key = Identity::generate(&mut entropy).unwrap();
    let dongle = Identity::generate(&mut entropy).unwrap();
    let mut key_tunnel = KeyTunnel::new(Flash(PairingRecord::new(
        &key,
        dongle.public(),
        [7; KEY_LEN],
    )));
    let mut store = Flash(PairingRecord::new(&dongle, key.public(), [7; KEY_LEN]));
    let mut dongle_tunnel = DongleTunnel::new();

    let mut out = [0; MAX_PACKET_LEN];
    let mut reply = [0; MAX_PACKET_LEN];
    let report = request(1);
    assert_eq!(dongle_tunnel.seal_companion(&report, &mut out), None);
    assert_eq!(key_tunnel.seal_companion(&report, &mut out), None);

    let n = key_tunnel.hello(&mut entropy, &mut out).unwrap();
    let step = dongle_tunnel.receive(&out[..n], 0, &mut entropy, &mut store, &mut reply);
    let Ok(Step::Send(n)) = step else {
        panic!("{step:?}")
    };
    let Ok(Step::Send(n)) = key_tunnel.receive(&reply[..n], &mut out) else {
        panic!("confirm")
    };
    let step = dongle_tunnel.receive(&out[..n], 0, &mut entropy, &mut store, &mut reply);
    let Ok(Step::Up(n)) = step else {
        panic!("{step:?}")
    };
    let Ok(Step::Up(n)) = key_tunnel.receive(&reply[..n], &mut out) else {
        panic!("up")
    };
    dongle_tunnel
        .receive(&out[..n], 0, &mut entropy, &mut store, &mut reply)
        .unwrap();

    let n = dongle_tunnel.seal_companion(&report, &mut out).unwrap();
    assert_eq!(
        key_tunnel.receive(&out[..n], &mut reply),
        Ok(Step::Companion(report))
    );
    let n = key_tunnel.seal_companion(&report, &mut out).unwrap();
    assert_eq!(
        dongle_tunnel.receive(&out[..n], 0, &mut entropy, &mut store, &mut reply),
        Ok(Step::Companion(report))
    );
    // Sealed: the frame is not there to be read on the radio.
    let mut plain = [0; MAX_FRAME_LEN];
    let plain = Frame::Companion(report).encode(&mut plain);
    let n = key_tunnel.seal_companion(&report, &mut out).unwrap();
    assert!(!out[..n].windows(16).any(|w| w == &plain[..16]));
    assert_eq!(Frame::decode(&out[..n]).ok(), None);
}
