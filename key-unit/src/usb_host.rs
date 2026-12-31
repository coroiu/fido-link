//! Safe wrapper around the ESP-IDF USB host library: reports what is plugged in
//! and carries the reports of its FIDO interface.
//!
//! All FFI of the key unit's USB side is here and in [`usb_link`](crate::usb_link). The library is installed once
//! and stays installed; it notices 5V going away as a disconnect.

use core::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::Duration;

use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::sys::{self, esp, EspError};
use key_unit_logic::app::UsbEvent;
use key_unit_logic::fido::Report;
use key_unit_logic::usb_desc::{self, HidPair};
use log::{info, warn};

use crate::stack::Watch;
use crate::usb_link::Link;

/// Longest configuration descriptor read.
const MAX_CONFIG_LEN: usize = 1024;
const START_TIMEOUT: Duration = Duration::from_secs(2);
/// OUT reports waiting for the endpoint.
const OUT_QUEUE: usize = 8;
/// A [`Port`] gives up on a full queue after this long.
const PORT_TRIES: u32 = 100;
const PORT_WAIT: Duration = Duration::from_millis(5);
/// The longest either task waits for events before it reports in again.
const EVENT_WAIT_MS: u64 = 1000;

/// Uptime in milliseconds, wrapping, when each task last made progress.
static DAEMON_BEAT: AtomicU32 = AtomicU32::new(0);
static CLIENT_BEAT: AtomicU32 = AtomicU32::new(0);

fn millis(uptime: Duration) -> u32 {
    uptime.as_millis() as u32
}

/// Stores the time if the task's wait for events ended as it should: one that
/// only returns errors delivers nothing, and is as good as hung.
fn beat(last: &AtomicU32, result: sys::esp_err_t) {
    if result == sys::ESP_OK || result == sys::ESP_ERR_TIMEOUT {
        last.store(millis(crate::uptime()), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // the fields are only read through `Debug`
pub enum Error {
    Esp(EspError),
    Malformed,
    Thread,
    /// No HID interface with the FIDO usage.
    NoFido,
    /// A transfer ended with this status.
    Transfer(sys::usb_transfer_status_t),
    /// The transfer or the OUT queue is in use.
    Busy,
}

impl From<EspError> for Error {
    fn from(e: EspError) -> Self {
        Error::Esp(e)
    }
}

pub type Event = UsbEvent<Error>;

/// The registered client, for [`wake`].
static CLIENT: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());

/// Makes the client task look for reports from the radio now.
pub fn wake() {
    let client = CLIENT.load(Ordering::Acquire);
    if client.is_null() {
        return;
    }
    // SAFETY: a stored client is registered and never deregistered.
    if let Err(e) = esp!(unsafe { sys::usb_host_client_unblock(client.cast()) }) {
        warn!("usb_host_client_unblock: {e}");
    }
}

/// Filled by the client callback, drained by the client thread.
#[derive(Default)]
struct Pending {
    new_address: Option<u8>,
    gone: bool,
}

/// The client, as far as other tasks use it.
struct Client(sys::usb_host_client_handle_t);

// SAFETY: the handle is only used from other tasks to unblock the client, which
// the library guards with a critical section.
unsafe impl Send for Client {}

/// The way to the FIDO interface's OUT endpoint from another task.
pub struct Port {
    client: Client,
    out: SyncSender<Report>,
}

impl Port {
    /// Queues one report, waiting a short while for room.
    pub fn send(&self, report: &Report) -> Result<(), Error> {
        for _ in 0..PORT_TRIES {
            match self.out.try_send(*report) {
                Ok(()) => {
                    // SAFETY: the client is registered and never deregistered.
                    esp!(unsafe { sys::usb_host_client_unblock(self.client.0) })?;
                    return Ok(());
                }
                Err(TrySendError::Full(_)) => std::thread::sleep(PORT_WAIT),
                Err(TrySendError::Disconnected(_)) => return Err(Error::Thread),
            }
        }
        Err(Error::Busy)
    }
}

/// Remembers how far starting got, so that a retry continues from there.
#[derive(Default)]
pub struct UsbHost {
    installed: bool,
    daemon: bool,
    /// Set once the client task is spawned; yields its registration result.
    client: Option<Receiver<Result<Client, Error>>>,
    /// Set once the client is registered.
    running: Option<(Client, SyncSender<Report>)>,
    out: Option<SyncSender<Report>>,
}

impl UsbHost {
    pub fn is_started(&self) -> bool {
        self.running.is_some()
    }

    /// When the less recent of the two tasks last made progress. `None` until
    /// the host has started.
    pub fn last_beat(&self) -> Option<Duration> {
        if !self.is_started() {
            return None;
        }
        // Read before the clock: a later one would seem to be 49 days old.
        let daemon = DAEMON_BEAT.load(Ordering::Relaxed);
        let client = CLIENT_BEAT.load(Ordering::Relaxed);
        let now = crate::uptime();
        let age = |beat| millis(now).wrapping_sub(beat);
        let oldest = age(daemon).max(age(client));
        Some(now.saturating_sub(Duration::from_millis(oldest.into())))
    }

    /// `None` until the host has started.
    pub fn port(&self) -> Option<Port> {
        self.running.as_ref().map(|(client, out)| Port {
            client: Client(client.0),
            out: out.clone(),
        })
    }

    /// Queues one OUT report for the FIDO interface, without blocking.
    pub fn send_report(&mut self, report: &Report) -> Result<(), Error> {
        let (client, out) = self.running.as_ref().ok_or(Error::Thread)?;
        out.try_send(*report).map_err(|_| Error::Busy)?;
        // SAFETY: the client is registered and never deregistered.
        esp!(unsafe { sys::usb_host_client_unblock(client.0) })?;
        Ok(())
    }

    /// Installs the host library, which takes the USB PHY away from the serial
    /// console, and starts its two tasks.
    pub fn start(&mut self, events: &SyncSender<Event>) -> Result<(), Error> {
        if self.is_started() {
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
                .stack_size(DAEMON_STACK)
                .spawn(daemon)
                .map_err(|_| Error::Thread)?;
            self.daemon = true;
        }
        let ready = match self.client.take() {
            Some(ready) => ready,
            None => {
                let (ready_tx, ready_rx) = mpsc::sync_channel(1);
                let events = events.clone();
                let (out_tx, out_rx) = mpsc::sync_channel(OUT_QUEUE);
                std::thread::Builder::new()
                    .stack_size(CLIENT_STACK)
                    .spawn(move || client(events, out_rx, ready_tx))
                    .map_err(|_| Error::Thread)?;
                self.out = Some(out_tx);
                ready_rx
            }
        };
        // The client must be registered before a device can appear.
        match ready.recv_timeout(START_TIMEOUT) {
            Ok(result) => {
                let client = result?;
                let out = self.out.take().ok_or(Error::Thread)?;
                // Both count from here.
                beat(&DAEMON_BEAT, sys::ESP_OK);
                beat(&CLIENT_BEAT, sys::ESP_OK);
                self.running = Some((client, out));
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

const DAEMON_STACK: usize = 4096;
static DAEMON_STACK_WATCH: Watch = Watch::new("usb-daemon", DAEMON_STACK);
const CLIENT_STACK: usize = 8192;
static CLIENT_STACK_WATCH: Watch = Watch::new("usb-client", CLIENT_STACK);

fn daemon() {
    loop {
        let mut flags = 0;
        // SAFETY: the library is installed and never uninstalled, and `flags`
        // outlives the call. This task exists only to wait here.
        let result = unsafe {
            sys::usb_host_lib_handle_events(TickType::new_millis(EVENT_WAIT_MS).ticks(), &mut flags)
        };
        beat(&DAEMON_BEAT, result);
        if result != sys::ESP_OK && result != sys::ESP_ERR_TIMEOUT {
            warn!("usb_host_lib_handle_events: {result}");
            std::thread::sleep(Duration::from_millis(100));
        }
        DAEMON_STACK_WATCH.check();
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

/// The open device. `link` is absent if it has no usable FIDO interface.
struct Device {
    handle: sys::usb_device_handle_t,
    link: Option<Link>,
    closing: bool,
}

fn client(
    events: SyncSender<Event>,
    out: Receiver<Report>,
    ready: SyncSender<Result<Client, Error>>,
) {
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
    let _ = ready.send(registered.map(|()| Client(handle)).map_err(Error::from));
    if failed {
        return;
    }
    CLIENT.store(handle.cast(), Ordering::Release);

    let mut device: Option<Device> = None;
    // A new device, to be opened once the old one is closed.
    let mut next = None;
    loop {
        // While closing, look again soon.
        let closing = device.as_ref().is_some_and(|d| d.closing);
        let wait = if closing { 20 } else { EVENT_WAIT_MS };
        // SAFETY: `handle` is a registered client used only by this task.
        let result = unsafe {
            sys::usb_host_client_handle_events(handle, TickType::new_millis(wait).ticks())
        };
        beat(&CLIENT_BEAT, result);
        if result != sys::ESP_OK && result != sys::ESP_ERR_TIMEOUT {
            warn!("usb_host_client_handle_events: {result}");
            std::thread::sleep(Duration::from_millis(100));
        }

        // SAFETY: the callback only runs inside `handle_events` on this task,
        // so nothing else is accessing `pending` here.
        let Pending { new_address, gone } = unsafe { core::mem::take(&mut *pending) };

        if let Some(open_device) = device.as_mut() {
            // Without a hub there is only ever one device.
            if (gone || new_address.is_some()) && !open_device.closing {
                open_device.closing = true;
                if let Some(link) = open_device.link.as_mut() {
                    link.cancel();
                }
                send(&events, Event::Gone);
            }
        }
        next = new_address.or(next);

        match device.as_mut() {
            Some(d) if d.closing => {
                if d.link.as_mut().is_none_or(Link::close) {
                    d.link = None;
                    close(handle, d.handle);
                    device = None;
                }
            }
            Some(d) => {
                if let Some(link) = d.link.as_mut() {
                    link.poll(&events, &out);
                }
            }
            None => {}
        }

        if device.is_none() {
            if let Some(address) = next.take() {
                device = attach(handle, address, &events);
            }
        }
        if device.as_ref().is_none_or(|d| d.link.is_none()) {
            while out.try_recv().is_ok() {}
        }
        CLIENT_STACK_WATCH.check();
    }
}

/// Opens and describes a new device, and starts looking for its FIDO interface.
fn attach(
    client: sys::usb_host_client_handle_t,
    address: u8,
    events: &SyncSender<Event>,
) -> Option<Device> {
    let mut handle = core::ptr::null_mut();
    let described = open(client, address, &mut handle);
    // Left open if it got that far, so that removal is still seen.
    let mut device = (!handle.is_null()).then_some(Device {
        handle,
        link: None,
        closing: false,
    });
    match described {
        Ok((lines, pairs, dongle)) => {
            send(events, Event::Attached(lines));
            match Link::new(client, handle, pairs, dongle) {
                Ok(link) => {
                    if let Some(device) = device.as_mut() {
                        device.link = Some(link);
                    }
                }
                Err(e) => send(events, Event::Failed(e)),
            }
        }
        Err(e) => send(events, Event::Failed(e)),
    }
    device
}

pub fn send(events: &SyncSender<Event>, event: Event) {
    // Blocks while the main loop is busy, which keeps events in order: a lost
    // "gone" would leave 5V on.
    if events.send(event).is_err() {
        warn!("USB event dropped: receiver gone");
    }
}

fn close(client: sys::usb_host_client_handle_t, device: sys::usb_device_handle_t) {
    // SAFETY: `device` was opened by this client, has no claimed interfaces or
    // transfers, and is not used again.
    if let Err(e) = esp!(unsafe { sys::usb_host_device_close(client, device) }) {
        warn!("usb_host_device_close: {e}");
    }
}

/// The dongle's test identifiers and product name.
const DONGLE: (u16, u16, &str) = (0x1209, 0x0001, "fido-link dongle");

/// Opens the device and describes it from the descriptors the library read
/// during enumeration. The flag says that it is the dongle.
fn open(
    client: sys::usb_host_client_handle_t,
    address: u8,
    device: &mut sys::usb_device_handle_t,
) -> Result<(Vec<String>, Vec<HidPair>, bool), Error> {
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

    let lines = usb_desc::lines(&summary, &product, &interfaces);
    for line in &lines {
        info!("{line}");
    }
    // Names alone only choose the screen: pairing proves nothing about what is
    // in the port, and the user's two buttons are what grant it.
    let dongle = (summary.vendor_id, summary.product_id, product.as_str()) == DONGLE;
    Ok((lines, usb_desc::hid_pairs(&interfaces), dongle))
}
