//! The link to the dongle over BLE: an encrypted tunnel keyed from the cable
//! pairing ([`bridge_core::tunnel`]). There is no BLE bonding.
//!
//! The key unit is the central; see [`bridge_core::wire`] for the service.
//! Reports pass between this module and the USB client task, not through the
//! control loop, which is too slow for them. Payloads are never logged.
//! Companion reports do go through the control loop, apart from the relay.
//!
//! One task owns the tunnel: everything received is queued to it, which also
//! keeps the crypto and the flash writes off the NimBLE host task.

use std::collections::VecDeque;
use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Poll, Waker};
use std::time::Duration;

use bridge_core::companion::Reports;
use bridge_core::tunnel::{Fault, Step, KEY_HANDSHAKE_TIMEOUT_MS};
use bridge_core::wire::{self, WritePacer, MAX_PACKET_LEN};
use esp32_nimble::utilities::BleUuid;
use esp32_nimble::{BLEClient, BLEDevice, BLEError, BLERemoteCharacteristic, BLEScan};
use esp_idf_svc::hal::task::block_on;
use esp_idf_svc::sys::{self, esp};
use key_unit_logic::activity::Event;
use key_unit_logic::approval::{Ask, KEEPALIVE_PERIOD};
use key_unit_logic::diagnostics::Link;
use key_unit_logic::fido::Report;
use key_unit_logic::health::{Radio, Turn};
use key_unit_logic::relay::{KeyRelay, Usage, QUEUE};
use log::{info, warn};

use crate::session::Session;
use crate::stack::{self, Watch};
use crate::usb_host;

const SCAN_MS: i32 = 5000;
/// Longest the discovery and subscription of a new connection may take.
const SETUP_LIMIT: Duration = Duration::from_secs(10);
/// Longest wait for a connection to be gone after asking for that. The
/// supervision timeout, 2 s, ends one the peer no longer answers on.
const HANG_UP_LIMIT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(1);
/// How often a parked link task looks for work again.
const PARK_POLL: Duration = Duration::from_millis(100);
/// How often, and how far apart, a write is tried while NimBLE is out of
/// buffers.
const SEND_ATTEMPTS: u8 = 100;
const SEND_WAIT: Duration = Duration::from_millis(10);
/// How often the connection is checked while there is nothing to send, and the
/// keepalives of a request waiting for approval are due.
const LIVENESS: Duration = KEEPALIVE_PERIOD;
/// How often the signal is measured while the link is up.
const RSSI_PERIOD: Duration = Duration::from_secs(1);
/// What the controller says when it cannot tell, as HCI has it.
const NO_RSSI: i8 = 127;

/// Companion reports kept for the control loop: two messages' worth. The dongle
/// sends one request at a time.
const COMPANION_QUEUE: usize = 4;

static RELAY: Mutex<KeyRelay> = Mutex::new(KeyRelay::new());
/// Companion reports from the dongle. They may carry a `WiFi` password.
static COMPANION: Mutex<VecDeque<Report>> = Mutex::new(VecDeque::new());
/// Work for the link task.
static TO_LINK: OnceLock<SyncSender<Message>> = OnceLock::new();
/// The link stays down: a dongle is in the port.
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The link and NimBLE are to shut down, for sleep.
static PARK: AtomicBool = AtomicBool::new(false);
/// They have. Only written by the link task.
static PARKED: AtomicBool = AtomicBool::new(false);
/// The link is wanted and NimBLE cannot be started again. Only written by the
/// link task, and only cleared by a restart.
static STUCK: AtomicBool = AtomicBool::new(false);
/// The link task was started.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The tunnel is up.
static UP: AtomicBool = AtomicBool::new(false);
/// In dBm, from the last measurement.
static RSSI: AtomicI8 = AtomicI8::new(NO_RSSI);
/// How the last connection that failed did so, until one comes up.
static FAULT: Mutex<Option<&'static str>> = Mutex::new(None);

enum Message {
    /// A report for the dongle.
    Out(Report),
    /// A companion report for the dongle.
    Companion(Report),
    /// One notification from it.
    In {
        bytes: [u8; MAX_PACKET_LEN],
        len: u8,
    },
}

fn relay() -> MutexGuard<'static, KeyRelay> {
    // Nothing panics while holding it, and a panic restarts the board.
    RELAY.lock().unwrap_or_else(|e| e.into_inner())
}

fn to_link(report: Report) {
    if let Some(queue) = TO_LINK.get() {
        if queue.try_send(Message::Out(report)).is_err() {
            warn!("BLE queue full: report dropped");
        }
    }
}

fn companion() -> MutexGuard<'static, VecDeque<Report>> {
    COMPANION.lock().unwrap_or_else(|e| e.into_inner())
}

/// A companion report from the dongle, out of the tunnel.
fn from_page(report: Report) {
    let mut queue = companion();
    if queue.len() < COMPANION_QUEUE {
        queue.push_back(report);
    } else {
        warn!("companion queue full: report dropped");
    }
}

/// The next companion report from the dongle. For the control loop.
pub fn companion_poll() -> Option<Report> {
    companion().pop_front()
}

/// Sends an answer to the dongle, if the link is up. For the control loop.
pub fn companion_send(reports: Reports) {
    let Some(queue) = TO_LINK.get() else {
        return;
    };
    for report in reports.into_iter().flatten() {
        if queue.try_send(Message::Companion(report)).is_err() {
            warn!("BLE queue full: companion report dropped");
        }
    }
}

const STACK: usize = 16 * 1024;
static STACK_WATCH: Watch = Watch::new("ble", STACK);
const SETUP_STACK: usize = 4096;
static SETUP_STACK_WATCH: Watch = Watch::new("ble-setup", SETUP_STACK);

/// Starts the task that finds the dongle and stays connected to it.
pub fn start() -> std::io::Result<()> {
    // Both directions' longest message.
    let (tx, rx) = mpsc::sync_channel(2 * QUEUE);
    if TO_LINK.set(tx).is_err() {
        return Ok(());
    }
    std::thread::Builder::new()
        // X25519 and the handshake.
        .stack_size(STACK)
        .spawn(move || run(rx))
        .map(|_| RUNNING.store(true, Ordering::Release))
}

/// Drops the link and shuts NimBLE down, or brings both back. For the control
/// loop, which does not wait here: see [`parked`].
pub fn park(park: bool) {
    PARK.store(park, Ordering::Release);
}

/// Whether [`park`] is done.
pub fn parked() -> bool {
    !RUNNING.load(Ordering::Acquire)
        || (PARK.load(Ordering::Acquire) && PARKED.load(Ordering::Acquire))
}

/// Whether only a restart of the board can bring the link back: see
/// [`Radio`]. For the control loop.
pub fn stuck() -> bool {
    STUCK.load(Ordering::Acquire)
}

/// Drops the link and keeps it down, or lets it come back. For the control
/// loop.
pub fn pause(paused: bool) {
    PAUSED.store(paused, Ordering::Release);
}

fn fault() -> MutexGuard<'static, Option<&'static str>> {
    FAULT.lock().unwrap_or_else(|e| e.into_inner())
}

/// How the link is, for the diagnostics screen. For the control loop.
pub fn link() -> Link {
    if UP.load(Ordering::Acquire) {
        let rssi = RSSI.load(Ordering::Relaxed);
        Link::Up {
            rssi: (rssi != NO_RSSI).then_some(rssi),
        }
    } else {
        Link::Down { fault: *fault() }
    }
}

/// The signal of a connection, in dBm.
fn measure_rssi(connection: u16) -> i8 {
    let mut rssi = NO_RSSI;
    // SAFETY: takes any handle value and reports a stale one; `rssi` is a
    // valid out pointer for the length of the call.
    let result = esp!(unsafe { sys::ble_gap_conn_rssi(connection, &mut rssi) });
    if result.is_ok() {
        rssi
    } else {
        NO_RSSI
    }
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

/// While held, requests from the dongle are answered busy and do not reach the
/// authenticator. For the control loop.
pub fn hold(held: bool) {
    let errors = if held {
        relay().hold()
    } else {
        relay().release();
        Vec::new()
    };
    errors.into_iter().for_each(to_link);
}

/// Whether registrations and sign-ins have to be approved. For the control
/// loop.
pub fn set_approval(on: bool) {
    let replies = relay().set_approval(on, crate::uptime());
    replies.into_iter().for_each(to_link);
    // A `CANCEL` may be queued.
    usb_host::wake();
}

/// How many links have been lost. For the control loop.
pub fn link_drops() -> u32 {
    relay().link_drops()
}

/// Whether the range lock is on, and on which link the dongle is near. For the
/// control loop.
pub fn set_range(lock: bool, near_on: Option<u32>) {
    let replies = relay().set_range(lock, near_on, crate::uptime());
    if !replies.is_empty() {
        // A `CANCEL` may be queued.
        usb_host::wake();
    }
    replies.into_iter().for_each(to_link);
}

/// How much the computer is using the authenticator. For the control loop.
pub fn usage() -> Usage {
    relay().usage()
}

/// What waits for the user. For the control loop.
pub fn asking() -> Option<Ask> {
    relay().asking()
}

/// How an ended request came out. For the control loop.
pub fn take_event() -> Option<Event> {
    relay().take_event()
}

/// The request with that `id` is on screen. For the control loop, on every
/// pass that it shows.
pub fn shown(id: u32) {
    let error = relay().shown(id, crate::uptime());
    if let Some(report) = error {
        to_link(report);
    }
    // The request may now be queued for the authenticator.
    usb_host::wake();
}

/// The user denies the request with that `id`. For the control loop.
pub fn deny(id: u32) {
    let reply = relay().deny(id, crate::uptime());
    if let Some(report) = reply {
        to_link(report);
    }
    // For the `CANCEL`.
    usb_host::wake();
}

/// The next report for the authenticator, when the OUT endpoint is free.
pub fn next_to_usb() -> Option<Report> {
    relay().next_to_usb(crate::uptime())
}

/// An IN report from the authenticator. True if it is on its way to the
/// computer.
pub fn from_usb(report: &Report) -> bool {
    let owed = relay().from_usb(report, crate::uptime());
    if owed {
        to_link(*report);
    }
    owed
}

/// Runs on the NimBLE host task.
fn received(message: &[u8]) {
    let mut bytes = [0; MAX_PACKET_LEN];
    let Some(to) = bytes.get_mut(..message.len()) else {
        warn!("oversized message: {} bytes", message.len());
        return;
    };
    to.copy_from_slice(message);
    let len = message.len() as u8;
    if let Some(queue) = TO_LINK.get() {
        if queue.try_send(Message::In { bytes, len }).is_err() {
            warn!("BLE queue full: message dropped");
        }
    }
}

/// A report from the dongle, out of the tunnel.
fn from_dongle(report: Report) {
    let error = relay().from_link(report, crate::uptime());
    if let Some(error) = error {
        to_link(error);
    }
    usb_host::wake();
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
enum Error {
    Ble(BLEError),
    SmallMtu(u16),
    Thread,
    Lost,
    /// The dongle sent something the session does not allow.
    Broken,
    /// No session came of the handshake.
    Handshake,
}

impl From<BLEError> for Error {
    fn from(e: BLEError) -> Self {
        Error::Ble(e)
    }
}

impl Error {
    /// For the diagnostics screen.
    fn summary(&self) -> &'static str {
        match self {
            Error::Ble(_) => "BLUETOOTH ERROR",
            Error::SmallMtu(_) => "SMALL MTU",
            Error::Thread => "NO SETUP THREAD",
            Error::Lost => "CONNECTION LOST",
            Error::Broken => "BAD DATA",
            Error::Handshake => "HANDSHAKE FAILED",
        }
    }
}

fn run(queue: Receiver<Message>) {
    block_on(async {
        let device = BLEDevice::take();
        set_mtu(device);
        stack::log_heap("BLE started");
        let mut radio = Radio::default();
        // The last client, kept until the next one is done with: NimBLE's task
        // may still be returning from its disconnect callback.
        let mut retired = None;
        loop {
            match radio.turn(PARK.load(Ordering::Acquire)) {
                Turn::Run => {}
                Turn::ShutDown => {
                    // It must go before NimBLE does.
                    drop(retired.take());
                    let result = BLEDevice::deinit();
                    radio.shut_down(result.is_ok());
                    if let Err(e) = result {
                        warn!("BLE deinit: {e}");
                        *fault() = Some("SHUTDOWN FAILED");
                    }
                    PARKED.store(true, Ordering::Release);
                    continue;
                }
                Turn::Wait => {
                    std::thread::sleep(PARK_POLL);
                    continue;
                }
                Turn::Start => {
                    PARKED.store(false, Ordering::Release);
                    BLEDevice::init();
                    set_mtu(device);
                    radio.started();
                }
                // `init` would do nothing: the library still holds the stack
                // to be up. The control loop restarts the board.
                Turn::Stuck => {
                    PARKED.store(false, Ordering::Release);
                    STUCK.store(true, Ordering::Release);
                    std::thread::sleep(PARK_POLL);
                    continue;
                }
            }
            if PAUSED.load(Ordering::Acquire) || !Session::wanted() {
                std::thread::sleep(RETRY);
                continue;
            }
            if let Err(e) = session(device, &queue, &mut retired).await {
                warn!("BLE link: {e:?}");
                *fault() = Some(e.summary());
            }
            UP.store(false, Ordering::Release);
            relay().link_down(crate::uptime());
            companion().clear();
            STACK_WATCH.check();
            // For the `CANCEL`s.
            usb_host::wake();
            std::thread::sleep(RETRY);
        }
    });
}

fn set_mtu(device: &mut BLEDevice) {
    if let Err(e) = device.set_preferred_mtu(256) {
        warn!("BLE MTU: {e:?}");
    }
}

fn uuid(value: u128) -> BleUuid {
    BleUuid::from_uuid128(value.to_le_bytes())
}

/// Finds the dongle and relays until the connection ends.
async fn session(
    device: &mut BLEDevice,
    queue: &Receiver<Message>,
    retired: &mut Option<BLEClient>,
) -> Result<(), Error> {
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
    if PARK.load(Ordering::Acquire) {
        return Ok(());
    }

    let mut client = device.new_client();
    // A 15 ms interval: the latency of the link is counted in intervals.
    client.set_connection_params(12, 12, 0, 200, 16, 16);
    // The client is borrowed by its characteristics while they are in use.
    let lost = Arc::new(Lost::default());
    let flag = lost.clone();
    client.on_disconnect(move |_| flag.set());

    // NimBLE's own timeouts bound this: 30 s to connect, 30 s for the MTU.
    let connected = client.connect(&address).await;
    // A failed MTU exchange leaves a connection behind.
    let established = connected.is_ok() || client.connected();
    let result = match connected {
        Ok(()) => relay_over(&mut client, service, queue, &lost).await,
        Err(e) => Err(e.into()),
    };
    // Whatever happened: dropping a client does not close its connection, and
    // the dongle would stay taken.
    if hang_up(&mut client, established, &lost) {
        *retired = Some(client);
    } else {
        // A callback may still come, and it points into the client.
        warn!("BLE connection did not close: keeping its client");
        std::mem::forget(client);
    }
    result
}

/// Set by the disconnect callback.
#[derive(Default)]
struct Lost {
    flag: AtomicBool,
    waiter: Mutex<Option<Waker>>,
}

impl Lost {
    fn waiter(&self) -> MutexGuard<'_, Option<Waker>> {
        self.waiter.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self) {
        self.flag.store(true, Ordering::Release);
        if let Some(waker) = self.waiter().take() {
            waker.wake();
        }
    }

    fn get(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// Runs GATT procedures, dropping them if the connection goes and they do
    /// not end by themselves: `esp32-nimble` waits for ever on a discovery it
    /// could not start. Dropping is only safe then, as NimBLE has nothing
    /// pending on a connection that is gone.
    async fn or_give_up<T>(
        &self,
        procedures: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let mut procedures = pin!(procedures);
        poll_fn(|cx| {
            // Registered before looking, so that no wake is missed.
            *self.waiter() = Some(cx.waker().clone());
            match procedures.as_mut().poll(cx) {
                Poll::Ready(result) => Poll::Ready(result),
                Poll::Pending if self.get() => Poll::Ready(Err(Error::Lost)),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }
}

/// Disconnects. False if the end of an established connection was not seen in
/// time, so the client must never be freed. Only the disconnect callback says
/// that: `connected` turns false before NimBLE has called it.
fn hang_up(client: &mut BLEClient, established: bool, lost: &Lost) -> bool {
    if let Err(e) = client.disconnect() {
        // Already being closed, by the setup limit or the other end.
        info!("BLE disconnect: {e:?}");
    }
    let deadline = crate::uptime() + HANG_UP_LIMIT;
    while established && !lost.get() {
        if crate::uptime() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Ends a connection that is not [`done`](Self::done) in time, which fails
/// whatever is waiting on it. Dropping the waiting future instead would leave
/// NimBLE's callbacks pointing into it.
struct SetupLimit {
    done: Option<mpsc::Sender<()>>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

impl SetupLimit {
    fn start(connection: u16) -> std::io::Result<Self> {
        let (done, finished) = mpsc::channel();
        let watcher = std::thread::Builder::new()
            .stack_size(SETUP_STACK)
            .spawn(move || {
                if finished.recv_timeout(SETUP_LIMIT) == Err(RecvTimeoutError::Timeout) {
                    warn!("BLE setup took too long: disconnecting");
                    // SAFETY: takes any handle value and reports a stale one.
                    let result = esp!(unsafe {
                        sys::ble_gap_terminate(
                            connection,
                            sys::ble_error_codes_BLE_ERR_REM_USER_CONN_TERM as u8,
                        )
                    });
                    if let Err(e) = result {
                        warn!("ble_gap_terminate: {e}");
                    }
                }
                SETUP_STACK_WATCH.check();
            })?;
        Ok(Self {
            done: Some(done),
            watcher: Some(watcher),
        })
    }

    fn done(self) {}
}

impl Drop for SetupLimit {
    fn drop(&mut self) {
        // Closing the channel stops the watcher; wait so that it cannot act on
        // a later connection with the same handle.
        self.done = None;
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

/// Sets the connection up and moves reports until it ends.
async fn relay_over(
    client: &mut BLEClient,
    service: BleUuid,
    queue: &Receiver<Message>,
    lost: &Lost,
) -> Result<(), Error> {
    let desc = client.desc()?;
    let mtu = desc.mtu();
    if mtu < wire::MIN_ATT_MTU {
        return Err(Error::SmallMtu(mtu));
    }
    let connection = desc.conn_handle();
    let limit = SetupLimit::start(connection).map_err(|_| Error::Thread)?;

    // Left over from an earlier connection.
    while queue.try_recv().is_ok() {}
    let to_dongle = lost.or_give_up(subscribe(client, service)).await?;
    limit.done();
    // A write without response to a dongle that does not offer it is lost.
    let unconfirmed = to_dongle.can_write_no_response();
    let mut pacer = WritePacer::new();
    info!("connected to the dongle, MTU {mtu}");

    let mut tunnel = Session::new();
    let mut out = [0; MAX_PACKET_LEN];
    // One hello a connection: a dongle that already holds a session ignores a
    // second one, so a failed handshake ends the connection.
    let mut hello = true;
    let deadline = crate::uptime() + Duration::from_millis(KEY_HANDSHAKE_TIMEOUT_MS);
    let mut measure_at = crate::uptime();
    while !lost.get() && !PAUSED.load(Ordering::Acquire) && !PARK.load(Ordering::Acquire) {
        STACK_WATCH.check();
        let up = tunnel.is_up();
        if up && crate::uptime() >= measure_at {
            measure_at = crate::uptime() + RSSI_PERIOD;
            RSSI.store(measure_rssi(connection), Ordering::Relaxed);
        }
        if up && !UP.load(Ordering::Relaxed) {
            *fault() = None;
        }
        UP.store(up, Ordering::Release);
        let mut len = None;
        // Queued behind what is already waiting.
        let due = relay().poll(crate::uptime());
        if let Some(report) = due {
            to_link(report);
            // A timeout queues a `CANCEL`.
            usb_host::wake();
        }
        if !tunnel.is_up() && crate::uptime() >= deadline {
            return Err(Error::Handshake);
        }
        if std::mem::take(&mut hello) {
            len = tunnel.hello(&mut out);
        } else {
            match queue.recv_timeout(LIVENESS) {
                // Dropped while the tunnel is not up.
                Ok(Message::Out(report)) => len = tunnel.seal(&report, &mut out),
                Ok(Message::Companion(report)) => len = tunnel.seal_companion(&report, &mut out),
                Ok(Message::In { bytes, len: n }) => {
                    let message = bytes.get(..usize::from(n)).unwrap_or_default();
                    match tunnel.receive(message, &mut out) {
                        Ok(Step::Send(n)) => len = Some(n),
                        Ok(Step::Up(n)) => {
                            info!("BLE link to the dongle up");
                            len = Some(n);
                        }
                        Ok(Step::Report(report)) => from_dongle(report),
                        Ok(Step::Companion(report)) => from_page(report),
                        Ok(Step::Nothing) => {}
                        Err(Fault::Restart) => return Err(Error::Handshake),
                        Err(Fault::Broken) => return Err(Error::Broken),
                        Err(Fault::Ignored) => warn!("message not taken"),
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        if let Some(bytes) = len.and_then(|n| out.get(..n)) {
            let confirm = pacer.confirm_next() || !unconfirmed;
            send(to_dongle, bytes, confirm).await?;
        }
    }
    info!("BLE link down");
    Ok(())
}

/// Writes one frame, waiting a while if NimBLE has no buffer for it.
async fn send(
    to_dongle: &mut BLERemoteCharacteristic,
    bytes: &[u8],
    confirm: bool,
) -> Result<(), Error> {
    let mut attempts = 1;
    loop {
        match to_dongle.write_value(bytes, confirm).await {
            Err(e) if e.code() == sys::BLE_HS_ENOMEM && attempts < SEND_ATTEMPTS => {
                attempts += 1;
                std::thread::sleep(SEND_WAIT);
            }
            result => return Ok(result?),
        }
    }
}

/// Subscribes to the dongle's reports and returns where to write ours.
async fn subscribe(
    client: &mut BLEClient,
    service: BleUuid,
) -> Result<&mut BLERemoteCharacteristic, Error> {
    let remote = client.get_service(service).await?;
    remote
        .get_characteristic(uuid(wire::TO_KEY_UUID))
        .await?
        .on_notify(received)
        .subscribe_notify(true)
        .await?;
    Ok(remote
        .get_characteristic(uuid(wire::TO_DONGLE_UUID))
        .await?)
}
