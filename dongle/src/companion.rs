//! The companion channel: the vendor interface's reports to and from the key
//! unit, apart from the relay. The rules are in
//! [`bridge_core::companion::DongleCompanion`]. The reports may carry a `WiFi`
//! password: they are never logged.

use core::cell::RefCell;

use bridge_core::companion::{DongleCompanion, FromPage, Reports};
use bridge_core::ctaphid::{Report, REPORT_LEN};
use embassy_futures::join::join;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::channel::Channel;
use embassy_time::Instant;
use embassy_usb::class::hid::device::{HidReader, HidWriter};
use esp_hal::usb::otg::embassy_usb_device::Driver;

type Queue<const N: usize> = Channel<CriticalSectionRawMutex, Report, N>;

/// Reports waiting for the radio, which takes them only when no FIDO report
/// waits. One request's worth.
pub static TO_KEY: Queue<2> = Channel::new();
/// Reports waiting for the page.
static TO_PAGE: Queue<4> = Channel::new();
static COMPANION: Mutex<CriticalSectionRawMutex, RefCell<DongleCompanion>> =
    Mutex::new(RefCell::new(DongleCompanion::new()));

fn with<R>(f: impl FnOnce(&mut DongleCompanion) -> R) -> R {
    COMPANION.lock(|companion| f(&mut companion.borrow_mut()))
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// Never waits, so that a page that is not reading cannot hold up the radio.
fn to_page(reports: Reports) {
    for report in reports.into_iter().flatten() {
        if TO_PAGE.try_send(report).is_err() {
            log::warn!("companion: answer dropped");
        }
    }
}

/// The key unit can now take companion frames.
pub fn link_up() {
    // Off in this build: anyone in range could send them. The page is told
    // that there is no key unit.
    if cfg!(feature = "plaintext-link") {
        return;
    }
    TO_KEY.clear();
    with(DongleCompanion::link_up);
}

pub fn link_down() {
    TO_KEY.clear();
    if let Some(reports) = with(|c| c.link_down(now_ms())) {
        to_page(reports);
    }
}

/// A companion frame from the key unit.
pub fn from_key(report: Report) {
    if let Some(reports) = with(|c| c.from_key(&report, now_ms())) {
        to_page(reports);
    }
}

/// Runs the vendor interface.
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
            match with(|c| c.from_page(&report, now_ms())) {
                FromPage::Nothing => {}
                FromPage::Forward(reports) => {
                    // What is left of an expired request is of no use.
                    TO_KEY.clear();
                    for report in reports.into_iter().flatten() {
                        // Two at most, so they fit.
                        let _ = TO_KEY.try_send(report);
                    }
                }
                FromPage::Answer(reports) => to_page(reports),
            }
        }
    };
    let to_computer = async {
        loop {
            let report = TO_PAGE.receive().await;
            crate::send(&mut writer, &report).await;
        }
    };
    join(from_computer, to_computer).await;
}
