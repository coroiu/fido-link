//! **Development only:** the link to the dongle over BLE with no pairing and no
//! encryption. Anyone in range advertising the service gets the requests meant
//! for the authenticator.
//!
//! The key unit is the central; see [`bridge_core::wire`] for the service.
//! Reports pass straight between this module and the USB client task, not
//! through the control loop, which is too slow for them. Payloads are never
//! logged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use bridge_core::wire::{self, Frame, MAX_FRAME_LEN};
use esp32_nimble::utilities::BleUuid;
use esp32_nimble::{BLEDevice, BLEError, BLEScan};
use esp_idf_svc::hal::task::block_on;
use key_unit_logic::fido::Report;
use key_unit_logic::relay::{KeyRelay, QUEUE};
use log::{info, warn};

use crate::usb_host;

const SCAN_MS: i32 = 5000;
const RETRY: Duration = Duration::from_secs(1);
/// How often the connection is checked while there is nothing to send.
const LIVENESS: Duration = Duration::from_millis(200);

static RELAY: Mutex<KeyRelay> = Mutex::new(KeyRelay::new());
/// Reports for the dongle.
static TO_LINK: OnceLock<SyncSender<Report>> = OnceLock::new();

fn relay() -> MutexGuard<'static, KeyRelay> {
    // Nothing panics while holding it, and a panic restarts the board.
    RELAY.lock().unwrap_or_else(|e| e.into_inner())
}

fn to_link(report: Report) {
    if let Some(queue) = TO_LINK.get() {
        if queue.try_send(report).is_err() {
            warn!("BLE queue full: report dropped");
        }
    }
}

/// Starts the task that finds the dongle and stays connected to it.
pub fn start() -> std::io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    if TO_LINK.set(tx).is_err() {
        return Ok(());
    }
    std::thread::Builder::new()
        .stack_size(8192)
        .spawn(move || run(rx))
        .map(|_| ())
}

/// The FIDO interface is open. For the USB client task.
pub fn opened() {
    relay().open();
}

/// The FIDO interface is closed. For the USB client task.
pub fn closed() {
    let errors = relay().close();
    errors.into_iter().for_each(to_link);
}

/// The next report from the dongle, when the OUT endpoint is free.
pub fn next_to_usb() -> Option<Report> {
    relay().next_to_usb()
}

/// An IN report from the authenticator.
pub fn from_usb(report: &Report) {
    relay().from_usb(report);
    to_link(*report);
}

/// Runs on the NimBLE host task.
fn received(message: &[u8]) {
    match Frame::decode(message) {
        Ok(Frame::Report(report)) => {
            let refused = relay().from_link(report);
            match refused {
                Some(error) => to_link(error),
                None => usb_host::wake(),
            }
        }
        Err(e) => warn!("bad frame: {e:?}"),
    }
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
enum Error {
    Ble(BLEError),
    SmallMtu(u16),
}

impl From<BLEError> for Error {
    fn from(e: BLEError) -> Self {
        Error::Ble(e)
    }
}

fn run(queue: Receiver<Report>) {
    block_on(async {
        let device = BLEDevice::take();
        if let Err(e) = device.set_preferred_mtu(256) {
            warn!("BLE MTU: {e:?}");
        }
        loop {
            if let Err(e) = session(device, &queue).await {
                warn!("BLE link: {e:?}");
            }
            relay().link_down();
            std::thread::sleep(RETRY);
        }
    });
}

fn uuid(value: u128) -> BleUuid {
    BleUuid::from_uuid128(value.to_le_bytes())
}

/// Finds the dongle and relays until the connection ends.
async fn session(device: &mut BLEDevice, queue: &Receiver<Report>) -> Result<(), Error> {
    let service = uuid(wire::SERVICE_UUID);
    let found = BLEScan::new()
        .active_scan(true)
        .interval(100)
        .window(99)
        .start(device, SCAN_MS, |dongle, data| {
            data.is_advertising_service(&service).then(|| dongle.addr())
        })
        .await?;
    let Some(address) = found else {
        return Ok(());
    };

    let mut client = device.new_client();
    // A 15 ms interval: every report to the dongle waits for its response.
    client.set_connection_params(12, 12, 0, 200, 16, 16);
    // The client is borrowed by its characteristics while they are in use.
    let lost = Arc::new(AtomicBool::new(false));
    let flag = lost.clone();
    client.on_disconnect(move |_| flag.store(true, Ordering::Release));
    client.connect(&address).await?;
    let mtu = client.desc()?.mtu();
    if mtu < wire::MIN_ATT_MTU {
        client.disconnect()?;
        return Err(Error::SmallMtu(mtu));
    }

    // Left over from an earlier connection.
    while queue.try_recv().is_ok() {}
    let remote = client.get_service(service).await?;
    remote
        .get_characteristic(uuid(wire::TO_KEY_UUID))
        .await?
        .on_notify(received)
        .subscribe_notify(true)
        .await?;
    let to_dongle = remote
        .get_characteristic(uuid(wire::TO_DONGLE_UUID))
        .await?;
    info!("BLE link to the dongle up (unencrypted), MTU {mtu}");

    loop {
        match queue.recv_timeout(LIVENESS) {
            Ok(report) => {
                let mut frame = [0; MAX_FRAME_LEN];
                let bytes = Frame::Report(report).encode(&mut frame);
                to_dongle.write_value(bytes, true).await?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if lost.load(Ordering::Acquire) {
            break;
        }
    }
    info!("BLE link down");
    Ok(())
}
