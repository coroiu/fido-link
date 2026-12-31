//! Pairing over the cable, with the BOOT button. The rules are in
//! [`bridge_core::pairing`].

use core::cell::RefCell;

use bridge_core::ctaphid::Report;
use bridge_core::pairing::PairingDevice;
use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::Input;

use crate::entropy::Radio;
use crate::relay;
use crate::store::Store;

/// How often the button is looked at while it is waited for.
const POLL: Duration = Duration::from_millis(10);

/// Pairing reports from the computer's side of USB.
pub static FROM_HOST: Channel<CriticalSectionRawMutex, Report, 4> = Channel::new();
/// A new pairing was stored: connections made with the old one must end.
pub static REPAIRED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// `button` is BOOT, low while pressed.
pub async fn run(button: Input<'_>, store: &RefCell<Store>) {
    let mut device = PairingDevice::new();
    let mut asked = false;
    loop {
        let report = if device.waiting() {
            match select(FROM_HOST.receive(), Timer::after(POLL)).await {
                Either::First(report) => Some(report),
                Either::Second(()) => None,
            }
        } else {
            Some(FROM_HOST.receive().await)
        };
        let now = Instant::now().as_millis();
        let mut replies = [None, None];
        if let Some(report) = report {
            replies[0] = device.on_report(&report, now, &mut *store.borrow_mut());
        }
        // Every time round, so that reports cannot keep the button unread.
        replies[1] = device.tick(now, button.is_low(), &mut Radio);
        if device.wants_button() && !asked {
            log::info!("pairing asked for: press BOOT to accept");
        }
        asked = device.wants_button();
        for reply in replies.into_iter().flatten() {
            if reply.paired {
                log::info!("paired");
                REPAIRED.signal(());
            }
            for report in reply.reports.into_iter().flatten() {
                relay::to_host(report).await;
            }
        }
    }
}
