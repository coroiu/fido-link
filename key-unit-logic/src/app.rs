//! The key unit's control loop: buttons, the 5V session, WiFi developer mode
//! and what the screen says. The firmware and the emulator both run this; hardware is reached
//! through [`Platform`], the PMU driver's I2C bus and the panel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{Debug, Display};
use core::net::Ipv4Addr;
use core::time::Duration;

use bridge_core::companion::{
    decode_request, Answer, Info as CompanionInfo, Reports, Status, Wifi,
};
use bridge_core::link::{Entropy, EntropyUnavailable, PairingRecord};
use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;
use log::{error, info, warn};

use crate::activity::{Event as Activity, Log};
use crate::approval::Ask;
use crate::auto_brightness::{AutoBrightness, READ_PERIOD};
use crate::bar::{Bar, Dongle};
use crate::battery::{LowBattery, NO_READING_MV};
use crate::companion::{
    rule, Change, Companion, Decided, Question, Rule, QUESTION_PAUSE, REPORTS_PER_PASS,
    STORE_PERIOD,
};
use crate::demo::{self, Action, Demo, Supply};
use crate::devmode::{self, LongPress, Trial, Verdict};
use crate::diagnostics::Link;
use crate::fido::{Expired, InitProbe, Outcome, Report};
use crate::health;
use crate::input::{Button, SideButton, Touch};
use crate::live::Live;
use crate::menu::{Command, Info, Menu, SETTLE_TIME};
use crate::pairing;
use crate::prompt::{Prompt, FOLLOWS, FOLLOW_ARM};
use crate::range::Range;
use crate::recent::Recent;
use crate::relay::Usage;
use crate::scene::{Scene, TICK_MS};
use crate::screen::{Line, Screen};
use crate::session::{self, Event, OffReason, State};
use crate::settings::{battery_percent, Settings};
use crate::sleep::{self, Conditions, Sleeper, Stage, SLEEP_AFTER};
use crate::sy6970::{self, Sy6970};
use crate::yubikey::{Failure, Job, Outcome as KeyOutcome, Progress};

pub const POLL: Duration = Duration::from_millis(50);
/// One FreeRTOS tick; a shorter sleep would busy-wait.
const MIN_SLEEP: Duration = Duration::from_millis(10);
const HEALTH_PERIOD: Duration = Duration::from_secs(1);
const PMU_RETRY_PERIOD: Duration = Duration::from_secs(1);
/// How often a powered port is looked at again before sleeping.
const PORT_RETRY_PERIOD: Duration = Duration::from_secs(1);
/// After a sleep that the PMU would not allow.
const SLEEP_RETRY_PERIOD: Duration = Duration::from_secs(10);
const MAY_BE_ON: &str = "5V MAY BE ON: do not plug in USB";
const OFF_PROMPT: &str = "5V off. Side button for 5V";
const REFUSED: &str = "REFUSED: unplug USB, press side button";
const FAILED: &str = "5V failed. Side button retries";
const FAULT: &str = "5V FAULT. Side button retries";
const ERROR_REFUSED: &str = "5V REFUSED: USB IN";
const ERROR_5V_ON: &str = "5V ON FAILED";
const ERROR_PMU_SETUP: &str = "PMU SETUP FAILED";
const ERROR_UNCONFIRMED: &str = "5V NOT CONFIRMED";
const ERROR_5V_FAULT: &str = "5V FAULT";
const ERROR_PMU_READ: &str = "PMU READ FAILED";
/// Errors that say more about the PMU than a failed battery reading does.
const PMU_ERRORS: [&str; 4] = [
    ERROR_PMU_SETUP,
    ERROR_UNCONFIRMED,
    ERROR_5V_FAULT,
    ERROR_5V_ON,
];
/// Power lines that a tap must not cover with the menu.
const WARNINGS: [&str; 3] = [REFUSED, FAILED, FAULT];
const NO_DEVICE: &str = "5V off: no device. Side button retries";
/// Below the power line of a key unit that has no dongle yet.
const PAIR_HINT: &str = "Pair: side button, then plug in the dongle";
/// How the `WiFi` line starts when developer mode could not start.
pub const DEV_FAILED: &str = "Dev mode failed";
const DEV_OFF: &str = "Dev mode off. Hold BOOT 3 s";
/// How long the reason for a reboot stays readable.
const REBOOT_NOTICE: Duration = Duration::from_millis(500);
/// An approval prompt is never dimmer than this, whatever is set or measured.
const PROMPT_MIN_PERCENT: u8 = 30;
/// From 5V on to the YubiKey answering `INIT`, for a menu job.
const KEY_TIMEOUT: Duration = Duration::from_secs(10);
/// For a whole job, which is longer than the YubiKey waits for a touch.
const JOB_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_OFF: &str = "5V off: idle 2 min. Press side button";
const KEY_DONE: &str = "5V off. YubiKey menu done";
const PAIRING_OVER: &str = "5V off. Pairing over";
/// How long a pairing cut off by unplugging stays on screen.
const FAILED_NOTICE: Duration = Duration::from_secs(5);

/// What the USB host reports.
pub enum UsbEvent<E> {
    /// Screen lines describing the device that enumerated.
    Attached(Vec<String>),
    Gone,
    /// The FIDO interface is open: reports can be exchanged.
    FidoReady,
    /// As [`FidoReady`](Self::FidoReady), but the device is a fido-link
    /// dongle: nothing is relayed to it.
    DongleReady,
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
    /// The button that woke the board from deep sleep.
    pub woken_by: Option<Button>,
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
    /// When the less recent of the USB host's two tasks last made progress, on
    /// the clock of [`Platform::now`]. `None` until the host has started.
    fn usb_beat(&self) -> Option<Duration>;
    /// The next pending event, without blocking.
    fn usb_poll(&mut self) -> Option<UsbEvent<Self::UsbError>>;
    /// Queues one OUT report for the FIDO interface, without blocking.
    fn fido_send(&mut self, report: &Report) -> Result<(), Self::UsbError>;
    /// Starts `job` on `channel` without blocking, with a fresh CTAP2 client.
    fn manage_start(&mut self, channel: u32, job: Job) -> Result<(), String>;
    /// An IN report for the running job. Never log it.
    fn manage_report(&mut self, report: &Report);
    /// News from the running job, without blocking.
    fn manage_poll(&mut self) -> Option<Progress>;
    /// Drops the running job, if any: it must send nothing more.
    fn manage_stop(&mut self);
    /// Keeps the computer's relayed requests from the authenticator
    /// ([`KeyRelay::hold`](crate::relay::KeyRelay::hold)) or lets them through
    /// again. Held from before a job's 5V is switched on until it is off again.
    fn relay_hold(&mut self, held: bool);
    /// Whether the relay has registrations and sign-ins shown here
    /// ([`KeyRelay::set_approval`](crate::relay::KeyRelay::set_approval)).
    fn relay_approval(&mut self, on: bool);
    /// How many links to the dongle have been lost
    /// ([`KeyRelay::link_drops`](crate::relay::KeyRelay::link_drops)).
    fn link_drops(&mut self) -> u32;
    /// Whether the range lock is on, and on which link the dongle is near
    /// ([`KeyRelay::set_range`](crate::relay::KeyRelay::set_range)). It starts
    /// off.
    fn relay_range(&mut self, lock: bool, near_on: Option<u32>);
    /// Whether the computer is using the authenticator
    /// ([`KeyRelay::usage`](crate::relay::KeyRelay::usage)).
    fn relay_use(&mut self) -> Usage;
    /// What the relay waits for the user on, if anything.
    fn asking(&mut self) -> Option<Ask>;
    /// How the oldest ended request not yet taken came out
    /// ([`KeyRelay::take_event`](crate::relay::KeyRelay::take_event)).
    fn take_event(&mut self) -> Option<Activity>;
    /// The screen shows the request with that `id`: it may go to the
    /// authenticator ([`KeyRelay::shown`](crate::relay::KeyRelay::shown)).
    /// Without blocking.
    fn shown(&mut self, id: u32);
    /// The user denies the request with that `id`
    /// ([`KeyRelay::deny`](crate::relay::KeyRelay::deny)), without blocking.
    fn deny(&mut self, id: u32);
    /// Random bytes to tell our replies from others. Not for keys.
    fn nonce(&mut self) -> [u8; 8];
    /// Random bytes for keys, or an error while none can be made.
    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable>;
    /// How the link to the dongle is, without blocking.
    fn link(&mut self) -> Link;
    /// Whether [`Platform::manage_start`] can do [`Job::Codes`] and
    /// [`Job::Code`] with [`crate::oath::run`]. That takes the YubiKey's smart
    /// card interface and the time of day.
    fn has_codes(&self) -> bool {
        false
    }
    /// The firmware's version, for the diagnostics screen.
    fn version(&self) -> &'static str;
    /// Whether a pairing is stored.
    fn paired(&mut self) -> bool;
    /// Stores a new pairing, durably.
    fn pair_save(&mut self, record: &PairingRecord) -> Result<(), String>;
    /// Keeps the link to the dongle down, while a dongle is in the port or the
    /// pairing is being forgotten. Drops a link that is up.
    fn link_pause(&mut self, paused: bool);
    /// Erases the stored pairing, so that nothing can load or save it any more.
    /// Whatever physical erasure is left happens at the next boot, which the
    /// caller brings about. An error: nothing was forgotten.
    fn forget_pairing(&mut self) -> Result<(), String>;
    /// `None` if the network task is not running.
    fn net(&self) -> Option<Net>;
    /// Stores the developer mode setting; it takes effect at the next boot.
    fn store_dev_mode(&mut self, on: bool) -> Result<(), String>;
    /// Stores what the menu changed.
    fn store_settings(&mut self, settings: Settings) -> Result<(), String>;
    /// The next companion report from the dongle, without blocking. It may
    /// carry a `WiFi` password: never log it. A build whose link is not
    /// authenticated must give none.
    fn companion_poll(&mut self) -> Option<Report> {
        None
    }
    /// Sends an answer to the dongle, without blocking.
    fn companion_send(&mut self, _reports: Reports) {}
    /// Whether a `WiFi` network is stored. One built into the image does not
    /// count ([`crate::wifi`]).
    fn wifi_set(&mut self) -> bool {
        false
    }
    /// Stores the `WiFi` network, or with `None` removes it, durably. The error
    /// must not quote the password.
    fn store_wifi(&mut self, _wifi: Option<&Wifi>) -> Result<(), String> {
        Err("no WiFi store".into())
    }
    /// In percent; 0 switches the backlight off.
    fn set_backlight(&mut self, percent: u8);
    /// The light sensor's counts, without waiting; `None` if there is no new
    /// reading. It shares the PMU's bus, so this is only called with 5V
    /// confirmed off.
    fn ambient_light(&mut self) -> Option<u16>;
    /// Puts the light sensor in standby. Only called with 5V confirmed off.
    fn light_standby(&mut self);
    /// Shuts the link to the dongle and its radio down (`true`), without
    /// blocking, or brings them back.
    fn link_park(&mut self, park: bool);
    /// Whether that shutting down is complete.
    fn link_parked(&mut self) -> bool;
    /// The link is wanted and cannot come back without a restart, as shutting
    /// it down failed ([`health::Radio`]).
    fn link_stuck(&self) -> bool;
    /// Shuts the panel down and puts the board into deep sleep until one of the
    /// `wake` buttons is pressed, which boots it afresh. It may return first:
    /// the control loop does nothing more.
    fn deep_sleep(&mut self, wake: &[Button]);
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
    screen.set(Line::Title, "fido-link key unit");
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

/// The platform's generator, for keys.
struct Keys<'a, B>(&'a mut B);

impl<B: Platform> Entropy for Keys<'_, B> {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        self.0.secure_random(out)
    }
}

/// A menu job and the 5V session around it.
struct Run {
    /// Until it has been handed to the platform.
    job: Option<Job>,
    mutates: bool,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    /// The busy screen has yet to be drawn: switching 5V on blocks.
    Start,
    Power,
    /// Waiting for the YubiKey to answer `INIT`.
    Device {
        deadline: Duration,
    },
    Working {
        deadline: Duration,
    },
}

impl Run {
    fn new(job: Job) -> Self {
        Self {
            mutates: job.mutates(),
            job: Some(job),
            phase: Phase::Start,
        }
    }

    /// Whether an interruption now leaves the outcome unknown.
    fn unknown(&self) -> bool {
        self.mutates && matches!(self.phase, Phase::Working { .. })
    }
}

pub struct App {
    state: State,
    side: SideButton,
    /// The demo was tapped since the last step.
    demo_tap: bool,
    dev_mode: bool,
    toggle: LongPress,
    trial: Trial,
    /// Why a reboot is due. It happens once 5V is confirmed off.
    reboot: Option<&'static str>,
    reboot_at: Option<Duration>,
    demo: Demo,
    /// The scenes for what is really going on.
    live: Live,
    /// The YubiKey has answered `INIT` in this 5V session.
    key_ready: bool,
    init: InitProbe,
    menu: Menu,
    /// At the end of the last step 5V was confirmed off, the PMU set up, no
    /// warning on screen and no reboot due.
    menu_allowed: bool,
    settings: Settings,
    /// Requests from the computer for the key unit itself.
    companion: Companion,
    /// The settings as last stored.
    saved: Settings,
    /// When settings were last written.
    stored_at: Option<Duration>,
    /// The computer changed a setting that is not written yet.
    save_due: bool,
    /// The last write of the settings failed.
    store_failed: bool,
    /// Chosen in the menu, not yet acted on.
    command: Option<Command>,
    /// The YubiKey job in progress.
    run: Option<Run>,
    /// A request from the computer is on screen, waiting for the user.
    prompt: Option<Prompt>,
    /// When a question was last on screen.
    asked_at: Option<Duration>,
    /// Recent requests, in RAM only.
    activity: Log,
    /// When 5V was last in use, or off.
    used_at: Duration,
    /// [`Usage::reports`] at the last pass.
    reports_seen: u32,
    /// What the relay was last told about approval.
    approval_told: Option<bool>,
    range: Range,
    /// The range lock is on and the dongle out of range.
    out_of_range: bool,
    /// What the relay was last told about the range.
    range_told: (bool, Option<u32>),
    /// A dongle is in the port.
    pairing: Option<pairing::Flow>,
    /// Until when the failure of a pairing cut off by unplugging is shown.
    cut_off: Option<Duration>,
    /// Whether a pairing is stored; `None` until asked.
    paired: Option<bool>,
    /// Millivolts, from the last health check.
    battery_mv: Option<u16>,
    low_battery: LowBattery,
    /// From the last health check.
    charging: bool,
    link: Link,
    /// Developer mode's, while on the network.
    address: Option<Ipv4Addr>,
    version: &'static str,
    /// [`Platform::has_codes`].
    codes: bool,
    /// The last thing that went wrong since boot, for the diagnostics screen.
    /// Only fixed texts: an error's own may quote what came from outside.
    last_error: Option<&'static str>,
    /// For the diagnostics log screen.
    recent: Recent,
    /// When 5V was last switched on, for timing the YubiKey's start.
    on_since: Duration,
    /// 5V was on at the end of the last step.
    was_on: bool,
    /// The last battery reading failed.
    read_failed: bool,
    /// 5V is confirmed off.
    five_volts_off: bool,
    /// The screen is dark for lack of input.
    asleep: bool,
    /// [`App::last_input`] as the screen went dark, and when that was. It stays
    /// dark until there is input, whatever the computer sets the time to.
    dark_input: Duration,
    dark_since: Duration,
    /// The current contact woke the screen, and does nothing else.
    waking: bool,
    /// Touched since the last step.
    touched: bool,
    last_input: Duration,
    /// What the backlight was last set to.
    backlight: Option<u8>,
    /// Holds its level while 5V is on: the sensor is not read then.
    auto: AutoBrightness,
    next_light: Duration,
    next_health: Duration,
    next_retry: Duration,
    warned: bool,
    sleeper: Sleeper,
    /// No attempt to sleep before this.
    next_sleep: Duration,
    /// The button that woke the board, until the first step has acted on it.
    woken_by: Option<Button>,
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
        let mut recent = Recent::default();
        recent.note("STARTED", Duration::ZERO);
        let last_error = (!pmu.is_ready()).then_some(ERROR_PMU_SETUP);
        if let Some(error) = last_error {
            recent.fail(error, Duration::ZERO);
        }
        Self {
            last_error,
            recent,
            on_since: Duration::ZERO,
            was_on: false,
            read_failed: false,
            five_volts_off: !pmu.maybe_on(),
            dev_mode: boot.dev_mode,
            toggle: LongPress::default(),
            trial: Trial::new(boot.trial),
            reboot: None,
            reboot_at: None,
            state: State::Off,
            side: SideButton::default(),
            demo_tap: false,
            demo: Demo::default(),
            live: Live::default(),
            key_ready: false,
            init: InitProbe::default(),
            menu: Menu::default(),
            menu_allowed: false,
            settings: boot.settings,
            companion: Companion::default(),
            saved: boot.settings,
            stored_at: None,
            save_due: false,
            store_failed: false,
            command: None,
            run: None,
            prompt: None,
            asked_at: None,
            activity: Log::default(),
            used_at: Duration::ZERO,
            reports_seen: 0,
            approval_told: None,
            range: Range::default(),
            out_of_range: false,
            range_told: (false, None),
            pairing: None,
            cut_off: None,
            paired: None,
            battery_mv: None,
            low_battery: LowBattery::default(),
            charging: false,
            link: Link::default(),
            address: None,
            version: "",
            codes: false,
            asleep: false,
            dark_input: Duration::ZERO,
            dark_since: Duration::ZERO,
            waking: false,
            touched: false,
            last_input: Duration::ZERO,
            backlight: None,
            auto: AutoBrightness::default(),
            next_light: Duration::ZERO,
            next_health: Duration::ZERO,
            next_retry: Duration::ZERO,
            warned: false,
            sleeper: Sleeper::default(),
            next_sleep: Duration::ZERO,
            woken_by: boot.woken_by,
        }
    }

    /// The 5V session.
    pub fn state(&self) -> State {
        self.state
    }

    /// A touch on the screen. A tap opens the menu; like the demo, it is only
    /// there while 5V is confirmed off, and it does not cover a warning. A
    /// contact that starts on a dark screen only lights it. While a request
    /// is on screen, a tap on `DENY` denies it, and while the computer asks for a
    /// change, a held finger or a tap on `DENY`.
    pub fn touch(&mut self, touch: Touch) {
        self.touched = true;
        if let Touch::Down(_) = touch {
            self.waking = self.asleep;
        }
        // Only up with 5V on, when the screen is never dark.
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.touch(touch);
            return;
        }
        if let Some(question) = self.companion.question.as_mut() {
            question.touch(touch);
            return;
        }
        if self.waking || !self.menu_allowed || self.run.is_some() {
            return;
        }
        // A tap on the demo moves it on.
        if self.demo.is_showing() {
            self.demo_tap |= matches!(touch, Touch::Up(_));
            return;
        }
        if let Some(command) = self.menu.touch(touch) {
            self.take(command);
        }
    }

    /// The finger is gone without an `Up`: a held confirmation must not count.
    pub fn touch_lost(&mut self) {
        self.menu.cancel_contact();
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.touch_lost();
        }
        if let Some(question) = self.companion.question.as_mut() {
            question.touch_lost();
        }
    }

    fn take(&mut self, command: Command) {
        // The rows have to follow before the next tap.
        if let Command::Set(settings) = command {
            self.settings = settings;
            self.menu.set_info(self.info());
        }
        self.command = Some(command);
    }

    /// Whether the touch controller may run: only with 5V confirmed off, so
    /// that it cannot disturb the PMU's bus while 5V is on. The exception is a
    /// request waiting for approval, which can only happen with 5V on, or a
    /// question of the computer's asked then; the PMU
    /// driver then puts it back in reset before it switches 5V off
    /// ([`Sy6970::before_off`]).
    pub fn wants_touch<I: I2c, D: DelayNs>(&self, pmu: &Sy6970<I, D>) -> bool {
        let off = self.state == State::Off && !pmu.maybe_on() && self.run.is_none();
        let question = self.prompt.is_some() || self.companion.question.is_some();
        let asking = self.state != State::Off && question;
        (off || asking) && self.reboot.is_none() && self.sleeper.stage() != Stage::Sleep
    }

    /// The recent requests, newest first.
    pub fn activity(&self) -> &Log {
        &self.activity
    }

    /// The diagnostics log, newest first.
    pub fn recent(&self) -> &Recent {
        &self.recent
    }

    /// Something went wrong: the diagnostics screen's last error, and a log
    /// line. Fixed texts only, as for [`Recent`].
    fn fail(&mut self, what: &'static str, now: Duration) {
        self.last_error = Some(what);
        self.recent.fail(what, now);
    }

    /// What is on screen waiting for approval, if anything.
    pub fn prompt(&self) -> Option<&Ask> {
        self.prompt.as_ref().map(Prompt::ask)
    }

    /// What the computer asks to change, if that is on screen.
    pub fn question(&self) -> Option<&Change> {
        self.companion.question.as_ref().map(|q| &q.change)
    }

    /// What the menu and the diagnostics screen show.
    pub fn info(&self) -> Info {
        Info {
            settings: self.settings,
            dev_mode: self.dev_mode,
            battery: self.battery_mv.map(battery_percent),
            paired: self.paired == Some(true),
            low_battery: self.low_battery.is_low(),
            battery_mv: self.battery_mv,
            link: self.link,
            address: self.address,
            out_of_range: self.out_of_range,
            five_volts_off: self.five_volts_off,
            last_error: self.last_error,
            version: self.version,
            codes: self.codes,
        }
    }

    /// What the status bar shows.
    fn bar(&self) -> Bar {
        let dongle = if self.paired != Some(true) {
            Dongle::Unpaired
        } else if !matches!(self.link, Link::Up { .. }) {
            Dongle::Down
        } else if self.out_of_range {
            Dongle::OutOfRange
        } else {
            Dongle::Up
        };
        Bar {
            battery: self
                .battery_mv
                .filter(|&mv| mv >= NO_READING_MV)
                .map(battery_percent),
            low_battery: self.low_battery.is_low(),
            charging: self.charging,
            dongle,
            dev_mode: self.dev_mode,
        }
    }

    /// The pairing screen that is showing, if any.
    pub fn pairing_scene(&self, now: Duration) -> Option<Scene> {
        match &self.pairing {
            Some(flow) => Some(flow.scene(now)),
            None => self
                .cut_off
                .filter(|until| now < *until)
                .map(|_| Scene::PairingFailed),
        }
    }

    /// The scene showing for what is really going on, if any.
    pub fn live_scene(&self) -> Option<Scene> {
        self.live.showing()
    }

    /// [`Menu::code_lines`].
    pub fn code_lines(&self) -> Vec<String> {
        self.menu.code_lines()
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
        if self.sleeper.stage() == Stage::Sleep {
            return POLL;
        }
        let now = board.now();
        let pressed = board.buttons();
        let down = pressed[Button::Power as usize] || pressed[Button::Demo as usize];
        let mut clicked = self.side.update(down, now);
        // The press that woke the board also switches 5V on.
        if self.woken_by.take().is_some() {
            clicked = true;
            self.side.consume();
        }
        let input = core::mem::take(&mut self.touched) || pressed.contains(&true);
        if self.paired.is_none() {
            self.paired = Some(board.paired());
        }
        // Before the link: a signal is never taken for a later link's.
        let link_drops = board.link_drops();
        let link = board.link();
        self.note_link(link, now);
        self.link = link;
        self.version = board.version();
        self.codes = board.has_codes();
        if let Some(command) = self.menu.tick(now) {
            self.take(command);
        }
        if self.toggle.update(pressed[Button::Boot as usize], now) {
            self.toggle_dev_mode(board, screen);
        }
        self.obey(board, screen);
        if self.approval_told != Some(self.settings.approval()) {
            self.approval_told = Some(self.settings.approval());
            board.relay_approval(self.settings.approval());
        }
        // Before the tap below: no answer counts once out of range.
        self.follow_range(board, link_drops, link, now);
        if let Some(id) = self.prompt.as_mut().and_then(Prompt::take_deny) {
            board.deny(id);
        }
        // Before the menu's commands, so that forgetting wipes these too.
        while let Some(event) = board.take_event() {
            self.activity.record(event, now);
        }
        let net = board.net();
        self.address = net.and_then(|net| net.address);
        match net {
            Some(net) if net.installed => self.reboot = Some("Update installed: restarting"),
            Some(net) if devmode::stalled(net.last_beat, now) => {
                self.reboot = Some("Network stuck: restarting");
            }
            _ => {}
        }

        // The side button cancels a menu job, and does nothing else.
        let cancel = self.run.is_some() && clicked;
        if cancel {
            let unknown = self.run.as_ref().is_some_and(Run::unknown);
            self.finish_job(
                board,
                pmu,
                screen,
                KeyOutcome::Failed(Failure::Cancelled { unknown }),
            );
        } else if self.reboot.is_none() {
            self.start_job(board, pmu, screen);
        }

        // No switching on while the last switch-off is unconfirmed, or with a
        // reboot due.
        let action = match self.reboot {
            // The side button denies, and still switches 5V off.
            None if self.prompt.is_some() && clicked => {
                if let Some(prompt) = self.prompt.as_ref() {
                    board.deny(prompt.ask().id);
                }
                Some(Action::PowerOff)
            }
            // Likewise for what the computer asks for. It was on screen: it is
            // only ever asked at the end of a pass.
            None if self.companion.question.is_some() && clicked => {
                if let Some(question) = self.companion.question.as_mut() {
                    question.deny();
                }
                (self.state != State::Off).then_some(Action::PowerOff)
            }
            // The dongle's screens have the button to themselves.
            None if self.pairing.is_some() => self.pairing_buttons(board, screen, clicked, now),
            None if !cancel && self.run.is_none() => demo::action(clicked, supply(pmu, self.state)),
            _ => None,
        };

        if action == Some(Action::PowerOn) {
            // Before the slow part: its progress and result are status text.
            self.cut_off = None;
            self.demo.stop();
            self.menu.close();
            screen.show_status();
            screen.set(Line::Power, "Checking the USB port...");
            screen.clear_device();
            // A dark screen would hide that for as long as this takes.
            self.light(board, supply(pmu, self.state), true, now);
            // Left over from the last time 5V was on.
            while board.usb_poll().is_some() {}
            let started = board.now();
            match power_on(pmu, board) {
                Ok(()) => {
                    self.powered_on(started, board.now());
                    screen.set(Line::Power, "5V on. Waiting for a device");
                    screen.set(Line::Detail, "");
                }
                Err(PowerOnError::Pmu(sy6970::Error::InputPresent(status))) => {
                    warn!("refusing 5V, port is powered: {status:?}");
                    screen.set(Line::Power, REFUSED);
                    self.fail(ERROR_REFUSED, board.now());
                    screen.set(Line::Detail, &format!("VBUS {} mV", status.vbus_mv));
                }
                Err(e) => {
                    error!("5V on failed: {e:?}");
                    screen.set(Line::Power, FAILED);
                    self.fail(ERROR_5V_ON, board.now());
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            // The press that started this may still be held.
            self.side.consume();
        } else if action == Some(Action::PowerOff) {
            self.power_off(pmu, screen, "5V off (button)", now);
        } else if core::mem::take(&mut self.demo_tap) && self.demo.is_showing() {
            self.demo.next(now);
        }

        self.handle_usb(board, pmu, screen);
        self.check_health(board);
        if let Some(flow) = self.pairing.as_mut() {
            if flow.expired(board.now()) {
                self.power_off(pmu, screen, PAIRING_OVER, board.now());
            }
        }

        let (next, off) = session::step(self.state, Event::Tick, board.now());
        self.state = next;
        if let Some(reason) = off {
            if reason == OffReason::NoDevice {
                self.fail("NO DEVICE FOUND", now);
            }
            turn_off(pmu, screen, reason);
        }
        self.check_idle(board, pmu, screen);
        self.poll_init(board, pmu, screen);
        self.poll_job(board, pmu, screen);

        // Every path that leaves 5V unconfirmed or the PMU unset ends up here.
        if self.state == State::Off && !pmu.is_ready() && now >= self.next_retry {
            self.next_retry = now + PMU_RETRY_PERIOD;
            if let Err(e) = pmu.init() {
                error!("PMU init: {e:?}");
                screen.set(Line::Detail, &format!("PMU init: {e:?}"));
                self.fail(ERROR_PMU_SETUP, now);
            }
        }
        if self.state == State::Off && pmu.maybe_on() {
            self.fail(ERROR_UNCONFIRMED, now);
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
                        self.recent.note("UPDATE KEPT", now);
                    }
                    Err(e) => {
                        error!("could not confirm the image: {e}");
                        self.fail("IMAGE NOT KEPT", now);
                    }
                },
                Some(Verdict::RollBack) => self.reboot = Some("New image failed: rolling back"),
                None => {}
            }
            if self.state != State::Off {
                // The one place the PMU's watchdog is fed, so that it expires
                // if this loop stops. Not with a restart due, as for a hung
                // USB task.
                let feed = self.reboot.is_none();
                let alive = pmu
                    .check_boost()
                    .and_then(|()| if feed { pmu.feed() } else { Ok(()) });
                if let Err(e) = alive {
                    error!("5V lost: {e:?}");
                    self.power_off(pmu, screen, FAULT, now);
                    self.fail(ERROR_5V_FAULT, now);
                    screen.set(Line::Detail, &format!("{e:?}"));
                }
            }
            // The ADC only converts once the PMU is set up.
            let converting = pmu.is_ready() || self.state != State::Off;
            let read = pmu.battery_mv();
            self.battery_mv = read.as_ref().ok().copied();
            if self
                .low_battery
                .update(self.battery_mv.filter(|_| converting))
            {
                warn!("battery low");
                self.recent.note("BATTERY LOW", now);
                // Once: light the screen for one timeout. It may go dark again,
                // as keeping it lit would drain what is left.
                self.last_input = now;
            }
            screen.set_low_battery(self.low_battery.is_low());
            self.charging = pmu.charging().unwrap_or(false);
            let failed_before = core::mem::replace(&mut self.read_failed, read.is_err());
            match read {
                Ok(mv) if self.low_battery.is_low() => {
                    screen.set(Line::Battery, &format!("LOW BATTERY: {mv} mV, charge soon"));
                }
                Ok(mv) => screen.set(Line::Battery, &format!("battery {mv} mV")),
                Err(e) => {
                    // A run of failures counts once.
                    if !failed_before {
                        self.recent.fail(ERROR_PMU_READ, now);
                        if !self.last_error.is_some_and(|e| PMU_ERRORS.contains(&e)) {
                            self.last_error = Some(ERROR_PMU_READ);
                        }
                    }
                    screen.set(Line::Battery, &format!("battery ?: {e:?}"));
                }
            }
        }

        // However 5V went off, the dongle is unpowered now.
        if self.state == State::Off && self.pairing.take().is_some() {
            board.link_pause(false);
        }

        // Last, so that everything above has had its say: the menu and the demo
        // give way to the status screen unless 5V is confirmed off, the menu also
        // to warnings and a coming reboot.
        let now = board.now();
        let supply = supply(pmu, self.state);
        self.five_volts_off = self.state == State::Off && !pmu.maybe_on();
        if self.was_on && self.five_volts_off {
            self.was_on = false;
            self.recent.note("5V OFF", now);
        }
        let warning = WARNINGS.contains(&screen.status().power.as_str());
        if self.run.is_some() && (self.reboot.is_some() || warning) {
            let unknown = self.run.as_ref().is_some_and(Run::unknown);
            self.finish_job(
                board,
                pmu,
                screen,
                KeyOutcome::Failed(Failure::Cancelled { unknown }),
            );
        }
        // Like the menu, a question gives way to a warning and a coming reboot.
        let ask = if self.state != State::Off
            && self.reboot.is_none()
            && !warning
            && self.run.is_none()
            && self.pairing.is_none()
        {
            board.asking()
        } else {
            None
        };
        self.prompt = Prompt::follow(self.prompt.take(), ask, now);
        if self.prompt.is_some() {
            self.asked_at = Some(now);
        }
        self.menu_allowed =
            (supply == Supply::Ready || self.run.is_some()) && self.reboot.is_none() && !warning;
        if !self.menu_allowed {
            self.menu.close();
        }
        // With 5V confirmed off and the PMU answering, nothing on its bus can
        // be in the way of a switch-off.
        if self.state == State::Off
            && pmu.is_ready()
            && self.run.is_none()
            && now >= self.next_light
        {
            self.next_light = now + READ_PERIOD;
            if let Some(counts) = board.ambient_light() {
                self.auto.reading(counts);
            }
        }
        // After all of the above, so that a question gives way to it.
        self.serve_companion(board, screen, link_drops, link, warning, now);
        if self.companion.question.is_some() {
            // A sign-in that follows it arms as one that follows another does,
            // and the menu underneath forgets a finger it will not see lifted.
            self.asked_at = Some(now);
            self.menu.cancel_contact();
        }
        self.flush_settings(board, screen, false);
        let keep_lit = input || warning || self.run.is_some() || self.prompt.is_some();
        self.light(board, supply, keep_lit, now);
        if self.asleep {
            self.menu.lock();
        }
        self.menu.set_info(self.info());
        self.menu.set_activity(&self.activity, now);
        self.menu.set_recent(&self.recent, now);
        let demo = self.demo.frame(supply, now);
        // How to pair, where a pairing is what is missing.
        if self.paired == Some(false) && self.five_volts_off {
            screen.set(Line::Fido, PAIR_HINT);
        }
        // The art stands for a working session or, with 5V confirmed off, for a
        // key unit at rest. Only while all is well: whatever is wrong is in the
        // status text, as is an update on trial or a coming restart.
        let powered = self.state != State::Off && self.key_ready;
        let resting =
            supply == Supply::Ready && self.five_volts_off && screen.status().power != NO_DEVICE;
        let scenes = (powered || resting)
            && self.paired == Some(true)
            && self.run.is_none()
            && self.reboot.is_none()
            && !self.trial.is_pending()
            && !warning
            && !self.low_battery.is_low()
            && !self.read_failed
            && screen.status().detail.is_empty()
            && !screen.status().wifi.starts_with(DEV_FAILED);
        // Like the menu, a pairing screen gives way to a warning.
        let pairing = match &self.pairing {
            Some(flow) => Some((flow.scene(now), flow.tick(now))),
            None => self
                .cut_off
                .filter(|until| now < *until && demo.is_none())
                .map(|until| {
                    let shown = (now + FAILED_NOTICE).saturating_sub(until);
                    (
                        Scene::PairingFailed,
                        (shown.as_millis() / u128::from(TICK_MS)) as u32,
                    )
                }),
        }
        .filter(|_| !warning && self.reboot.is_none());
        screen.set_bar(self.bar());
        let mut live = None;
        if let Some(prompt) = &self.prompt {
            screen.show_frame(|frame| prompt.draw(frame, now));
            // Only now, so that the authenticator never asks for a touch that
            // the screen does not explain.
            board.shown(prompt.ask().id);
        } else if let Some(question) = &self.companion.question {
            screen.show_frame(|frame| question.draw(frame, now));
        } else if self.menu.title().is_some() {
            screen.show_frame(|frame| self.menu.draw(frame));
        } else if let Some((scene, tick)) = pairing.or(demo) {
            screen.show_scene(scene, tick);
        } else if scenes && !self.asleep {
            // Not while dark: nothing would see it, and it costs power.
            let linked = matches!(self.link, Link::Up { .. }) && !self.out_of_range;
            let shot = self.live.shot(linked, now);
            live = Some(shot);
            screen.show_live(shot);
        } else if !scenes {
            screen.show_status();
        }
        if live.is_none() {
            self.live.hide();
        }

        let conditions = Conditions {
            supply,
            input_present: false,
            job: self.run.is_some(),
            pairing: self.pairing.is_some(),
            warning,
            prompt: self.prompt.is_some() || self.companion.question.is_some(),
            reboot: self.reboot.is_some(),
            command: self.command.is_some(),
            dev_mode: self.dev_mode,
            trial: self.trial.is_pending(),
            button_down: sleep::WAKE.iter().any(|&b| pressed[b as usize]),
        };
        self.maybe_sleep(board, pmu, screen, conditions, now);

        if self.run.is_some() {
            // Reports go through this loop.
            return MIN_SLEEP;
        }
        let now = board.now();
        self.pairing
            .as_ref()
            .map(|flow| flow.until_next_tick(now))
            .or_else(|| self.demo.until_next_tick(now))
            .or_else(|| self.live.until_next_tick(now))
            .map_or(POLL, |left| left.clamp(MIN_SLEEP, POLL))
    }

    /// Switches 5V off once nothing has used it for [`session::IDLE_LIMIT`].
    /// In use: a report between the computer and the authenticator (keepalives
    /// too), a request being read or waiting for the user, a menu job or a
    /// dongle in the port. Switching 5V on starts the time.
    fn check_idle<B, I, D, P>(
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
        let usage = board.relay_use();
        let reports = core::mem::replace(&mut self.reports_seen, usage.reports);
        let now = board.now();
        self.live.observe(usage, self.state != State::Off, now);
        if self.state == State::Off
            || usage.busy
            || usage.reports != reports
            || self.run.is_some()
            || self.pairing.is_some()
        {
            self.used_at = now;
        } else if now.saturating_sub(self.used_at) >= session::IDLE_LIMIT {
            self.recent.note("IDLE 2 MIN", now);
            self.power_off(pmu, screen, IDLE_OFF, now);
        }
    }

    /// Has the board restart for a task that will not recover by itself.
    fn check_health<B: Platform>(&mut self, board: &mut B) {
        if self.reboot.is_some() {
            return;
        }
        let now = board.now();
        if board
            .usb_beat()
            .is_some_and(|beat| health::usb_stalled(beat, now))
        {
            self.fail("USB STUCK", now);
            self.reboot = Some("USB stuck: restarting");
        } else if board.link_stuck() && self.run.is_none() && self.pairing.is_none() {
            // Not urgent: a YubiKey job or a pairing, which do without the
            // link, finish first.
            self.fail("BLUETOOTH STUCK", now);
            self.reboot = Some("Bluetooth stuck: restarting");
        }
    }

    /// Parks the link and sleeps once the screen has been dark for long enough,
    /// if nothing is against it.
    fn maybe_sleep<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
        mut conditions: Conditions,
        now: Duration,
    ) where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let due = self.asleep
            && now.saturating_sub(self.dark_since) >= SLEEP_AFTER
            && now >= self.next_sleep;
        let mut wanted = due && conditions.allow_but_for_input();
        if wanted {
            conditions.input_present = pmu.input_present();
            wanted = conditions.allow();
            if !wanted {
                self.next_sleep = now + PORT_RETRY_PERIOD;
            }
        }
        let parked = matches!(self.sleeper.stage(), Stage::Parking { .. }) && board.link_parked();
        match self.sleeper.poll(wanted, parked, now) {
            sleep::Do::Nothing => {}
            sleep::Do::Park => {
                info!("going to sleep: parking the link");
                board.link_park(true);
            }
            sleep::Do::Unpark => {
                info!("staying awake");
                board.link_park(false);
            }
            sleep::Do::Sleep => {
                if !parked {
                    warn!("the link did not park");
                }
                // Read again: the pass may have taken a while.
                let buttons = board.buttons();
                if sleep::WAKE.iter().any(|&b| buttons[b as usize]) {
                    self.sleeper.abort();
                    board.link_park(false);
                    return;
                }
                self.flush_settings(board, screen, true);
                board.light_standby();
                match pmu.prepare_sleep() {
                    Ok(()) => {
                        info!("deep sleep");
                        board.deep_sleep(&sleep::WAKE);
                    }
                    Err(e) => {
                        error!("not sleeping: {e:?}");
                        self.fail("NOT SLEEPING", now);
                        self.next_sleep = now + SLEEP_RETRY_PERIOD;
                        self.sleeper.abort();
                        board.link_park(false);
                    }
                }
            }
        }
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
                if !self.save_settings(board, screen) {
                    self.menu.set_notice("NOT SAVED");
                }
            }
            Some(Command::ToggleDevMode) => {
                // What comes of it is on the status screen.
                self.menu.close();
                self.toggle_dev_mode(board, screen);
            }
            Some(Command::ForgetPairing) => self.forget(board, screen),
            Some(Command::Demo) => {
                self.menu.close();
                self.demo.stop();
                self.demo.next(board.now());
            }
            Some(Command::Yubikey(job)) => {
                // Before 5V goes on for it.
                board.relay_hold(true);
                self.demo.stop();
                self.run = Some(Run::new(job));
            }
            None => {}
        }
    }

    /// Writes the settings, which are in use already: a failure only means they
    /// will not last. False if it failed.
    fn save_settings<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>) -> bool
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        self.stored_at = Some(board.now());
        let stored = board.store_settings(self.settings);
        self.store_failed = stored.is_err();
        match stored {
            Ok(()) => {
                self.saved = self.settings;
                true
            }
            Err(e) => {
                error!("could not store the settings: {e}");
                screen.set(Line::Detail, &format!("Settings not saved: {e}"));
                self.fail("SETTINGS NOT SAVED", board.now());
                false
            }
        }
    }

    /// Writes what the computer changed, if it differs from what is stored: at
    /// most every [`STORE_PERIOD`] to spare the flash, or at once before the
    /// board sleeps or restarts. A failed write is tried again.
    fn flush_settings<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>, at_once: bool)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let now = board.now();
        let due = at_once
            || self
                .stored_at
                .is_none_or(|at| now.saturating_sub(at) >= STORE_PERIOD);
        if self.save_due && due {
            let stored = self.settings == self.saved || self.save_settings(board, screen);
            self.save_due = !stored;
        }
    }

    /// Answers the computer's requests for the key unit, and ends the question
    /// that one of them put on screen. None of this is use: it keeps neither 5V
    /// on nor the screen lit, and does not put sleep off.
    fn serve_companion<B, P>(
        &mut self,
        board: &mut B,
        screen: &mut Screen<P>,
        link_drops: u32,
        link: Link,
        warning: bool,
        now: Duration,
    ) where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let down = matches!(link, Link::Down { .. });
        if down || link_drops != self.companion.link_drops {
            self.companion.link_drops = link_drops;
            self.companion.inbox.reset();
        }
        // Nobody is left to answer: the dongle says `NoKeyUnit`.
        let lost = self
            .companion
            .question
            .as_ref()
            .is_some_and(|q| down || q.link_drops != link_drops);
        if lost {
            self.companion.question = None;
        }
        // A sign-in always wins, as does whatever else needs the screen.
        let busy = board.asking().is_some()
            || self.run.is_some()
            || self.pairing.is_some()
            // A held confirmation must not be interrupted.
            || self.menu.hold_to_confirm()
            || self.trial.is_pending()
            || self.reboot.is_some()
            || warning;
        if let Some(mut question) = self.companion.question.take() {
            let ended = if busy {
                Some(Status::Interrupted)
            } else {
                match question.tick(now) {
                    None => None,
                    Some(Decided::Allowed) => Some(self.apply(board, screen, question.change)),
                    Some(decided) => {
                        self.companion.quiet_until = now + QUESTION_PAUSE;
                        Some(if decided == Decided::Denied {
                            Status::Denied
                        } else {
                            Status::TimedOut
                        })
                    }
                }
            };
            match ended {
                Some(status) => {
                    let answer = Answer::new(question.id, question.operation, status);
                    board.companion_send(answer.encode().reports());
                }
                None => self.companion.question = Some(question),
            }
        }
        for _ in 0..REPORTS_PER_PASS {
            let Some(report) = board.companion_poll() else {
                break;
            };
            if down {
                continue;
            }
            let Some(message) = self.companion.inbox.push(&report) else {
                continue;
            };
            let answer = match decode_request(message.as_bytes()) {
                Err(refused) => refused.into(),
                // One at a time.
                Ok((id, request)) if self.companion.question.is_some() => {
                    Answer::new(id, request.operation(), Status::Busy)
                }
                Ok((id, request)) => {
                    let operation = request.operation();
                    let status = match rule(request, self.settings, self.saved, board.wifi_set()) {
                        Rule::Info => {
                            let info = self.companion_info(board);
                            board.companion_send(Answer::info(id, info).encode().reports());
                            continue;
                        }
                        Rule::Answer(status) => status,
                        Rule::Use(settings) => self.use_settings(board, screen, settings),
                        Rule::Ask(_) if busy || now < self.companion.quiet_until => Status::Busy,
                        Rule::Ask(change) => {
                            // As a sign-in: one that follows another arms later.
                            let follows = self
                                .asked_at
                                .is_some_and(|at| now.saturating_sub(at) < FOLLOWS);
                            let arm = if follows { FOLLOW_ARM } else { SETTLE_TIME };
                            self.companion.question =
                                Some(Question::new(id, operation, change, link_drops, arm, now));
                            Status::Asking
                        }
                    };
                    Answer::new(id, operation, status)
                }
            };
            board.companion_send(answer.encode().reports());
        }
    }

    fn companion_info<B: Platform>(&self, board: &mut B) -> CompanionInfo {
        let mut info = CompanionInfo::new(self.version);
        info.approval = self.settings.approval();
        info.range_lock = self.settings.range_lock();
        info.wifi_set = board.wifi_set();
        info.battery_percent = self.battery_mv.map(battery_percent);
        info.rssi_dbm = match self.link {
            Link::Up { rssi } => rssi,
            Link::Down { .. } => None,
        };
        info.brightness = if self.settings.auto_brightness() {
            0
        } else {
            self.settings.brightness()
        };
        info.screen_off_s = self.settings.screen_off_seconds();
        info
    }

    /// A free setting from the computer: in use at once, written when due.
    fn use_settings<B, P>(
        &mut self,
        board: &mut B,
        screen: &mut Screen<P>,
        settings: Settings,
    ) -> Status
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if settings == self.settings && settings == self.saved {
            return Status::Ok;
        }
        self.settings = settings;
        self.save_due = true;
        self.flush_settings(board, screen, false);
        // Pending is `Ok`, unless the store has just failed.
        if self.store_failed && self.settings != self.saved {
            Status::StoreFailed
        } else {
            Status::Ok
        }
    }

    /// Does what the user confirmed.
    fn apply<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>, change: Change) -> Status
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let stored = match change {
            Change::ApprovalOn => {
                self.settings = self.settings.with_approval_on();
                self.save_settings(board, screen)
            }
            Change::RangeLockOn => {
                self.settings = self.settings.with_range_lock_on();
                self.save_settings(board, screen)
            }
            Change::SetWifi(wifi) => self.save_wifi(board, Some(&wifi)),
            Change::ClearWifi => self.save_wifi(board, None),
        };
        if stored {
            Status::Ok
        } else {
            Status::StoreFailed
        }
    }

    fn save_wifi<B: Platform>(&mut self, board: &mut B, wifi: Option<&Wifi>) -> bool {
        // The platform's words are left out, whatever they quote.
        let stored = board.store_wifi(wifi).is_ok();
        if !stored {
            error!("could not store the WiFi network");
            self.fail("WIFI NOT SAVED", board.now());
        }
        stored
    }

    /// Forgets the dongle, then restarts.
    fn forget<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        // PIN mode (fido-link-81j.4): drop the cached PIN here, first, so that
        // it goes also when the rest fails.
        //
        // Likewise the sites visited through it.
        self.activity.clear();
        //
        // Restarting an image on trial would roll it back.
        if self.trial.is_pending() {
            screen.set(Line::Detail, "New image on trial: try again shortly");
            self.menu.set_notice("TRY LATER");
            return;
        }
        // At once, before the slow flash writes.
        board.link_pause(true);
        match board.forget_pairing() {
            Ok(()) => {
                info!("pairing forgotten");
                self.recent.note("DONGLE FORGOTTEN", board.now());
                self.paired = Some(false);
                self.menu.close();
                self.reboot = Some("Pairing forgotten: restarting");
            }
            Err(e) => {
                board.link_pause(false);
                error!("could not forget the pairing: {e}");
                screen.set(Line::Detail, &format!("Pairing not forgotten: {e}"));
                self.fail("NOT FORGOTTEN", board.now());
                self.menu.set_notice("NOT FORGOTTEN");
            }
        }
    }

    /// Switches 5V on for a job whose busy screen has been drawn.
    fn start_job<B, I, D, P>(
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
        let Some(run) = self.run.as_mut() else { return };
        match run.phase {
            Phase::Start => run.phase = Phase::Power,
            Phase::Power => {
                screen.clear_device();
                // Left over from the last time 5V was on.
                while board.usb_poll().is_some() {}
                let started = board.now();
                match power_on(pmu, board) {
                    Ok(()) => {
                        let now = board.now();
                        screen.set(Line::Power, "5V on. Waiting for a device");
                        screen.set(Line::Detail, "");
                        run.phase = Phase::Device {
                            deadline: now + KEY_TIMEOUT,
                        };
                        self.powered_on(started, now);
                    }
                    Err(e) => {
                        warn!("5V on for the YubiKey menu: {e:?}");
                        let (failure, what) = match e {
                            PowerOnError::Pmu(sy6970::Error::InputPresent(_)) => {
                                (Failure::Cabled, ERROR_REFUSED)
                            }
                            _ => (Failure::PowerFailed, ERROR_5V_ON),
                        };
                        self.fail(what, board.now());
                        self.finish_job(board, pmu, screen, KeyOutcome::Failed(failure));
                    }
                }
                // The button may have been held all along.
                self.side.consume();
            }
            Phase::Device { .. } | Phase::Working { .. } => {}
        }
    }

    /// Takes what the job has to say, and gives up on one that says nothing.
    fn poll_job<B, I, D, P>(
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
        let Some(run) = self.run.as_ref() else { return };
        let (phase, unknown) = (run.phase, run.unknown());
        let failed = match phase {
            Phase::Start | Phase::Power => return,
            Phase::Device { deadline } => {
                (self.state == State::Off || board.now() >= deadline).then_some(Failure::NoKey)
            }
            Phase::Working { deadline } => {
                while let Some(progress) = board.manage_poll() {
                    match progress {
                        Progress::Touch => self.menu.touch_wanted(),
                        Progress::Done(outcome) => {
                            return self.finish_job(board, pmu, screen, outcome);
                        }
                    }
                }
                if self.state == State::Off {
                    Some(Failure::Removed { unknown })
                } else {
                    (board.now() >= deadline).then_some(Failure::NoAnswer { unknown })
                }
            }
        };
        if let Some(failure) = failed {
            self.finish_job(board, pmu, screen, KeyOutcome::Failed(failure));
        }
    }

    /// Ends a job: 5V off, then the result on the menu.
    fn finish_job<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
        outcome: KeyOutcome,
    ) where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if self.run.take().is_none() {
            return;
        }
        board.manage_stop();
        if self.state != State::Off {
            self.power_off(pmu, screen, KEY_DONE, board.now());
        }
        board.relay_hold(false);
        // Time to read the result.
        self.last_input = board.now();
        self.menu.finish(outcome);
    }

    /// Starts the 5V session; switching on took from `started` to `now`.
    fn powered_on(&mut self, started: Duration, now: Duration) {
        self.state = session::step(self.state, Event::PoweredOn, now).0;
        self.on_since = now;
        self.key_ready = false;
        self.used_at = now;
        self.was_on = true;
        info!("5V on, took {} ms", now.saturating_sub(started).as_millis());
        self.recent.note("5V ON", now);
    }

    /// Keeps the relay told whether the range lock keeps it closed.
    fn follow_range<B: Platform>(
        &mut self,
        board: &mut B,
        link_drops: u32,
        link: Link,
        now: Duration,
    ) {
        let lock = self.settings.range_lock();
        // A loss that came and went between two passes is one all the same.
        if self.range.lost(link_drops) && lock {
            self.note_range(true, false, now);
        }
        let near = self.range.update(link, now);
        self.note_range(lock && !near, near, now);
        let told = (lock, near.then_some(link_drops));
        if told != self.range_told {
            self.range_told = told;
            board.relay_range(told.0, told.1);
        }
    }

    fn note_range(&mut self, away: bool, near: bool, now: Duration) {
        if away == self.out_of_range {
            return;
        }
        self.out_of_range = away;
        if away {
            // PIN mode (fido-link-81j.4): drop the cached PIN here.
            self.recent.note("OUT OF RANGE", now);
        } else if near {
            self.recent.note("IN RANGE", now);
        }
    }

    fn since_on(&self, now: Duration) -> u128 {
        now.saturating_sub(self.on_since).as_millis()
    }

    fn note_link(&mut self, link: Link, now: Duration) {
        match (self.link, link) {
            (Link::Down { .. }, Link::Up { .. }) => self.recent.note("LINK UP", now),
            (Link::Up { .. }, Link::Down { fault }) => {
                self.recent.note("LINK DOWN", now);
                if let Some(fault) = fault {
                    self.recent.fail(fault, now);
                }
            }
            (Link::Down { fault: old }, Link::Down { fault: Some(new) }) if old != Some(new) => {
                self.recent.fail(new, now);
            }
            _ => {}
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
        let stays = self.asleep && self.last_input == self.dark_input;
        let timed_out = now.saturating_sub(self.last_input) >= self.settings.screen_off();
        if timed_out && !stays {
            self.dark_input = self.last_input;
            self.dark_since = self.last_input + self.settings.screen_off();
        }
        self.asleep = stays || timed_out;
        // Also while dark, so that waking shows the level for the light now.
        let auto = self.auto.percent(now);
        let mut percent = auto
            .filter(|_| self.settings.auto_brightness())
            .unwrap_or(self.settings.brightness());
        // A question of the computer's shows also on a dark screen, without
        // counting as input: the screen is dark again once it has gone.
        let question = self.companion.question.is_some();
        if self.prompt.is_some() || question {
            percent = percent.max(PROMPT_MIN_PERCENT);
        }
        if self.asleep && !question {
            percent = 0;
        }
        if self.backlight != Some(percent) {
            self.backlight = Some(percent);
            info!("backlight {percent} %, light {:?}", self.auto.counts());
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
                self.fail("DEV MODE NOT SAVED", board.now());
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
            self.flush_settings(board, screen, true);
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
                    info!("device after {} ms", self.since_on(board.now()));
                    self.recent.note("DEVICE FOUND", board.now());
                    screen.set_device(&lines);
                    screen.set(Line::Power, "5V on. Device enumerated");
                    Event::DeviceAttached
                }
                UsbEvent::FidoReady => {
                    if self.state != State::Off {
                        let report = self.init.start(board.nonce(), board.now());
                        screen.set(Line::Fido, "INIT sent");
                        self.send(board, screen, &report);
                    }
                    continue;
                }
                UsbEvent::DongleReady => {
                    if self.state != State::Off {
                        // A job that was waiting for a YubiKey has none.
                        if self.run.is_some() {
                            let outcome = KeyOutcome::Failed(Failure::NoKey);
                            self.finish_job(board, pmu, screen, outcome);
                            continue;
                        }
                        board.link_pause(true);
                        self.recent.note("DONGLE IN PORT", board.now());
                        self.pairing = Some(pairing::Flow::new(board.now()));
                        screen.set(Line::Fido, "Dongle: side button pairs");
                    }
                    continue;
                }
                UsbEvent::Report(report) => {
                    if let Some(flow) = self.pairing.as_mut() {
                        let next = flow.on_report(&report, board.now());
                        self.pairing_do(board, screen, next);
                    } else if let Some(outcome) = self.init.on_report(&report) {
                        let ms = self.since_on(board.now());
                        info!("CTAPHID_INIT finished {ms} ms after 5V on");
                        match outcome {
                            Outcome::Reply(_) => {
                                self.key_ready = true;
                                self.recent.note("YUBIKEY ANSWERED", board.now());
                            }
                            _ => self.fail("YUBIKEY BAD REPLY", board.now()),
                        }
                        screen.set(Line::Fido, &outcome.line());
                        self.hand_over(board, pmu, screen, outcome);
                    } else if self
                        .run
                        .as_ref()
                        .is_some_and(|run| matches!(run.phase, Phase::Working { .. }))
                    {
                        board.manage_report(&report);
                    }
                    continue;
                }
                UsbEvent::Gone => {
                    info!("device removed");
                    self.key_ready = false;
                    self.recent.note("DEVICE REMOVED", board.now());
                    if let Some(flow) = self.pairing.as_mut() {
                        if flow.unplugged() {
                            self.cut_off = Some(board.now() + FAILED_NOTICE);
                        }
                    }
                    Event::DeviceGone
                }
                UsbEvent::Failed(e) => {
                    error!("USB: {e:?}");
                    screen.set(Line::Detail, &format!("USB: {e:?}"));
                    self.fail("USB ERROR", board.now());
                    if let Some(run) = self.run.as_ref() {
                        let unknown = run.unknown();
                        let failure = Failure::NoAnswer { unknown };
                        self.finish_job(board, pmu, screen, KeyOutcome::Failed(failure));
                    }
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

    /// What the side button means with a dongle in the port: it goes on where
    /// there is something to go on with, and otherwise switches 5V off. Where it
    /// goes on, unplugging and the time limit still end the pairing.
    fn pairing_buttons<B, P>(
        &mut self,
        board: &mut B,
        screen: &mut Screen<P>,
        clicked: bool,
        now: Duration,
    ) -> Option<Action>
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if !clicked {
            return None;
        }
        let flow = self.pairing.as_mut()?;
        match flow.confirm(&mut Keys(board), now) {
            Some(next) => {
                self.pairing_do(board, screen, next);
                None
            }
            None => Some(Action::PowerOff),
        }
    }

    fn pairing_do<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>, next: pairing::Do)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        match next {
            pairing::Do::Nothing => {}
            pairing::Do::Send(reports) => {
                for report in reports.iter().flatten() {
                    self.send(board, screen, report);
                }
            }
            pairing::Do::Store(record) => {
                let stored = board.pair_save(&record);
                match &stored {
                    Ok(()) => {
                        info!("paired with the dongle");
                        self.recent.note("PAIRED", board.now());
                    }
                    Err(e) => {
                        error!("pairing not stored: {e}");
                        screen.set(Line::Detail, &format!("Pairing not saved: {e}"));
                        self.fail("PAIRING NOT SAVED", board.now());
                    }
                }
                self.paired = None;
                if let Some(flow) = self.pairing.as_mut() {
                    flow.stored(stored.is_ok());
                }
            }
        }
    }

    /// Gives a waiting job the channel that `INIT` got.
    fn hand_over<B, I, D, P>(
        &mut self,
        board: &mut B,
        pmu: &mut Sy6970<I, D>,
        screen: &mut Screen<P>,
        init: Outcome,
    ) where
        B: Platform,
        I: I2c,
        D: DelayNs,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        let Some(run) = self.run.as_mut() else { return };
        if !matches!(run.phase, Phase::Device { .. }) {
            return;
        }
        let failure = match (init, run.job.take()) {
            (Outcome::Reply(reply), Some(job)) => match board.manage_start(reply.channel, job) {
                Ok(()) => {
                    run.phase = Phase::Working {
                        deadline: board.now() + JOB_TIMEOUT,
                    };
                    return;
                }
                Err(e) => {
                    error!("YubiKey job not started: {e}");
                    self.fail("YUBIKEY JOB FAILED", board.now());
                    Failure::Internal
                }
            },
            _ => Failure::NoAnswer { unknown: false },
        };
        self.finish_job(board, pmu, screen, KeyOutcome::Failed(failure));
    }

    /// A report that cannot be queued is left to the timeout.
    fn send<B, P>(&mut self, board: &mut B, screen: &mut Screen<P>, report: &Report)
    where
        B: Platform,
        P: DrawTarget<Color = Rgb565>,
        P::Error: Debug,
    {
        if let Err(e) = board.fido_send(report) {
            error!("USB send: {e:?}");
            screen.set(Line::Detail, &format!("USB send: {e:?}"));
            self.fail("USB SEND FAILED", board.now());
        }
    }

    /// Repeats an unanswered `INIT`, and drops it with the 5V session.
    fn poll_init<B, I, D, P>(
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
        if self.state == State::Off {
            self.init.cancel();
            return;
        }
        match self.init.poll(board.now()) {
            Some(Expired::Retry(report)) => self.send(board, screen, &report),
            Some(Expired::GiveUp) => {
                let ms = self.since_on(board.now());
                warn!("CTAPHID_INIT: no reply {ms} ms after 5V on");
                self.fail("YUBIKEY NO REPLY", board.now());
                screen.set(Line::Fido, &Outcome::NoReply.line());
                self.hand_over(board, pmu, screen, Outcome::NoReply);
            }
            None => {}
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
        OffReason::NoDevice => NO_DEVICE,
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
        // Off all the same: only the watchdog was not stopped, and `init`
        // will.
        Err(e) if !pmu.maybe_on() => {
            warn!("5V off, watchdog not stopped: {e:?}");
            screen.set(Line::Power, message);
        }
        Err(e) => {
            error!("could not switch 5V off: {e:?}");
            screen.set(Line::Power, MAY_BE_ON);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::Status;

    /// The power line has two rows: nothing on it may be cut off.
    #[test]
    fn every_power_message_fits_its_rows() {
        for message in [
            NO_DEVICE,
            OFF_PROMPT,
            REFUSED,
            FAILED,
            FAULT,
            IDLE_OFF,
            KEY_DONE,
            PAIRING_OVER,
        ] {
            let status = Status {
                power: message.into(),
                ..Status::default()
            };
            let shown = status.rows().join(" ");
            let words: Vec<&str> = shown.split_whitespace().collect();
            assert_eq!(words.join(" "), message);
        }
    }
}
