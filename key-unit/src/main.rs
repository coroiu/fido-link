//! Key unit, milestone 1: supply 5V from the battery, start the USB host and
//! show what enumerates. A second button shows a demo of the screen design.

mod display;
mod pmu_bus;
mod usb_host;
mod wifi_log;

use std::error::Error;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{AnyIOPin, Input, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::task::watchdog::{TWDTConfig, TWDTDriver, WatchdogSubscription};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use key_unit_logic::app::{self, App, Platform};
use key_unit_logic::screen::Line;
use key_unit_logic::sy6970::Sy6970;
use log::{error, warn};

use crate::display::Screen;
use crate::pmu_bus::PmuBus;

type Pmu = Sy6970<PmuBus<'static>, FreeRtos>;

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

fn main() {
    esp_idf_svc::sys::link_patches();
    wifi_log::init_logger();

    // Errors before the display is up only reach the log.
    if let Err(e) = run() {
        error!("fatal: {e}");
    }
    // Start over: boot is where 5V gets switched off.
    FreeRtos::delay_ms(5000);
    esp_idf_svc::hal::reset::restart();
}

fn run() -> Result<(), Box<dyn Error>> {
    let peripherals = Peripherals::take()?;
    let pins = peripherals.pins;

    // PMU before anything else: a reset leaves the 5V output as it was.
    let i2c = I2cDriver::new(
        peripherals.i2c0,
        pins.gpio5,
        pins.gpio6,
        &I2cConfig::new().baudrate(Hertz(100_000)),
    )?;
    let mut guard = OffOnDrop(Sy6970::new(PmuBus(i2c), FreeRtos));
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

    let (mut screen, _backlight) = display::new(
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

    // WiFi only carries logs, so its failure is not fatal.
    let wifi = EspSystemEventLoop::take()
        .and_then(|events| Ok((events, EspDefaultNvsPartition::take()?)))
        .map_err(wifi_log::WifiError::from)
        .and_then(|(events, nvs)| wifi_log::start(peripherals.modem, events, nvs));
    match wifi {
        Ok(()) => screen.set(Line::Wifi, "WiFi: not connected"),
        Err(e) => {
            warn!("WiFi logging not started: {e}");
            screen.set(Line::Wifi, &format!("WiFi log failed: {e}"));
        }
    }

    // The two non-strapping buttons: 5V on GPIO12, demo on GPIO16. Both switch
    // 5V off.
    let buttons = [
        PinDriver::input(AnyIOPin::from(pins.gpio12), Pull::Up)?,
        PinDriver::input(AnyIOPin::from(pins.gpio16), Pull::Up)?,
    ];

    watchdog.feed()?;

    control_loop(pmu, &mut screen, buttons, &mut watchdog)
}

fn control_loop(
    pmu: &mut Pmu,
    screen: &mut Screen,
    buttons: [PinDriver<'static, Input>; 2],
    watchdog: &mut WatchdogSubscription<'_>,
) -> Result<(), Box<dyn Error>> {
    let (usb_tx, usb_rx) = mpsc::sync_channel(16);
    let mut board = Board {
        started: Instant::now(),
        buttons,
        usb: usb_host::UsbHost::default(),
        usb_tx,
        usb_rx,
    };
    let mut app = App::new(pmu, screen);

    loop {
        watchdog.feed()?;
        let wait = app.step(&mut board, pmu, screen);
        std::thread::sleep(wait);
    }
}

struct Board {
    started: Instant,
    buttons: [PinDriver<'static, Input>; 2],
    usb: usb_host::UsbHost,
    usb_tx: mpsc::SyncSender<usb_host::Event>,
    usb_rx: Receiver<usb_host::Event>,
}

impl Platform for Board {
    type UsbError = usb_host::Error;

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn buttons(&mut self) -> [bool; 2] {
        [self.buttons[0].is_low(), self.buttons[1].is_low()]
    }

    fn usb_started(&self) -> bool {
        self.usb.is_started()
    }

    fn usb_start(&mut self) -> Result<(), usb_host::Error> {
        self.usb.start(&self.usb_tx)
    }

    fn usb_poll(&mut self) -> Option<usb_host::Event> {
        self.usb_rx.try_recv().ok()
    }

    fn wifi_status(&self) -> Option<&'static str> {
        wifi_log::status()
    }
}
