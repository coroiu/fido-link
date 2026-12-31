//! Raw reports between the FIDO interface and the key unit. The queues here
//! join the USB tasks to the radio; the rules are in [`bridge_core::relay`].

use core::cell::RefCell;

use bridge_core::ctaphid::{Report, REPORT_LEN};
use bridge_core::pairing;
use bridge_core::relay::{DongleRelay, FromHost, CHANNELS};
use dongle::timing::{Point, Timeline};
use embassy_futures::join::join3;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::channel::Channel;
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embassy_usb::class::hid::device::{HidReader, HidWriter};
use esp_hal::usb::otg::embassy_usb_device::Driver;

use crate::companion;
use crate::pairing::FROM_HOST;

/// A full queue stops the computer's writes (the endpoint NAKs) this long
/// before the report is dropped.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(1);

type Queue<const N: usize> = Channel<CriticalSectionRawMutex, Report, N>;

/// Reports waiting for the radio.
pub static TO_KEY: Queue<4> = Channel::new();
/// Reports waiting for the computer.
static TO_HOST: Queue<8> = Channel::new();
static RELAY: Mutex<CriticalSectionRawMutex, RefCell<DongleRelay>> =
    Mutex::new(RefCell::new(DongleRelay::new()));

static TIMING: Mutex<CriticalSectionRawMutex, RefCell<Timeline>> =
    Mutex::new(RefCell::new(Timeline::new()));

/// Notes that a report has passed `point`.
pub fn record(point: Point) {
    let now = Instant::now().as_micros();
    TIMING.lock(|t| t.borrow_mut().record(point, now));
}

/// Logs each burst once it is over.
async fn report_timing() {
    loop {
        Timer::after_millis(100).await;
        let now = Instant::now().as_micros();
        let Some(seen) = TIMING.lock(|t| t.borrow_mut().take_if_idle(now)) else {
            continue;
        };
        for (point, seen) in Point::ALL.iter().zip(seen) {
            if seen.count > 0 {
                log::info!(
                    "{:?}: {} at {}..{} ms, widest gap {} ms",
                    point,
                    seen.count,
                    seen.first_us / 1000,
                    seen.last_us / 1000,
                    seen.gap_us / 1000
                );
            }
        }
    }
}

fn with<R>(f: impl FnOnce(&mut DongleRelay) -> R) -> R {
    RELAY.lock(|relay| f(&mut relay.borrow_mut()))
}

pub async fn to_host(report: Report) {
    if with_timeout(QUEUE_TIMEOUT, TO_HOST.send(report))
        .await
        .is_err()
    {
        log::warn!("the computer is not reading: report dropped");
    }
}

/// The key unit can now take reports.
pub fn link_up() {
    if !with(|r| r.is_up()) {
        TO_KEY.clear();
        with(DongleRelay::link_up);
        companion::link_up();
        log::info!("link up");
    }
}

/// The key unit is gone: tell the computer about what it will not get.
pub async fn link_down() {
    let (was_up, errors) = with(|r| {
        let was_up = r.is_up();
        // Collected inside the lock; sent outside it.
        let mut errors = heapless::Vec::<Report, CHANNELS>::new();
        for report in r.link_down() {
            // One per remembered channel, so it fits.
            let _ = errors.push(report);
        }
        (was_up, errors)
    });
    TO_KEY.clear();
    companion::link_down();
    if was_up {
        log::info!("link down, {} requests unanswered", errors.len());
    }
    for report in errors {
        to_host(report).await;
    }
}

/// A report that arrived from the key unit.
pub async fn from_key(report: Report) {
    if with(|r| r.from_key(&report)) {
        to_host(report).await;
    } else {
        // Late, for a request the computer has already been told about.
        log::info!("unowed report dropped");
    }
}

/// Runs the FIDO interface.
pub async fn usb<'d>(
    mut reader: HidReader<'d, Driver<'d>, REPORT_LEN>,
    mut writer: HidWriter<'d, Driver<'d>, REPORT_LEN>,
) {
    let from_computer = async {
        let mut report: Report = [0; REPORT_LEN];
        loop {
            reader.ready().await;
            // Short reports and disabled endpoints: wait for the next one.
            if !matches!(reader.read(&mut report).await, Ok(REPORT_LEN)) {
                continue;
            }
            // The dongle's own business, with or without a key unit.
            if pairing::is_pairing(&report) {
                if FROM_HOST.try_send(report).is_err() {
                    log::warn!("pairing: report dropped");
                }
                continue;
            }
            record(Point::FromComputer);
            match with(|r| r.from_host(&report)) {
                FromHost::Forward(dropped) => {
                    if let Some(error) = dropped {
                        to_host(error).await;
                    }
                    if with_timeout(QUEUE_TIMEOUT, TO_KEY.send(report))
                        .await
                        .is_err()
                    {
                        log::warn!("the radio is not sending: report dropped");
                    }
                }
                FromHost::Refuse(Some(error)) => to_host(error).await,
                FromHost::Refuse(None) => {}
            }
        }
    };
    let to_computer = async {
        loop {
            let report = TO_HOST.receive().await;
            crate::send(&mut writer, &report).await;
            record(Point::ToComputer);
        }
    };
    join3(from_computer, to_computer, report_timing()).await;
}
