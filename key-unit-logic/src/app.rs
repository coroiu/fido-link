//! The key unit's control loop: buttons, the 5V session, WiFi developer mode
//! and what the screen says. The firmware and the emulator both run this; hardware is reached
//! through [`Platform`], the PMU driver's I2C bus and the panel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{Debug, Display};
use core::net::Ipv4Addr;
use core::time::Duration;

use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;
use log::{error, info, warn};

use crate::demo::{self, Action, Demo, Supply};
use crate::devmode::{self, LongPress, Trial, Verdict};
use crate::fido::{Expired, InitProbe, Outcome, Report};
use crate::input::{Button, Touch};
use crate::menu::{Command, Info, Menu};
use crate::screen::{Line, Screen};
use crate::session::{self, Event, OffReason, State};
use crate::settings::{battery_percent, Settings};
use crate::sy6970::{self, Sy6970};

pub const POLL: Duration = Duration::from_millis(50);
/// One FreeRTOS tick; a shorter sleep would busy-wait.
const MIN_SLEEP: Duration = Duration::from_millis(10);
const HEALTH_PERIOD: Duration = Duration::from_secs(1);
const PMU_RETRY_PERIOD: Duration = Duration::from_secs(1);
const MAY_BE_ON: &str = "5V MAY BE ON: do not plug in USB";
const OFF_PROMPT: &str = "5V off. Press GPIO12 for 5V";
const REFUSED: &str = "REFUSED: unplug USB, then press GPIO12";
const FAILED: &str = "5V failed. Press GPIO12 to retry";
const FAULT: &str = "5V FAULT. Press GPIO12 to retry";
/// Power lines that a tap must not cover with the menu.
const WARNINGS: [&str; 3] = [REFUSED, FAILED, FAULT];
const DEV_OFF: &str = "Dev mode off. Hold BOOT 3 s";
/// How long the reason for a reboot stays readable.
const REBOOT_NOTICE: Duration = Duration::from_millis(500);

/// What the USB host reports.
pub enum UsbEvent<E> {
    /// Screen lines describing the device that enumerated.
    Attached(Vec<String>),
    Gone,
    /// The FIDO interface is open: reports can be exchanged.
    FidoReady,
    /// One IN report from the FIDO interface. Never log it.
    Report(Report),
    Failed(E),
}

/// The developer mode network task, while it runs.
#[derive(Debug, Clone, Copy)]
pub struct Net {
    /// `None` while not on the network.
    pub address: Option<Ipv4Addr>,
    /// Able to take an update.
    pub listening: bool,
    /// An update is in place and waits for the reboot.
    pub installed: bool,
    /// When the task last made progress, on the clock of [`Platform::now`].
    pub last_beat: Duration,
}

impl Net {
    fn line(&self) -> String {
        match self.address {
            None => "Dev mode: connecting".into(),
            Some(address) if self.listening => format!("Dev mode ON {address}"),
            Some(address) => format!("Dev: logs only {address}"),
        }
    }
}

/// How developer mode stands at boot.
#[derive(Debug, Clone, Copy, Default)]
pub struct Boot {
    /// The stored setting.
    pub dev_mode: bool,
    /// The running image came over WiFi and is not confirmed yet.
    pub trial: bool,
    /// The stored settings.
    pub settings: Settings,
}

/// The hardware other than the PMU and the panel.
pub trait Platform {
    type UsbError: Debug;

    /// Time since boot.
    fn now(&self) -> Duration;
    /// Which buttons are held down, indexed by [`Button`].
    fn buttons(&mut self) -> [bool; 3];
    fn usb_started(&self) -> bool;
    /// Starts the USB host. Only called once the port is known to be unpowered.
    fn usb_start(&mut self) -> Result<(), Self::UsbError>;
    /// The next pending event, without blocking.
    fn usb_poll(&mut self) -> Option<UsbEvent<Self::UsbError>>;
    /// Queues one OUT report for the FIDO interface, without blocking.
    fn fido_send(&mut self, report: &Report) -> Result<(), Self::UsbError>;
    /// Random bytes to tell our replies from others. Not for keys.
    fn nonce(&mut self) -> [u8; 8];
    /// `None` if the network task is not running.
    fn net(&self) -> Option<Net>;
    /// Stores the developer mode setting; it takes effect at the next boot.
    fn store_dev_mode(&mut self, on: bool) -> Result<(), String>;
    /// Stores what the menu changed.
    fn store_settings(&mut self, settings: Settings) -> Result<(), String>;
    /// In percent; 0 switches the backlight off.
    fn set_backlight(&mut self, percent: u8);
    /// Keeps the running image, which was on trial.
    fn keep_image(&mut self) -> Result<(), String>;
    /// Restarts the board. Only called with 5V confirmed off.
    fn reboot(&mut self);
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
    was_pressed: [bool; 3],
    dev_mode: bool,
    toggle: LongPress,
    trial: Trial,
    /// Why a reboot is due. It happens once 5V is confirmed off.
    reboot: Option<&'static str>,
    reboot_at: Option<Duration>,
    demo: Demo,
    init: InitProbe,
    menu: Menu,
    /// At the end of the last step 5V was confirmed off, the PMU set up, no
    /// warning on screen and no reboot due.
    menu_allowed: bool,
    settings: Settings,
    /// Chosen in the menu, not yet acted on.
    command: Option<Command>,
    /// Percent, from the last health check.
    battery: Option<u8>,
    /// The screen is dark for lack of input.
    asleep: bool,
    /// The current contact woke the screen, and does nothing else.
    waking: bool,
    /// Touched since the last step.
    touched: bool,
    last_input: Duration,
    /// What the backlight was last set to.
    backlight: Option<u8>,
    next_health: Duration,
    next_retry: Duration,
    warned: bool,
}

impl App {
    /// With developer mode on, a failure to start it is the caller's to show.
    pub fn new<I, D, P>(pmu: &Sy6970<I, D>, screen: &mut Screen<P>, boot: Boot) -> Self
    where
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if !pmu.maybe_on() {
            screen.set(Line::Power, OFF_PROMPT);
        }
        if !boot.dev_mode {
            screen.set(Line::Wifi, DEV_OFF);
        }
        Self {
            dev_mode: boot.dev_mode,
            toggle: LongPress::default(),
            trial: Trial::new(boot.trial),
            reboot: None,
            reboot_at: None,
            state: State::Off,
            was_pressed: [false; 3],
            demo: Demo::default(),
            init: InitProbe::default(),
            menu: Menu::default(),
            menu_allowed: false,
            settings: boot.settings,
            command: None,
            battery: None,
            asleep: false,
            waking: false,
            touched: false,
            last_input: Duration::ZERO,
            backlight: None,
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
    /// there while 5V is confirmed off, and it does not cover a warning. A
    /// contact that starts on a dark screen only lights it.
    pub fn touch(&mut self, touch: Touch) {
        self.touched = true;
        if let Touch::Down(_) = touch {
            self.waking = self.asleep;
        }
        if self.waking || !self.menu_allowed {
            return;
        }
        if let Some(command) = self.menu.touch(touch) {
            // The rows have to follow before the next tap.
            if let Command::Set(settings) = command {
                self.settings = settings;
                self.menu.set_info(self.info());
            }
            self.command = Some(command);
        }
        if self.menu.title().is_some() {
            self.demo.stop();
        }
    }

    /// Whether the touch controller may run: only with 5V confirmed off, so
    /// that it cannot disturb the PMU's bus while 5V is on.
    pub fn wants_touch<I: I2c, D: DelayNs>(&self, pmu: &Sy6970<I, D>) -> bool {
        self.state == State::Off && !pmu.maybe_on() && self.reboot.is_none()
    }

    fn info(&self) -> Info {
        Info {
            settings: self.settings,
            dev_mode: self.dev_mode,
            battery: self.battery,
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
        let input = core::mem::take(&mut self.touched) || pressed.contains(&true);
        if self.toggle.update(pressed[Button::Boot as usize], now) {
            self.toggle_dev_mode(board, screen);
        }
        self.obey(board, screen);
        match board.net() {
            Some(net) if net.installed => self.reboot = Some("Update installed: restarting"),
            Some(net) if devmode::stalled(net.last_beat, now) => {
                self.reboot = Some("Network stuck: restarting");
            }
            _ => {}
        }

        // No switching on while the last switch-off is unconfirmed, or with a
        // reboot due.
        let action = match self.reboot {
            None => demo::action(
                clicked[Button::Power as usize],
                clicked[Button::Demo as usize],
                supply(pmu, self.state),
            ),
            Some(_) => None,
        };

        if action == Some(Action::PowerOn) {
            // Before the slow part: its progress and result are status text.
            self.demo.stop();
            self.menu.close();
            screen.show_status();
            screen.set(Line::Power, "Checking the USB port...");
            screen.clear_device();
            // A dark screen would hide that for as long as this takes.
            self.light(board, supply(pmu, self.state), true, now);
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
                    screen.set(Line::Power, REFUSED);
                    screen.set(Line::Detail, &format!("VBUS {} mV", status.vbus_mv));
                }
                Err(e) => {
                    error!("5V on failed: {e:?}");
                    screen.set(Line::Power, FAILED);
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            // The press that started this may still be held.
            self.was_pressed = [true; 3];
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
        self.poll_init(board, screen);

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

        if let Some(why) = self.reboot {
            self.restart(board, pmu, screen, why);
        }

        if now >= self.next_health {
            self.next_health = now + HEALTH_PERIOD;
            let net = board.net();
            if let Some(net) = net {
                screen.set(Line::Wifi, &net.line());
            }
            // Healthy: the next update can arrive, and the PMU works.
            let healthy =
                net.is_some_and(|n| n.listening) && (pmu.is_ready() || self.state != State::Off);
            match self.trial.poll(healthy, now) {
                Some(Verdict::Keep) => match board.keep_image() {
                    Ok(()) => {
                        self.trial.confirmed();
                        info!("new image confirmed");
                    }
                    Err(e) => error!("could not confirm the image: {e}"),
                },
                Some(Verdict::RollBack) => self.reboot = Some("New image failed: rolling back"),
                None => {}
            }
            if self.state != State::Off {
                if let Err(e) = pmu.check_boost() {
                    error!("5V lost: {e:?}");
                    self.power_off(pmu, screen, FAULT, now);
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            match pmu.battery_mv() {
                Ok(mv) => {
                    self.battery = Some(battery_percent(mv));
                    screen.set(Line::Battery, &format!("battery {mv} mV"));
                }
                Err(e) => {
                    self.battery = None;
                    screen.set(Line::Battery, &format!("battery ?: {e:?}"));
                }
            }
        }

        // Last, so that everything above has had its say: the menu and the demo
        // give way to the status screen unless 5V is confirmed off, the menu also
        // to warnings and a coming reboot.
        let now = board.now();
        let supply = supply(pmu, self.state);
        let warning = WARNINGS.contains(&screen.status().power.as_str());
        self.menu_allowed = supply == Supply::Ready && self.reboot.is_none() && !warning;
        if !self.menu_allowed {
            self.menu.close();
        }
        self.light(board, supply, input || warning, now);
        self.menu.set_info(self.info());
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

    /// Acts on what was chosen in the menu.
    fn obey<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        match self.command.take() {
            Some(Command::Set(_)) => {
                // Already in use; a failure only means it will not last.
                if let Err(e) = board.store_settings(self.settings) {
                    error!("could not store the settings: {e}");
                    screen.set(Line::Detail, &format!("Settings not saved: {e}"));
                    self.menu.set_notice("NOT SAVED");
                }
            }
            Some(Command::ToggleDevMode) => {
                // What comes of it is on the status screen.
                self.menu.close();
                self.toggle_dev_mode(board, screen);
            }
            None => {}
        }
    }

    /// Sets the backlight. The screen only goes dark with 5V confirmed off and
    /// no reboot due: a dark board looks off, and must then be safe to plug in.
    /// `keep_lit` is for input and for a warning, which has to stay readable.
    fn light<B: Platform>(&mut self, board: &mut B, supply: Supply, keep_lit: bool, now: Duration) {
        let may_sleep = matches!(supply, Supply::Ready | Supply::Off) && self.reboot.is_none();
        if keep_lit || !may_sleep {
            self.last_input = now;
        }
        self.asleep = now.saturating_sub(self.last_input) >= self.settings.screen_off();
        let percent = if self.asleep {
            0
        } else {
            self.settings.brightness()
        };
        if self.backlight != Some(percent) {
            self.backlight = Some(percent);
            board.set_backlight(percent);
        }
    }

    fn toggle_dev_mode<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        // An image on trial has to prove itself with the mode as it is.
        if self.trial.is_pending() {
            screen.set(Line::Detail, "New image on trial: try again shortly");
            return;
        }
        match board.store_dev_mode(!self.dev_mode) {
            Ok(()) => {
                self.dev_mode = !self.dev_mode;
                self.reboot = Some(if self.dev_mode {
                    "Dev mode on: restarting"
                } else {
                    "Dev mode off: restarting"
                });
            }
            Err(e) => {
                error!("could not store developer mode: {e}");
                screen.set(Line::Detail, &format!("Dev mode not saved: {e}"));
            }
        }
    }

    /// Switches 5V off, then reboots once that is confirmed and the reason has
    /// been on screen for a moment.
    fn restart<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
        why: &str,
    ) where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        self.demo.stop();
        if self.state != State::Off {
            self.power_off(pmu, screen, "5V off (restarting)", board.now());
        }
        // The loop keeps retrying, and warning, until this is so.
        if pmu.maybe_on() {
            self.reboot_at = None;
            return;
        }
        screen.set(Line::Power, why);
        let now = board.now();
        let at = *self.reboot_at.get_or_insert_with(|| {
            info!("{why}");
            now + REBOOT_NOTICE
        });
        if now >= at {
            board.reboot();
        }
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
                UsbEvent::FidoReady => {
                    if self.state != State::Off {
                        let report = self.init.start(board.nonce(), board.now());
                        screen.set(Line::Fido, "INIT sent");
                        send(board, screen, &report);
                    }
                    continue;
                }
                UsbEvent::Report(report) => {
                    if let Some(outcome) = self.init.on_report(&report) {
                        info!("CTAPHID_INIT finished");
                        screen.set(Line::Fido, &outcome.line());
                    }
                    continue;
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

    /// Repeats an unanswered `INIT`, and drops it with the 5V session.
    fn poll_init<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if self.state == State::Off {
            self.init.cancel();
            return;
        }
        match self.init.poll(board.now()) {
            Some(Expired::Retry(report)) => send(board, screen, &report),
            Some(Expired::GiveUp) => {
                warn!("CTAPHID_INIT: no reply");
                screen.set(Line::Fido, &Outcome::NoReply.line());
            }
            None => {}
        }
    }
}

/// A report that cannot be queued is left to the timeout.
fn send<B, P>(board: &mut B, screen: &mut Screen<P>, report: &Report)
where
    B: Platform,
    P: DrawTarget<Color = Rgb565>,
    P::Error: Debug,
{
    if let Err(e) = board.fido_send(report) {
        error!("USB send: {e:?}");
        screen.set(Line::Detail, &format!("USB send: {e:?}"));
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
