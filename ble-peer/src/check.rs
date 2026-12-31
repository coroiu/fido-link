//! The computer side: finds the dongle's FIDO interface and checks what comes
//! back through it.

use std::error::Error;
use std::thread::sleep;
use std::time::{Duration, Instant};

use ble_peer::FAKE_VERSION;
use bridge_core::ctaphid::{
    init_request, Command, ErrorCode, Event, Exchange, ExchangeError, Fragmenter, InitResponse,
    Report, BROADCAST_CID, REPORT_LEN,
};
use bridge_core::link::PairingStore;
use bridge_core::pairing::{HostStep, PairError, PairingHost, Refusal, Reports};
use hidapi::{HidApi, HidDevice};

use crate::local::{self, Urandom};

/// The dongle's test identifiers.
const VID: u16 = 0x1209;
const PID: u16 = 0x0001;
const USAGE_PAGE: u16 = 0xf1d0;
/// Long enough for `serve` to reconnect and send its late reply.
const RECONNECT: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(700);
/// Longer than the transaction needs at any connection interval.
const WAIT: Duration = Duration::from_secs(3);
/// Longer than the dongle waits for its button.
const PAIR_WAIT: Duration = Duration::from_secs(35);

/// What the other side is doing.
#[derive(Clone, Copy)]
pub enum Case {
    /// `serve` is connected.
    Relay,
    /// Nothing is connected.
    NoKey,
    /// `serve --silent`.
    Silent,
    /// `serve --drop`.
    Drop,
    /// `serve --late`, started afresh.
    Late,
}

/// Pairs with the dongle over USB, as the key unit does, and keeps the record.
/// With `press` false the button must be left alone: the dongle has to refuse.
pub fn pair(press: bool) -> Result<()> {
    let dongle = Dongle::open()?;
    let (mut host, begin) =
        PairingHost::start(&mut Urandom).map_err(|_| "no random numbers on this computer")?;
    dongle.send_all(begin)?;
    let deadline = Instant::now() + PAIR_WAIT;
    let mut report = [0; REPORT_LEN];
    let mut asked = false;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        if dongle.0.read_timeout(&mut report, ms)? != REPORT_LEN {
            continue;
        }
        match host.on_report(&report) {
            Ok(HostStep::Pending) => {}
            Ok(HostStep::PressButton) => {
                if !asked && press {
                    println!(">>> Press and release BOOT on the dongle now (30 s)");
                } else if !asked {
                    println!(">>> Do NOT press BOOT: waiting 30 s for the dongle to refuse");
                }
                asked = true;
            }
            Ok(HostStep::Commit(reports)) => dongle.send_all(reports)?,
            Ok(HostStep::Paired(record)) => {
                if !press {
                    return Err("FAIL paired (was BOOT pressed?)".into());
                }
                local::open()?
                    .save(&record)
                    .map_err(|e| format!("could not store the pairing: {e:?}"))?;
                println!("PASS paired; record in {}", local::dir()?.display());
                return Ok(());
            }
            Err(PairError::Refused(Refusal::NoButton)) if !press && asked => {
                println!("PASS refused without the button");
                return Ok(());
            }
            Err(e) => return Err(format!("FAIL pairing: {e:?}").into()),
        }
    }
    Err("FAIL pairing: no answer from the dongle".into())
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// `Ok(None)` is silence. The inner error is the device's or a framing one.
type Answer = Option<std::result::Result<Vec<u8>, ExchangeError>>;

struct Dongle(HidDevice);

impl Dongle {
    fn open() -> Result<Self> {
        let api = HidApi::new()?;
        let info = api
            .device_list()
            .find(|d| d.vendor_id() == VID && d.product_id() == PID && d.usage_page() == USAGE_PAGE)
            .ok_or("no dongle FIDO interface found")?;
        let device = info.open_device(&api)?;
        let dongle = Self(device);
        dongle.drain()?;
        Ok(dongle)
    }

    /// Discards replies left from earlier runs.
    fn drain(&self) -> Result<()> {
        let mut report = [0; REPORT_LEN];
        while self.0.read_timeout(&mut report, 50)? > 0 {}
        Ok(())
    }

    fn send_all(&self, reports: Reports) -> Result<()> {
        reports.iter().flatten().try_for_each(|r| self.send(r))
    }

    fn send(&self, report: &Report) -> Result<()> {
        // A leading zero: the interface has no report IDs.
        let mut out = [0; REPORT_LEN + 1];
        out[1..].copy_from_slice(report);
        self.0.write(&out)?;
        Ok(())
    }

    fn answer(&self, cid: u32, command: Command) -> Result<Answer> {
        let mut exchange: Exchange = Exchange::new(cid, command);
        let deadline = Instant::now() + WAIT;
        let mut report = [0; REPORT_LEN];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
            if self.0.read_timeout(&mut report, ms)? != REPORT_LEN {
                continue;
            }
            match exchange.on_report(&report) {
                Ok(Event::Response(data)) => return Ok(Some(Ok(data.to_vec()))),
                Ok(Event::Pending | Event::Keepalive(_)) => {}
                Err(e) => return Ok(Some(Err(e))),
            }
        }
        Ok(None)
    }

    fn request(&self, cid: u32, command: Command, data: &[u8]) -> Result<Answer> {
        for report in Fragmenter::new(cid, command, data).map_err(|_| "too long")? {
            self.send(&report)?;
        }
        self.answer(cid, command)
    }

    /// Allocates a channel.
    fn init(&self) -> Result<Answer> {
        self.send(&init_request(BROADCAST_CID, &[0x5a; 8]))?;
        self.answer(BROADCAST_CID, Command::INIT)
    }
}

fn expect(what: &str, got: &Answer, ok: bool) -> Result<()> {
    if ok {
        println!("PASS {what}");
        Ok(())
    } else {
        // Only test data passes here.
        Err(format!("FAIL {what}: {got:02x?}").into())
    }
}

fn device_error(got: &Answer, code: ErrorCode) -> bool {
    *got == Some(Err(ExchangeError::Device(code)))
}

fn init_response(got: &Answer) -> Option<InitResponse> {
    InitResponse::parse(got.as_ref()?.as_ref().ok()?)
}

pub fn run(case: Case) -> Result<()> {
    let dongle = Dongle::open()?;
    let init = dongle.init()?;
    match case {
        Case::NoKey => {
            return expect(
                "INIT refused without a key unit",
                &init,
                device_error(&init, ErrorCode::OTHER),
            );
        }
        Case::Silent => return expect("INIT goes unanswered", &init, init.is_none()),
        Case::Relay | Case::Drop | Case::Late => {}
    }
    let reply = init_response(&init);
    // The dongle answering on its own has another version.
    let relayed = reply.is_some_and(|r| r.device_version == FAKE_VERSION);
    expect("INIT answered by the fake key", &init, relayed)?;
    let cid = reply.ok_or("no channel")?.channel;

    let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
    if let Case::Drop = case {
        let got = dongle.request(cid, Command::PING, &data[..10])?;
        return expect(
            "a lost link is reported",
            &got,
            device_error(&got, ErrorCode::OTHER),
        );
    }

    if let Case::Late = case {
        return late(&dongle, cid);
    }

    // Alone in the dongle's timing log.
    sleep(QUIET);
    let started = Instant::now();
    for report in Fragmenter::new(cid, Command::PING, &data).map_err(|_| "too long")? {
        dongle.send(&report)?;
    }
    let written = started.elapsed().as_millis();
    let got = dongle.answer(cid, Command::PING)?;
    let total = started.elapsed().as_millis();
    expect("PING of 1000 bytes", &got, got == Some(Ok(data.clone())))?;
    println!("     round trip {total} ms, of which writing to the dongle {written} ms");
    sleep(QUIET);

    // Public data: what the test key says about itself.
    let got = dongle.request(cid, Command::CBOR, &[4])?;
    let answered = matches!(&got, Some(Ok(data)) if data.first() == Some(&0));
    expect("getInfo answered by the test key", &got, answered)?;

    // Only the first packet of two.
    let first = Fragmenter::new(cid, Command::PING, &data[..100])
        .map_err(|_| "too long")?
        .next()
        .ok_or("no packet")?;
    dongle.send(&first)?;
    let got = dongle.answer(cid, Command::PING)?;
    expect(
        "half a message times out",
        &got,
        device_error(&got, ErrorCode::MSG_TIMEOUT),
    )
}

/// The reply to a request lost with the link must not arrive, not even on a new
/// request's channel.
fn late(dongle: &Dongle, cid: u32) -> Result<()> {
    let got = dongle.request(cid, Command::PING, &[0xaa; 10])?;
    expect(
        "a lost link is reported",
        &got,
        device_error(&got, ErrorCode::OTHER),
    )?;

    let deadline = Instant::now() + RECONNECT;
    let mut report = [0; REPORT_LEN];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        if dongle.0.read_timeout(&mut report, ms)? > 0 {
            return Err(format!("FAIL the late reply was passed on: {report:02x?}").into());
        }
    }
    println!("PASS nothing arrives after the reconnect");

    // Answered only if `serve` is back, so the late reply has been sent.
    let got = dongle.request(cid, Command::PING, &[0xbb; 10])?;
    expect(
        "the next request gets its own reply (serve reconnected)",
        &got,
        got == Some(Ok(vec![0xbb; 10])),
    )
}
