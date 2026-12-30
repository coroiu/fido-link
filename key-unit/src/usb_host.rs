//! Safe wrapper around the ESP-IDF USB host library: reports what is plugged in.
//!
//! All FFI of the key unit's USB side is here. The library is installed once
//! and stays installed; it notices 5V going away as a disconnect.

use core::ffi::c_void;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::Duration;

use esp_idf_svc::hal::delay::{TickType, BLOCK};
use esp_idf_svc::sys::{self, esp, EspError};
use key_unit_logic::usb_desc;
use log::{info, warn};

/// Longest configuration descriptor read.
const MAX_CONFIG_LEN: usize = 1024;
const START_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // the fields are only read through `Debug`
pub enum Error {
    Esp(EspError),
    Malformed,
    Thread,
}

impl From<EspError> for Error {
    fn from(e: EspError) -> Self {
        Error::Esp(e)
    }
}

pub enum Event {
    /// Screen lines describing the device that enumerated.
    Attached(Vec<String>),
    Gone,
    Failed(Error),
}

/// Filled by the client callback, drained by the client thread.
#[derive(Default)]
struct Pending {
    new_address: Option<u8>,
    gone: bool,
}

/// Remembers how far starting got, so that a retry continues from there.
#[derive(Default)]
pub struct UsbHost {
    installed: bool,
    daemon: bool,
    /// Set once the client task is spawned; yields its registration result.
    client: Option<Receiver<Result<(), Error>>>,
    started: bool,
}

impl UsbHost {
    pub fn is_started(&self) -> bool {
        self.started
    }

    /// Installs the host library, which takes the USB PHY away from the serial
    /// console, and starts its two tasks.
    pub fn start(&mut self, events: &SyncSender<Event>) -> Result<(), Error> {
        if self.started {
            return Ok(());
        }
        if !self.installed {
            let config = sys::usb_host_config_t {
                intr_flags: sys::ESP_INTR_FLAG_LEVEL1 as _,
                ..Default::default()
            };
            // SAFETY: `config` is valid for the duration of the call, which
            // copies it.
            esp!(unsafe { sys::usb_host_install(&config) })?;
            self.installed = true;
        }
        if !self.daemon {
            std::thread::Builder::new()
                .stack_size(4096)
                .spawn(daemon)
                .map_err(|_| Error::Thread)?;
            self.daemon = true;
        }
        let ready = match self.client.take() {
            Some(ready) => ready,
            None => {
                let (ready_tx, ready_rx) = mpsc::sync_channel(1);
                let events = events.clone();
                std::thread::Builder::new()
                    .stack_size(6144)
                    .spawn(move || client(events, ready_tx))
                    .map_err(|_| Error::Thread)?;
                ready_rx
            }
        };
        // The client must be registered before a device can appear.
        match ready.recv_timeout(START_TIMEOUT) {
            Ok(result) => {
                result?;
                self.started = true;
                Ok(())
            }
            // Still coming up: wait for this task again instead of adding one.
            Err(RecvTimeoutError::Timeout) => {
                self.client = Some(ready);
                Err(Error::Thread)
            }
            Err(RecvTimeoutError::Disconnected) => Err(Error::Thread),
        }
    }
}

fn daemon() {
    loop {
        let mut flags = 0;
        // SAFETY: the library is installed and never uninstalled, and `flags`
        // outlives the call. This task exists only to wait here.
        let result = esp!(unsafe { sys::usb_host_lib_handle_events(BLOCK, &mut flags) });
        if let Err(e) = result {
            warn!("usb_host_lib_handle_events: {e}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// # Safety
/// `message` must point to a client event message and `arg` to the `Pending`
/// registered with the client. The library guarantees both, and only calls
/// this from inside `usb_host_client_handle_events`.
unsafe extern "C" fn on_client_event(
    message: *const sys::usb_host_client_event_msg_t,
    arg: *mut c_void,
) {
    // SAFETY: see above; no other reference to `Pending` is live during the
    // `handle_events` call that runs this callback.
    let (message, pending) = unsafe { (&*message, &mut *arg.cast::<Pending>()) };
    match message.event {
        sys::usb_host_client_event_t_USB_HOST_CLIENT_EVENT_NEW_DEV => {
            // SAFETY: `new_dev` is the active union member for this event.
            pending.new_address = Some(unsafe { message.__bindgen_anon_1.new_dev.address });
        }
        sys::usb_host_client_event_t_USB_HOST_CLIENT_EVENT_DEV_GONE => pending.gone = true,
        _ => {}
    }
}

fn client(events: SyncSender<Event>, ready: SyncSender<Result<(), Error>>) {
    // Leaked: the library keeps the pointer for as long as this task runs.
    let pending: *mut Pending = Box::into_raw(Box::default());
    let mut config = sys::usb_host_client_config_t {
        is_synchronous: false,
        max_num_event_msg: 5,
        ..Default::default()
    };
    config.__bindgen_anon_1.async_.client_event_callback = Some(on_client_event);
    config.__bindgen_anon_1.async_.callback_arg = pending.cast();

    let mut handle: sys::usb_host_client_handle_t = core::ptr::null_mut();
    // SAFETY: both pointers are valid for the call, and `callback_arg` stays
    // valid forever.
    let registered = esp!(unsafe { sys::usb_host_client_register(&config, &mut handle) });
    let failed = registered.is_err();
    let _ = ready.send(registered.map_err(Error::from));
    if failed {
        return;
    }

    let mut device: sys::usb_device_handle_t = core::ptr::null_mut();
    loop {
        // SAFETY: `handle` is a registered client used only by this task.
        let result = unsafe {
            sys::usb_host_client_handle_events(handle, TickType::new_millis(1000).ticks())
        };
        if result != sys::ESP_OK && result != sys::ESP_ERR_TIMEOUT {
            warn!("usb_host_client_handle_events: {result}");
            std::thread::sleep(Duration::from_millis(100));
        }

        // SAFETY: the callback only runs inside `handle_events` on this task,
        // so nothing else is accessing `pending` here.
        let Pending { new_address, gone } = unsafe { core::mem::take(&mut *pending) };

        if gone && !device.is_null() {
            close(handle, &mut device);
            send(&events, Event::Gone);
        }
        if let Some(address) = new_address {
            // Without a hub there is only ever one device.
            if !device.is_null() {
                close(handle, &mut device);
            }
            let event = match open(handle, address, &mut device) {
                Ok(lines) => Event::Attached(lines),
                // Left open if it got that far, so that removal is still seen.
                Err(e) => Event::Failed(e),
            };
            send(&events, event);
        }
    }
}

fn send(events: &SyncSender<Event>, event: Event) {
    // Blocks while the main loop is busy, which keeps events in order: a lost
    // "gone" would leave 5V on.
    if events.send(event).is_err() {
        warn!("USB event dropped: receiver gone");
    }
}

fn close(client: sys::usb_host_client_handle_t, device: &mut sys::usb_device_handle_t) {
    // SAFETY: `*device` was opened by this client, has no claimed interfaces or
    // transfers, and is nulled so that it cannot be used again.
    if let Err(e) = esp!(unsafe { sys::usb_host_device_close(client, *device) }) {
        warn!("usb_host_device_close: {e}");
    }
    *device = core::ptr::null_mut();
}

/// Opens the device and describes it from the descriptors the library read
/// during enumeration.
fn open(
    client: sys::usb_host_client_handle_t,
    address: u8,
    device: &mut sys::usb_device_handle_t,
) -> Result<Vec<String>, Error> {
    // SAFETY: `client` is registered and `device` is a valid out pointer.
    esp!(unsafe { sys::usb_host_device_open(client, address, device) })?;

    let mut device_desc = core::ptr::null();
    // SAFETY: `*device` is open; the returned pointer is owned by the library
    // and valid until the device is closed, which only this task does.
    esp!(unsafe { sys::usb_host_get_device_descriptor(*device, &mut device_desc) })?;
    if device_desc.is_null() {
        return Err(Error::Malformed);
    }
    // SAFETY: a device descriptor is 18 bytes.
    let bytes = unsafe { core::slice::from_raw_parts(device_desc.cast::<u8>(), 18) };
    let summary = usb_desc::device(bytes).map_err(|_| Error::Malformed)?;

    let mut config_desc = core::ptr::null();
    // SAFETY: as for the device descriptor.
    esp!(unsafe { sys::usb_host_get_active_config_descriptor(*device, &mut config_desc) })?;
    if config_desc.is_null() {
        return Err(Error::Malformed);
    }
    // SAFETY: the 9-byte header is always present.
    let header = unsafe { core::slice::from_raw_parts(config_desc.cast::<u8>(), 9) };
    let total = usize::from(u16::from_le_bytes([header[2], header[3]]));
    if !(9..=MAX_CONFIG_LEN).contains(&total) {
        return Err(Error::Malformed);
    }
    // SAFETY: the library stores the whole `wTotalLength` descriptor.
    let bytes = unsafe { core::slice::from_raw_parts(config_desc.cast::<u8>(), total) };
    let interfaces = usb_desc::interfaces(bytes).map_err(|_| Error::Malformed)?;

    let mut info = sys::usb_device_info_t::default();
    // SAFETY: `*device` is open and `info` is a valid out pointer.
    esp!(unsafe { sys::usb_host_device_info(*device, &mut info) })?;
    let product = info.str_desc_product.cast::<u8>();
    let product = if product.is_null() {
        String::new()
    } else {
        // SAFETY: a string descriptor starts with its own length, and the
        // library keeps the whole descriptor while the device is open.
        let bytes = unsafe { core::slice::from_raw_parts(product, usize::from(*product)) };
        usb_desc::string(bytes)
    };

    let mut lines = vec![format!(
        "{:04x}:{:04x} {product}",
        summary.vendor_id, summary.product_id
    )];
    for interface in interfaces {
        let endpoints: String = interface
            .endpoints
            .iter()
            .map(|e| format!(" {:02x}/{}", e.address, e.max_packet_size))
            .collect();
        lines.push(format!(
            "if{} class {:02x}/{:02x}/{:02x} ep{endpoints}",
            interface.number, interface.class, interface.subclass, interface.protocol
        ));
    }
    for line in &lines {
        info!("{line}");
    }
    Ok(lines)
}
