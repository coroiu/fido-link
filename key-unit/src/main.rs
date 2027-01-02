//! Key unit: supply 5V from the battery, start the USB host, show
//! what enumerates and send `CTAPHID_INIT` to its FIDO interface.
//! Holding BOOT toggles WiFi developer mode.

mod ble;
mod dev_net;
mod display;
mod entropy;
mod i2c_bus;
mod manage;
mod ota;
mod pairing_store;
mod session;
mod sleep;
mod stack;
mod trial_note;
mod usb_host;
mod usb_link;
mod wifi_log;
mod wifi_store;

use std::cell::RefCell;
use std::error::Error;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use bridge_core::companion::{Reports, Wifi};
use bridge_core::link::{Entropy, EntropyUnavailable, PairingRecord, PairingStore};
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{AnyIOPin, Input, Output, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::task::watchdog::{TWDTConfig, TWDTDriver};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use key_unit_logic::activity::Event as Activity;
use key_unit_logic::app::{self, App, Net, Platform};
use key_unit_logic::approval::Ask;
use key_unit_logic::cst226se::{self, Cst226se};
use key_unit_logic::devmode;
use key_unit_logic::diagnostics::Link;
use key_unit_logic::fido::Report;
use key_unit_logic::input::Button;
use key_unit_logic::ltr553::Ltr553;
use key_unit_logic::relay::Usage;
use key_unit_logic::screen::Line;
use key_unit_logic::settings::Settings;
use key_unit_logic::sy6970::Sy6970;
use key_unit_logic::yubikey::{Job, Progress};
use log::{error, info, warn};

use crate::display::Backlight;
use crate::i2c_bus::Bus;
use crate::wifi_store::WifiStore;

type Pmu = Sy6970<Bus, FreeRtos>;
type TouchPanel = Cst226se<Bus, PinDriver<'static, Output>>;

/// Switches 5V off when `run` gives up, before `main` waits to restart.
struct OffOnDrop(Pmu);

impl Drop for OffOnDrop {
    fn drop(&mut self) {
        if let Err(e) = self.0.disable_5v() {
            error!("could not switch 5V off: {e:?}");
        }
    }
}

/// Longer than the slowest step, switching 5V on (about 5 s).
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(10);
const SETTINGS: &str = "devmode";
const SETTING: &str = "on";
const BRIGHTNESS: &str = "bright";
const SCREEN_OFF: &str = "screen_off";
const APPROVAL: &str = "approve";
const AUTO_BRIGHTNESS: &str = "autobright";
const RANGE_LOCK: &str = "rangelock";
/// As `CONFIG_ESP_MAIN_TASK_STACK_SIZE`.
static MAIN_STACK: stack::Watch = stack::Watch::new("main", 16 * 1024);
const PMU_TIMEOUT: Duration = Duration::from_millis(100);
/// Short, so that a stuck touch controller does not hold up the loop.
const TOUCH_TIMEOUT: Duration = Duration::from_millis(30);
/// Short, as for touch: the light sensor is read from the loop.
const LIGHT_TIMEOUT: Duration = Duration::from_millis(30);
/// A hung image on trial is reset after the control loop's own deadline.
const TRIAL_BACKSTOP: Duration = Duration::from_secs(60);

/// How long after boot the network may take before the YubiKey job thread is
/// made anyway. An image on trial waits for the network instead.
const NETWORK_WAIT: Duration = Duration::from_secs(30);

/// The running image needs no more confirming.
static CONFIRMED: AtomicBool = AtomicBool::new(false);

pub fn confirmed() -> bool {
    CONFIRMED.load(Ordering::Relaxed)
}

/// Time since boot.
pub fn uptime() -> Duration {
    // SAFETY: no preconditions; the timer runs from startup.
    let micros = unsafe { esp_idf_svc::sys::esp_timer_get_time() };
    Duration::from_micros(micros.max(0) as u64)
}

/// Resets an image on trial that hangs where no watchdog looks. The reset
/// brings back the previous image, and boot switches 5V off.
fn start_trial_backstop() {
    let spawned = std::thread::Builder::new().stack_size(3072).spawn(|| {
        std::thread::sleep(devmode::TRIAL_DEADLINE + TRIAL_BACKSTOP);
        if !confirmed() {
            esp_idf_svc::hal::reset::restart();
        }
    });
    if spawned.is_err() {
        esp_idf_svc::hal::reset::restart();
    }
}

fn main() {
    esp_idf_svc::sys::link_patches();
    wifi_log::init_logger();

    let running = ota::running().unwrap_or_else(|e| {
        warn!("OTA state unknown: {e}");
        ota::Running {
            slot: 0,
            trial: false,
        }
    });
    if running.trial {
        start_trial_backstop();
    }

    // Errors before the display is up only reach the log.
    if let Err(e) = run(running) {
        error!("fatal: {e}");
    }
    // Start over: boot is where 5V gets switched off.
    FreeRtos::delay_ms(5000);
    esp_idf_svc::hal::reset::restart();
}

fn run(running: ota::Running) -> Result<(), Box<dyn Error>> {
    let woken_by = sleep::woken_by();
    let peripherals = Peripherals::take()?;
    let pins = peripherals.pins;

    // PMU before anything else: a reset leaves the 5V output as it was.
    let i2c = I2cDriver::new(
        peripherals.i2c0,
        pins.gpio5,
        pins.gpio6,
        &I2cConfig::new().baudrate(Hertz(100_000)),
    )?;
    let bus = Bus::new(i2c, PMU_TIMEOUT);
    // In reset, off the bus, before the PMU is touched.
    // Shared with the PMU driver, both on this thread.
    let touch: Rc<RefCell<TouchPanel>> = Rc::new(RefCell::new(Cst226se::new(
        bus.with_timeout(TOUCH_TIMEOUT),
        PinDriver::output(AnyIOPin::from(pins.gpio13))?,
    )));
    // Held low if the board slept; the driver has it low again.
    sleep::release_output(sleep::TOUCH_RESET_PIN);
    // Nothing is sent to it until the control loop finds 5V off.
    let light = Ltr553::new(bus.with_timeout(LIGHT_TIMEOUT));
    let mut guard = OffOnDrop(Sy6970::new(bus, FreeRtos));
    // It runs with 5V on while a request waits for approval, and must not be
    // able to jam the switching off.
    let held = touch.clone();
    guard
        .0
        .before_off(move || held.borrow_mut().hold_now(uptime()));
    let pmu = &mut guard.0;
    let pmu_init = pmu.init();

    // A hang anywhere below reboots, which switches 5V off.
    let config = TWDTConfig {
        duration: WATCHDOG_TIMEOUT,
        panic_on_trigger: true,
        ..TWDTConfig::new()
    };
    let mut twdt = TWDTDriver::new(peripherals.twdt, &config)?;
    let mut watchdog = twdt.watch_current_task()?;

    let (mut screen, backlight) = display::new(
        peripherals.spi2,
        pins.gpio18.into(),
        pins.gpio17.into(),
        pins.gpio39.into(),
        pins.gpio9.into(),
        pins.gpio47.into(),
        pins.gpio48.into(),
    )?;
    // SAFETY: no preconditions; reads a value latched at boot.
    let reset = unsafe { esp_idf_svc::sys::esp_reset_reason() };
    app::show_boot(&mut screen, reset, pmu, pmu_init);
    watchdog.feed()?;

    stack::log_heap("boot");

    // Developer mode carries only logs and updates, so its failure is not
    // fatal. A new image that cannot start it is rolled back.
    // What is left of forgetting a pairing, before anything has NVS open.
    pairing_store::finish_forget(
        SETTINGS,
        &[SETTING, BRIGHTNESS, APPROVAL, AUTO_BRIGHTNESS, RANGE_LOCK],
        &[SCREEN_OFF],
    );
    let nvs = EspDefaultNvsPartition::take()
        .map_err(|e| warn!("NVS: {e}"))
        .ok();
    if let Some(nvs) = nvs.clone() {
        pairing_store::init(nvs);
    }
    if let Some(nvs) = nvs.clone() {
        trial_note::init(nvs, running.trial);
        trial_note::report();
    }
    let settings = nvs.clone().and_then(|nvs| {
        EspDefaultNvs::new(nvs, SETTINGS, true)
            .map_err(|e| warn!("settings: {e}"))
            .ok()
    });
    let on = devmode::is_on(settings.as_ref().and_then(|s| {
        s.get_u8(SETTING)
            .map_err(|e| warn!("settings: {e}"))
            .ok()
            .flatten()
    }));
    let wifi = nvs.clone().and_then(WifiStore::open);
    let mut net = false;
    match nvs.filter(|_| on) {
        Some(nvs) => match dev_net::start(
            peripherals.modem,
            wifi.as_ref().and_then(WifiStore::load).as_ref(),
            nvs,
            running,
        ) {
            Ok(()) => net = true,
            Err(e) => {
                wifi_log::discard();
                warn!("developer mode not started: {e}");
                trial_note::failed(&format!("WiFi start: {e}"));
                screen.set(Line::Wifi, &format!("{}: {e}", app::DEV_FAILED));
            }
        },
        None => wifi_log::discard(),
    }
    let stored = settings.as_ref();
    let menu_settings = Settings::from_stored(
        stored.and_then(|s| {
            s.get_u8(BRIGHTNESS)
                .map_err(|e| warn!("settings: {e}"))
                .ok()
                .flatten()
        }),
        stored.and_then(|s| {
            s.get_u16(SCREEN_OFF)
                .map_err(|e| warn!("settings: {e}"))
                .ok()
                .flatten()
        }),
        stored.and_then(|s| {
            s.get_u8(APPROVAL)
                .map_err(|e| warn!("settings: {e}"))
                .ok()
                .flatten()
        }),
        stored.and_then(|s| {
            s.get_u8(AUTO_BRIGHTNESS)
                .map_err(|e| warn!("settings: {e}"))
                .ok()
                .flatten()
        }),
        stored.and_then(|s| {
            s.get_u8(RANGE_LOCK)
                .map_err(|e| warn!("settings: {e}"))
                .ok()
                .flatten()
        }),
    );
    let boot = app::Boot {
        dev_mode: on,
        trial: running.trial,
        settings: menu_settings,
        woken_by,
    };

    // Not fatal: the key unit's own functions work without the radio.
    if let Err(e) = ble::start() {
        error!("BLE task not started: {e}");
    }

    // The side button's two ends on GPIO12 and GPIO16, developer mode on BOOT,
    // which only selects download mode while the chip is being reset.
    sleep::release_buttons();
    let buttons = [
        PinDriver::input(AnyIOPin::from(pins.gpio12), Pull::Up)?,
        PinDriver::input(AnyIOPin::from(pins.gpio16), Pull::Up)?,
        PinDriver::input(AnyIOPin::from(pins.gpio0), Pull::Up)?,
    ];

    let (usb_tx, usb_rx) = mpsc::sync_channel(16);
    let mut hardware = Board {
        buttons,
        usb: usb_host::UsbHost::default(),
        usb_tx,
        usb_rx,
        settings,
        wifi,
        backlight,
        light,
        net,
        trial: running.trial,
        jobs: None,
        job: None,
        sleep: None,
    };
    let mut app = App::new(pmu, &mut screen, boot);
    let mut slow = SlowPass::default();
    let mut jobs_due = true;
    let mut report_due = net;

    loop {
        watchdog.feed()?;
        let now = uptime();
        // No borrow is kept over `step`: switching 5V off takes one.
        let wanted = app.wants_touch(pmu);
        let (event, contact) = {
            let mut touch = touch.borrow_mut();
            touch.set_enabled(wanted, now);
            (touch.poll(now), touch.contact())
        };
        if let Some(event) = event {
            app.touch(event);
        }
        if !contact {
            app.touch_lost();
        }
        // Not before the network is up or has had its time: the job thread's
        // stack must not be what WiFi lacks. Before a trial image is confirmed,
        // so that one where it is cannot be kept.
        if jobs_due && hardware.network_settled() {
            jobs_due = false;
            hardware.spawn_jobs();
        }
        // What was logged before the network was up may be lost.
        if report_due && dev_net::state().listening {
            report_due = false;
            stack::repeat_heaps();
            trial_note::report();
            trial_note::reported();
        }
        let started = uptime();
        let mut wait = app.step(&mut hardware, pmu, &mut screen);
        if screen.showing_art() {
            slow.note(uptime().saturating_sub(started), uptime());
        }
        MAIN_STACK.check();
        if let Some(wake) = hardware.sleep.take() {
            sleep::enter(&mut screen, &mut hardware.backlight, &wake);
        }
        if touch.borrow().is_enabled() {
            wait = wait.min(cst226se::POLL);
        }
        std::thread::sleep(wait);
    }
}

/// The longest control loop pass that drew pixel art, logged every
/// [`SlowPass::PERIOD`]. Nearly all of such a pass is drawing the frame.
#[derive(Default)]
struct SlowPass {
    worst: Duration,
    due: Duration,
}

impl SlowPass {
    const PERIOD: Duration = Duration::from_secs(5);

    fn note(&mut self, took: Duration, now: Duration) {
        self.worst = self.worst.max(took);
        if now >= self.due {
            info!("slowest frame pass: {} ms", self.worst.as_millis());
            self.worst = Duration::ZERO;
            self.due = now + Self::PERIOD;
        }
    }
}

struct Board {
    buttons: [PinDriver<'static, Input>; 3],
    usb: usb_host::UsbHost,
    usb_tx: mpsc::SyncSender<usb_host::Event>,
    usb_rx: Receiver<usb_host::Event>,
    settings: Option<EspDefaultNvs>,
    wifi: Option<WifiStore>,
    backlight: Backlight,
    light: Ltr553<Bus>,
    /// The network thread is running.
    net: bool,
    /// This image booted on trial.
    trial: bool,
    /// `None` until the network has settled, or if its thread could not be
    /// made.
    jobs: Option<manage::Runner>,
    /// The YubiKey menu job running.
    job: Option<manage::Worker>,
    /// Sleep after this pass, to be woken by these.
    sleep: Option<Vec<Button>>,
}

impl Board {
    /// The network is listening, is not wanted, or has had its time. On trial
    /// there is no time limit: without the network the image is rolled back.
    fn network_settled(&self) -> bool {
        !self.net
            || dev_net::state().listening
            || ((!self.trial || confirmed()) && uptime() >= NETWORK_WAIT)
    }

    fn spawn_jobs(&mut self) {
        stack::log_heap("before job thread");
        self.jobs = manage::Runner::spawn()
            .map_err(|e| error!("no thread for YubiKey jobs: {e}"))
            .ok();
        stack::log_heap("after job thread");
    }
}

impl Platform for Board {
    type UsbError = usb_host::Error;

    fn now(&self) -> Duration {
        uptime()
    }

    fn buttons(&mut self) -> [bool; 3] {
        [0, 1, 2].map(|i| self.buttons[i].is_low())
    }

    fn usb_started(&self) -> bool {
        self.usb.is_started()
    }

    fn usb_start(&mut self) -> Result<(), usb_host::Error> {
        self.usb.start(&self.usb_tx)
    }

    fn usb_beat(&self) -> Option<Duration> {
        self.usb.last_beat()
    }

    fn usb_poll(&mut self) -> Option<usb_host::Event> {
        self.usb_rx.try_recv().ok()
    }

    fn fido_send(&mut self, report: &Report) -> Result<(), usb_host::Error> {
        self.usb.send_report(report)
    }

    fn manage_start(&mut self, channel: u32, job: Job) -> Result<(), String> {
        let port = self.usb.port().ok_or("USB host not running")?;
        if self.jobs.is_none() {
            if !self.network_settled() {
                return Err("WiFi starting: retry".into());
            }
            self.spawn_jobs();
        }
        let jobs = self.jobs.as_ref().ok_or("no memory")?;
        let worker = jobs.start(port, channel, job, self.net);
        self.job = Some(worker.ok_or("job thread gone")?);
        Ok(())
    }

    fn manage_report(&mut self, report: &Report) {
        if let Some(job) = &self.job {
            job.report(report);
        }
    }

    fn manage_poll(&mut self) -> Option<Progress> {
        self.job.as_ref()?.poll()
    }

    fn manage_stop(&mut self) {
        self.job = None;
    }

    fn relay_hold(&mut self, held: bool) {
        ble::hold(held);
    }

    fn relay_approval(&mut self, on: bool) {
        ble::set_approval(on);
    }

    fn link_drops(&mut self) -> u32 {
        ble::link_drops()
    }

    fn relay_range(&mut self, lock: bool, near_on: Option<u32>) {
        ble::set_range(lock, near_on);
    }

    fn relay_use(&mut self) -> Usage {
        ble::usage()
    }

    fn asking(&mut self) -> Option<Ask> {
        ble::asking()
    }

    fn take_event(&mut self) -> Option<Activity> {
        ble::take_event()
    }

    fn decide(&mut self, id: u32, allow: bool) {
        ble::decide(id, allow);
    }

    fn nonce(&mut self) -> [u8; 8] {
        let mut nonce = [0; 8];
        // SAFETY: fills exactly the given buffer. Without a radio this is only
        // pseudo-random, which is enough to tell replies apart.
        unsafe { esp_idf_svc::sys::esp_fill_random(nonce.as_mut_ptr().cast(), nonce.len()) };
        nonce
    }

    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        entropy::Random { wifi: self.net }.fill(out)
    }

    fn link(&mut self) -> Link {
        ble::link()
    }

    fn version(&self) -> &'static str {
        concat!(env!("CARGO_PKG_VERSION"), " ", env!("GIT_REVISION"))
    }

    fn paired(&mut self) -> bool {
        pairing_store::Stored.load().is_ok()
    }

    fn pair_save(&mut self, record: &PairingRecord) -> Result<(), String> {
        pairing_store::Stored
            .save(record)
            .map_err(|e| format!("{e:?}"))
    }

    fn link_pause(&mut self, paused: bool) {
        ble::pause(paused);
    }

    fn forget_pairing(&mut self) -> Result<(), String> {
        pairing_store::forget().map_err(|e| e.to_string())
    }

    fn net(&self) -> Option<Net> {
        self.net.then(dev_net::state)
    }

    fn store_dev_mode(&mut self, on: bool) -> Result<(), String> {
        let settings = self.settings.as_ref().ok_or("no settings storage")?;
        settings
            .set_u8(SETTING, devmode::stored(on))
            .map_err(|e| e.to_string())
    }

    fn store_settings(&mut self, settings: Settings) -> Result<(), String> {
        let store = self.settings.as_ref().ok_or("no settings storage")?;
        store
            .set_u8(BRIGHTNESS, settings.brightness())
            .and_then(|()| store.set_u16(SCREEN_OFF, settings.screen_off_seconds()))
            .and_then(|()| store.set_u8(APPROVAL, settings.approval().into()))
            .and_then(|()| store.set_u8(AUTO_BRIGHTNESS, settings.auto_brightness().into()))
            .and_then(|()| store.set_u8(RANGE_LOCK, settings.range_lock().into()))
            .map_err(|e| e.to_string())
    }

    // Nothing comes in a `plaintext-link` build: see `session`.
    fn companion_poll(&mut self) -> Option<Report> {
        ble::companion_poll()
    }

    fn companion_send(&mut self, reports: Reports) {
        ble::companion_send(reports);
    }

    fn wifi_set(&mut self) -> bool {
        self.wifi.as_ref().and_then(WifiStore::load).is_some()
    }

    fn store_wifi(&mut self, network: Option<&Wifi>) -> Result<(), String> {
        let store = self.wifi.as_ref().ok_or("no WiFi storage")?;
        store.save(network).map_err(|e| e.to_string())
    }

    fn set_backlight(&mut self, percent: u8) {
        if let Err(e) = self.backlight.set(percent) {
            warn!("backlight: {e}");
        }
    }

    fn ambient_light(&mut self) -> Option<u16> {
        self.light.read(uptime())
    }

    fn light_standby(&mut self) {
        self.light.standby(uptime());
    }

    fn link_park(&mut self, park: bool) {
        ble::park(park);
    }

    fn link_parked(&mut self) -> bool {
        ble::parked()
    }

    fn link_stuck(&self) -> bool {
        ble::stuck()
    }

    // Done by the main loop, which has the panel.
    fn deep_sleep(&mut self, wake: &[Button]) {
        self.sleep = Some(wake.to_vec());
    }

    fn keep_image(&mut self) -> Result<(), String> {
        ota::confirm().map_err(|e| e.to_string())?;
        CONFIRMED.store(true, Ordering::Relaxed);
        trial_note::clear();
        Ok(())
    }

    fn reboot(&mut self) {
        info!("restarting");
        let network = dev_net::state();
        trial_note::rolling_back(network.address.is_some(), network.listening);
        esp_idf_svc::hal::reset::restart();
    }
}
