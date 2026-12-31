//! The key unit's control loop: buttons, the 5V session and what the screen
//! says. The firmware and the emulator both run this; hardware is reached
//! through [`Platform`], the PMU driver's I2C bus and the panel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{Debug, Display};
use core::time::Duration;

use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;
use log::{error, info, warn};

use crate::demo::{self, Action, Demo, Supply};
use crate::input::{Button, Touch};
use crate::menu::Menu;
use crate::screen::{Line, Screen};
use crate::session::{self, Event, OffReason, State};
use crate::sy6970::{self, Sy6970};

pub const POLL: Duration = Duration::from_millis(50);
/// One FreeRTOS tick; a shorter sleep would busy-wait.
const MIN_SLEEP: Duration = Duration::from_millis(10);
const HEALTH_PERIOD: Duration = Duration::from_secs(1);
const PMU_RETRY_PERIOD: Duration = Duration::from_secs(1);
const MAY_BE_ON: &str = "5V MAY BE ON: do not plug in USB";
const OFF_PROMPT: &str = "5V off. Press GPIO12 for 5V";

/// What the USB host reports.
pub enum UsbEvent<E> {
    /// Screen lines describing the device that enumerated.
    Attached(Vec<String>),
    Gone,
    Failed(E),
}

/// The hardware other than the PMU and the panel.
pub trait Platform {
    type UsbError: Debug;

    /// Time since start.
    fn now(&self) -> Duration;
    /// Which buttons are held down, indexed by [`Button`].
    fn buttons(&mut self) -> [bool; 2];
    fn usb_started(&self) -> bool;
    /// Starts the USB host. Only called once the port is known to be unpowered.
    fn usb_start(&mut self) -> Result<(), Self::UsbError>;
    /// The next pending event, without blocking.
    fn usb_poll(&mut self) -> Option<UsbEvent<Self::UsbError>>;
    /// Screen line, or `None` to leave a start-up error showing.
    fn wifi_status(&self) -> Option<&'static str>;
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
enum PowerOnError<P, U> {
    Pmu(sy6970::Error<P>),
    Usb(U),
}

/// Writes what is known at boot. `pmu_init` is the result of the first
/// [`Sy6970::init`], which must come before anything else is set up.
pub fn show_boot<I, D, P>(
    screen: &mut Screen<P>,
    reset_reason: impl Display,
    pmu: &Sy6970<I, D>,
    pmu_init: Result<(), sy6970::Error<I::Error>>,
) where
    I: I2c,
    D: DelayNs,
    P: DrawTarget<Color = Rgb565>,
    P::Error: Debug,
{
    screen.set(Line::Title, "fido-link key unit: milestone 1");
    info!("boot, reset reason {reset_reason}");
    screen.set(Line::Boot, &format!("reset reason {reset_reason}"));

    // The control loop retries.
    if let Err(e) = pmu_init {
        error!("PMU init: {e:?}");
        screen.set(Line::Detail, &format!("PMU init: {e:?}"));
    }
    if pmu.maybe_on() {
        screen.set(Line::Power, MAY_BE_ON);
    }
}

pub struct App {
    state: State,
    was_pressed: [bool; 2],
    demo: Demo,
    menu: Menu,
    /// 5V was confirmed off and the PMU set up at the end of the last step.
    menu_allowed: bool,
    next_health: Duration,
    next_retry: Duration,
    warned: bool,
}

impl App {
    pub fn new<I, D, P>(pmu: &Sy6970<I, D>, screen: &mut Screen<P>) -> Self
    where
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if !pmu.maybe_on() {
            screen.set(Line::Power, OFF_PROMPT);
        }
        Self {
            state: State::Off,
            was_pressed: [false; 2],
            demo: Demo::default(),
            menu: Menu::default(),
            menu_allowed: false,
            next_health: Duration::ZERO,
            next_retry: Duration::ZERO,
            warned: false,
        }
    }

    /// The 5V session.
    pub fn state(&self) -> State {
        self.state
    }

    /// A touch on the screen. A tap opens the menu; like the demo, it is only
    /// there while 5V is confirmed off. The firmware has no touch driver yet.
    pub fn touch(&mut self, touch: Touch) {
        if self.menu_allowed {
            self.menu.touch(touch);
            if self.menu.title().is_some() {
                self.demo.stop();
            }
        }
    }

    /// The title of the menu screen that is showing, if any.
    pub fn menu_title(&self) -> Option<&'static str> {
        self.menu.title()
    }

    /// One pass of the control loop. Returns how long to sleep before the next.
    pub fn step<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
    ) -> Duration
    where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let now = board.now();
        let pressed = board.buttons();
        let clicked = [0, 1].map(|i| pressed[i] && !self.was_pressed[i]);
        self.was_pressed = pressed;
        // No switching on while the last switch-off is unconfirmed.
        let action = demo::action(
            clicked[Button::Power as usize],
            clicked[Button::Demo as usize],
            supply(pmu, self.state),
        );

        if action == Some(Action::PowerOn) {
            // Before the slow part: its progress and result are status text.
            self.demo.stop();
            self.menu.close();
            screen.show_status();
            screen.set(Line::Power, "Checking the USB port...");
            screen.clear_device();
            // Left over from the last time 5V was on.
            while board.usb_poll().is_some() {}
            match power_on(pmu, board) {
                Ok(()) => {
                    self.state = session::step(self.state, Event::PoweredOn, board.now()).0;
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
            self.was_pressed = [true; 2];
        } else if action == Some(Action::PowerOff) {
            self.power_off(pmu, screen, "5V off (button)", now);
        } else if action == Some(Action::NextScene) {
            self.menu.close();
            self.demo.next(now);
        }

        self.handle_usb(board, pmu, screen);

        let (next, off) = session::step(self.state, Event::Tick, board.now());
        self.state = next;
        if let Some(reason) = off {
            turn_off(pmu, screen, reason);
        }

        // Every path that leaves 5V unconfirmed or the PMU unset ends up here.
        if self.state == State::Off && !pmu.is_ready() && now >= self.next_retry {
            self.next_retry = now + PMU_RETRY_PERIOD;
            if let Err(e) = pmu.init() {
                error!("PMU init: {e:?}");
                screen.set(Line::Detail, &format!("PMU init: {e:?}"));
            }
        }
        if self.state == State::Off && pmu.maybe_on() {
            screen.set(Line::Power, MAY_BE_ON);
            self.warned = true;
        } else if self.warned {
            screen.set(Line::Power, OFF_PROMPT);
            self.warned = false;
        }

        if now >= self.next_health {
            self.next_health = now + HEALTH_PERIOD;
            if let Some(status) = board.wifi_status() {
                screen.set(Line::Wifi, status);
            }
            if self.state != State::Off {
                if let Err(e) = pmu.check_boost() {
                    error!("5V lost: {e:?}");
                    self.power_off(pmu, screen, "5V FAULT. Press GPIO12 to retry", now);
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            match pmu.battery_mv() {
                Ok(mv) => screen.set(Line::Battery, &format!("battery {mv} mV")),
                Err(e) => screen.set(Line::Battery, &format!("battery ?: {e:?}")),
            }
        }

        // Last, so that everything above has had its say: the menu and the demo
        // give way to the status screen unless 5V is confirmed off.
        let now = board.now();
        let supply = supply(pmu, self.state);
        self.menu_allowed = supply == Supply::Ready;
        if !self.menu_allowed {
            self.menu.close();
        }
        let demo = self.demo.frame(supply, now);
        if self.menu.title().is_some() {
            screen.show_frame(|frame| self.menu.draw(frame));
        } else if let Some((scene, tick)) = demo {
            screen.show_scene(scene, tick);
        } else {
            screen.show_status();
        }

        self.demo
            .until_next_tick(board.now())
            .map_or(POLL, |left| left.clamp(MIN_SLEEP, POLL))
    }

    /// Ends the session. If 5V cannot be confirmed off, the control loop shows
    /// a warning and keeps retrying.
    fn power_off<I, D, P>(
        &mut self,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
        message: &str,
        now: Duration,
    ) where
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        switch_off(pmu, screen, message);
        self.state = session::step(self.state, Event::PoweredOff, now).0;
    }

    fn handle_usb<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
    ) where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        while let Some(event) = board.usb_poll() {
            let session_event = match event {
                // Late news from a session that has ended.
                UsbEvent::Attached(_) if self.state == State::Off => continue,
                UsbEvent::Attached(lines) => {
                    screen.set_device(&lines);
                    screen.set(Line::Power, "5V on. Device enumerated");
                    Event::DeviceAttached
                }
                UsbEvent::Gone => {
                    info!("device removed");
                    Event::DeviceGone
                }
                UsbEvent::Failed(e) => {
                    error!("USB: {e:?}");
                    screen.set(Line::Detail, &format!("USB: {e:?}"));
                    continue;
                }
            };
            let (next, off) = session::step(self.state, session_event, board.now());
            self.state = next;
            if let Some(reason) = off {
                turn_off(pmu, screen, reason);
            }
        }
    }
}

fn supply<I: I2c, D: DelayNs>(pmu: &Sy6970<I, D>, state: State) -> Supply {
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

/// Checks the port, starts the USB host if needed, then switches 5V on. The
/// host takes the USB PHY from the serial console, so it is not started until
/// the port is known to be unpowered.
fn power_on<B: Platform, I: I2c, D: DelayNs>(
    pmu: &mut Sy6970<I, D>,
    board: &mut B,
) -> Result<(), PowerOnError<I::Error, B::UsbError>> {
    if !board.usb_started() {
        pmu.check_no_input().map_err(PowerOnError::Pmu)?;
        board.usb_start().map_err(PowerOnError::Usb)?;
    }
    pmu.enable_5v().map_err(PowerOnError::Pmu)
}

/// Switches off after the session logic has already moved to `Off`.
fn turn_off<I, D, P>(pmu: &mut Sy6970<I, D>, screen: &mut Screen<P>, reason: OffReason)
where
    I: I2c,
    D: DelayNs,
    P: DrawTarget<Color = Rgb565>,
    P::Error: Debug,
{
    let message = match reason {
        OffReason::NoDevice => "5V off: no device. Press GPIO12 to retry",
        OffReason::DeviceGone => "5V off: device removed",
    };
    switch_off(pmu, screen, message);
}

fn switch_off<I, D, P>(pmu: &mut Sy6970<I, D>, screen: &mut Screen<P>, message: &str)
where
    I: I2c,
    D: DelayNs,
    P: DrawTarget<Color = Rgb565>,
    P::Error: Debug,
{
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
