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
use key_unit_logic::demo::{self, Action, Demo, Supply};
use key_unit_logic::session::{self, Event, OffReason, State};
use key_unit_logic::sy6970::{self, Sy6970};
use log::{error, info, warn};

use crate::display::{Line, Screen};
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

const POLL: Duration = Duration::from_millis(50);
/// One FreeRTOS tick; a shorter sleep would busy-wait.
const MIN_SLEEP: Duration = Duration::from_millis(10);
const HEALTH_PERIOD: Duration = Duration::from_secs(1);
/// Longer than the slowest step, switching 5V on (about 5 s).
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(10);
const PMU_RETRY_PERIOD: Duration = Duration::from_secs(1);
const MAY_BE_ON: &str = "5V MAY BE ON: do not plug in USB";
const OFF_PROMPT: &str = "5V off. Press GPIO12 for 5V";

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

    let mut screen = Screen::new(
        peripherals.spi2,
        pins.gpio18.into(),
        pins.gpio17.into(),
        pins.gpio39.into(),
        pins.gpio9.into(),
        pins.gpio47.into(),
        pins.gpio48.into(),
    )?;
    screen.set(Line::Title, "fido-link key unit: milestone 1");
    // SAFETY: no preconditions; reads a value latched at boot.
    let reset = unsafe { esp_idf_svc::sys::esp_reset_reason() };
    info!("boot, reset reason {reset}");
    screen.set(Line::Boot, &format!("reset reason {reset}"));

    // The control loop retries.
    if let Err(e) = pmu_init {
        error!("PMU init: {e:?}");
        screen.set(Line::Detail, &format!("PMU init: {e:?}"));
    }
    if pmu.maybe_on() {
        screen.set(Line::Power, MAY_BE_ON);
    }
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

    control_loop(pmu, &mut screen, &buttons, &mut watchdog)
}

fn control_loop(
    pmu: &mut Pmu,
    screen: &mut Screen,
    buttons: &[PinDriver<'_, Input>; 2],
    watchdog: &mut WatchdogSubscription<'_>,
) -> Result<(), Box<dyn Error>> {
    let (usb_tx, usb_rx) = mpsc::sync_channel(16);
    let mut usb = usb_host::UsbHost::default();
    let started = Instant::now();
    let mut state = State::Off;
    let mut was_pressed = [false; 2];
    let mut demo = Demo::default();
    let mut next_health = Duration::ZERO;
    let mut next_retry = Duration::ZERO;
    let mut warned = false;

    if !pmu.maybe_on() {
        screen.set(Line::Power, OFF_PROMPT);
    }

    loop {
        watchdog.feed()?;
        let now = started.elapsed();
        let pressed = [buttons[0].is_low(), buttons[1].is_low()];
        let clicked = [0, 1].map(|i| pressed[i] && !was_pressed[i]);
        was_pressed = pressed;
        // No switching on while the last switch-off is unconfirmed.
        let action = demo::action(clicked[0], clicked[1], supply(pmu, state));

        if action == Some(Action::PowerOn) {
            // Before the slow part: its progress and result are status text.
            demo.stop();
            screen.show_status();
            screen.set(Line::Power, "Checking the USB port...");
            screen.clear_device();
            // Left over from the last time 5V was on.
            while usb_rx.try_recv().is_ok() {}
            match power_on(pmu, &usb_tx, &mut usb) {
                Ok(()) => {
                    state = session::step(state, Event::PoweredOn, started.elapsed()).0;
                    info!("5V on");
                    screen.set(Line::Power, "5V on. Waiting for a device");
                    screen.set(Line::Detail, "");
                }
                Err(PowerOnError::Pmu(sy6970::Error::InputPresent(status))) => {
                    warn!("refusing 5V, port is powered: {status:?}");
                    screen.set(Line::Power, "REFUSED: unplug USB, then press GPIO12");
                    screen.set(Line::Detail, &format!("VBUS {} mV", status.vbus_mv));
                }
                Err(e) => {
                    error!("5V on failed: {e:?}");
                    screen.set(Line::Power, "5V failed. Press GPIO12 to retry");
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            // The press that started this may still be held.
            was_pressed = [true; 2];
        } else if action == Some(Action::PowerOff) {
            state = power_off(pmu, screen, state, "5V off (button)", now);
        } else if action == Some(Action::NextScene) {
            demo.next(now);
        }

        state = handle_usb(pmu, screen, &usb_rx, state, started);

        let (next, off) = session::step(state, Event::Tick, started.elapsed());
        state = next;
        if let Some(reason) = off {
            turn_off(pmu, screen, reason);
        }

        // Every path that leaves 5V unconfirmed or the PMU unset ends up here.
        if state == State::Off && !pmu.is_ready() && now >= next_retry {
            next_retry = now + PMU_RETRY_PERIOD;
            if let Err(e) = pmu.init() {
                error!("PMU init: {e:?}");
                screen.set(Line::Detail, &format!("PMU init: {e:?}"));
            }
        }
        if state == State::Off && pmu.maybe_on() {
            screen.set(Line::Power, MAY_BE_ON);
            warned = true;
        } else if warned {
            screen.set(Line::Power, OFF_PROMPT);
            warned = false;
        }

        if now >= next_health {
            next_health = now + HEALTH_PERIOD;
            if let Some(status) = wifi_log::status() {
                screen.set(Line::Wifi, status);
            }
            if state != State::Off {
                if let Err(e) = pmu.check_boost() {
                    error!("5V lost: {e:?}");
                    state = power_off(pmu, screen, state, "5V FAULT. Press GPIO12 to retry", now);
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            match pmu.battery_mv() {
                Ok(mv) => screen.set(Line::Battery, &format!("battery {mv} mV")),
                Err(e) => screen.set(Line::Battery, &format!("battery ?: {e:?}")),
            }
        }

        // Last, so that everything above has had its say: the demo gives way
        // to the status screen unless 5V is confirmed off.
        let now = started.elapsed();
        match demo.frame(supply(pmu, state), now) {
            Some((scene, tick)) => screen.show_scene(scene, tick),
            None => screen.show_status(),
        }

        let wait = demo
            .until_next_tick(started.elapsed())
            .map_or(POLL, |left| left.clamp(MIN_SLEEP, POLL));
        std::thread::sleep(wait);
    }
}

fn supply(pmu: &Pmu, state: State) -> Supply {
    if state != State::Off {
        Supply::On
    } else if pmu.maybe_on() {
        Supply::Unconfirmed
    } else if pmu.is_ready() {
        Supply::Ready
    } else {
        Supply::Off
    }
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
enum PowerOnError {
    Pmu(sy6970::Error<embedded_hal::i2c::ErrorKind>),
    Usb(usb_host::Error),
}

/// Checks the port, starts the USB host if needed, then switches 5V on. The
/// host takes the USB PHY from the serial console, so it is not started until
/// the port is known to be unpowered.
fn power_on(
    pmu: &mut Pmu,
    events: &mpsc::SyncSender<usb_host::Event>,
    usb: &mut usb_host::UsbHost,
) -> Result<(), PowerOnError> {
    if !usb.is_started() {
        pmu.check_no_input().map_err(PowerOnError::Pmu)?;
        usb.start(events).map_err(PowerOnError::Usb)?;
    }
    pmu.enable_5v().map_err(PowerOnError::Pmu)
}

/// Ends the session. If 5V cannot be confirmed off, the control loop shows a
/// warning and keeps retrying.
fn power_off(
    pmu: &mut Pmu,
    screen: &mut Screen,
    state: State,
    message: &str,
    now: Duration,
) -> State {
    switch_off(pmu, screen, message);
    session::step(state, Event::PoweredOff, now).0
}

/// Switches off after the session logic has already moved to `Off`.
fn turn_off(pmu: &mut Pmu, screen: &mut Screen, reason: OffReason) {
    let message = match reason {
        OffReason::NoDevice => "5V off: no device. Press GPIO12 to retry",
        OffReason::DeviceGone => "5V off: device removed",
    };
    switch_off(pmu, screen, message);
}

fn switch_off(pmu: &mut Pmu, screen: &mut Screen, message: &str) {
    match pmu.disable_5v() {
        Ok(()) => {
            info!("{message}");
            screen.set(Line::Power, message);
        }
        Err(e) => {
            error!("could not switch 5V off: {e:?}");
            screen.set(Line::Power, MAY_BE_ON);
        }
    }
}

fn handle_usb(
    pmu: &mut Pmu,
    screen: &mut Screen,
    events: &Receiver<usb_host::Event>,
    mut state: State,
    started: Instant,
) -> State {
    while let Ok(event) = events.try_recv() {
        let session_event = match event {
            // Late news from a session that has ended.
            usb_host::Event::Attached(_) if state == State::Off => continue,
            usb_host::Event::Attached(lines) => {
                screen.set_device(&lines);
                screen.set(Line::Power, "5V on. Device enumerated");
                Event::DeviceAttached
            }
            usb_host::Event::Gone => {
                info!("device removed");
                Event::DeviceGone
            }
            usb_host::Event::Failed(e) => {
                error!("USB: {e:?}");
                screen.set(Line::Detail, &format!("USB: {e:?}"));
                continue;
            }
        };
        let (next, off) = session::step(state, session_event, started.elapsed());
        state = next;
        if let Some(reason) = off {
            turn_off(pmu, screen, reason);
        }
    }
    state
}
