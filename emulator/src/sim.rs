//! The faked key unit hardware around the firmware's own control loop.
//!
//! The PMU driver, control loop, screens and drawing are `key-unit-logic`,
//! unchanged. Only the PMU's registers, the USB host, the buttons, the panel
//! WiFi, the stored setting and the OTA
//! state are made up here.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bridge_core::approval::Class;
use bridge_core::companion::{
    decode_answer, Answer, DongleCompanion, FromPage, Inbox, Reports as CompanionReports,
    Wifi as Network,
};
use bridge_core::ctap2::Status;
use bridge_core::ctap2::{Client, HidTransport};
use bridge_core::ctaphid::{
    error_packet, keepalive_packet, Capabilities, Command, ErrorCode, Fragmenter, InitResponse,
    KeepaliveStatus, Packet, Reassembler, Report, BROADCAST_CID,
};
use bridge_core::link::{
    Entropy, EntropyUnavailable, Identity, PairingRecord, PairingStore, KEY_LEN,
};
use bridge_core::pairing::{PairingDevice, Reports, SlotStore, Slots, IMAGE_LEN, SLOTS};
use bridge_core::relay::refusal;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation};
use fake_yubikey::oath::{Card, Credential};
use fake_yubikey::{cred, Fake, Pipe};
use key_unit_logic::activity::Event;
use key_unit_logic::app::{self, App, Net, Platform, UsbEvent};
use key_unit_logic::approval::{Ask, KEEPALIVE_PERIOD};
use key_unit_logic::ccid::{BulkPipe, Ccid};
use key_unit_logic::companion::Change;
use key_unit_logic::diagnostics::{self, Link};
use key_unit_logic::health::{Radio, Turn};
use key_unit_logic::input::{Button, Touch};
use key_unit_logic::ltr553::{self, Ltr553};
#[cfg(test)]
use key_unit_logic::menu::Info;
use key_unit_logic::oath::{self, WallClock};
use key_unit_logic::relay::{KeyRelay, Usage};
use key_unit_logic::scene::Scene;
use key_unit_logic::screen::{Line, Screen, PANEL_HEIGHT, PANEL_WIDTH};
use key_unit_logic::session::State;
use key_unit_logic::settings::Settings;
use key_unit_logic::sy6970::{Sy6970, ADDRESS};
use key_unit_logic::usb_desc;
use key_unit_logic::yubikey::{self, Failure, Job, Outcome, Progress};

pub const WIDTH: usize = PANEL_WIDTH as usize;
pub const HEIGHT: usize = PANEL_HEIGHT as usize;

// SY6970 registers and bits, as the datasheet numbers them.
const REG_ADC: u8 = 0x02;
const REG_POWER: u8 = 0x03;
const REG_CHARGE_CURRENT: u8 = 0x04;
const REG_TIMERS: u8 = 0x07;
const REG_STATUS: u8 = 0x0B;
const REG_FAULT: u8 = 0x0C;
const REG_VBAT: u8 = 0x0E;
const REG_VBUS: u8 = 0x11;
const REGISTERS: usize = 0x15;
const OTG: u8 = 1 << 5;
const CHARGE: u8 = 1 << 4;
const WATCHDOG_RESET: u8 = 1 << 6;
const WATCHDOG: u8 = 0b0011_0000;
/// How long the link takes to shut down before sleep.
const PARK_TIME: Duration = Duration::from_millis(300);

/// The PIN of the fake YubiKey at start.
pub const PIN: &str = "1234";
/// How long a job takes, so that its busy screen can be seen.
const JOB_TIME: Duration = Duration::from_millis(500);
/// How long a silent YubiKey takes to be given up on.
const SILENCE: Duration = Duration::from_secs(3);
/// How long it waits to be touched.
const TOUCH_TIME: Duration = Duration::from_secs(30);

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Real time for the window, or time that only passes when something sleeps,
/// so that scripts run fast and always produce the same pictures.
#[derive(Clone)]
pub enum Clock {
    Real(Instant),
    Virtual(Arc<Mutex<Duration>>),
}

impl Clock {
    pub fn real() -> Self {
        Clock::Real(Instant::now())
    }

    pub fn simulated() -> Self {
        Clock::Virtual(Arc::default())
    }

    pub fn now(&self) -> Duration {
        match self {
            Clock::Real(start) => start.elapsed(),
            Clock::Virtual(now) => *lock(now),
        }
    }

    pub fn sleep(&self, duration: Duration) {
        match self {
            Clock::Real(_) => thread::sleep(duration),
            Clock::Virtual(now) => *lock(now) += duration,
        }
    }
}

impl DelayNs for Clock {
    fn delay_ns(&mut self, ns: u32) {
        self.sleep(Duration::from_nanos(ns.into()));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wifi {
    /// Built without credentials: developer mode cannot start.
    Off,
    Down,
    Up,
}

/// Which image the next or current boot runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Image {
    Confirmed,
    /// Installed over WiFi, not booted yet.
    Installed,
    /// Running on trial: a reboot now brings the previous one back.
    Trial,
}

/// Everything outside the firmware, set by the window or the script.
pub struct World {
    registers: [u8; REGISTERS],
    /// Something else is powering the USB-C port.
    pub cable: bool,
    /// A YubiKey is in the port.
    pub yubikey: bool,
    /// The dongle is in the port; the YubiKey then is not.
    pub dongle: bool,
    /// The dongle's BOOT button is held down.
    pub dongle_button: bool,
    /// The touch controller is out of reset, and so on the PMU's bus.
    pub touch_live: bool,
    /// Times 5V was switched off with it there.
    pub off_with_touch_live: usize,
    /// The pairing each board has stored.
    pub key_pairing: MemorySlots,
    pub dongle_pairing: MemorySlots,
    /// The key unit keeps the link to the dongle down.
    pub link_paused: bool,
    /// The pairing was forgotten and none made since: there is no link.
    pub forgotten: bool,
    /// The YubiKey does not answer.
    pub mute: bool,
    /// What is on the YubiKey.
    pub key: Fake,
    /// The YubiKey's smart card side, with the OATH accounts.
    pub card: Card,
    /// Unix time when the emulator started; `None`: the key unit has none.
    pub unix_start: Option<u64>,
    /// It takes `INIT` but no CTAP2 request.
    pub cbor_mute: bool,
    /// The YubiKey waits for a touch before it answers a relayed registration,
    /// sign-in or reset.
    pub key_waits: bool,
    /// The YubiKey has been touched; used up by the next request that waits.
    pub key_touched: bool,
    /// The touch came just before a `CANCEL`: the fake YubiKey signs all the
    /// same.
    pub signs_first: bool,
    /// The 5V boost does not come up.
    pub boost_fault: bool,
    /// The PMU does not answer.
    pub i2c_dead: bool,
    /// The battery reading fails.
    pub adc_fault: bool,
    /// Writes cannot clear the 5V enable bit.
    pub stuck_on: bool,
    /// The PMU's watchdog expires without clearing anything: what the
    /// hardware is yet to disprove.
    pub watchdog_dead: bool,
    /// When the watchdog was last restarted.
    fed: Duration,
    pub battery_mv: u16,
    /// The link's signal in dBm; `None` for no link.
    pub signal: Option<i8>,
    /// Why the link is down, if it went badly.
    pub link_fault: bool,
    pub wifi: Wifi,
    /// The stored developer mode setting.
    pub dev_mode: bool,
    /// The stored menu settings: brightness, seconds until the screen is dark
    /// and whether requests need approval.
    pub settings: (Option<u8>, Option<u16>, Option<u8>),
    /// The stored automatic brightness setting.
    pub auto_brightness: Option<u8>,
    /// The stored range lock setting.
    pub range_lock: Option<u8>,
    /// The settings cannot be stored.
    pub store_fault: bool,
    /// What the backlight is set to, in percent.
    pub backlight: u8,
    /// What it was when 5V was last enabled.
    pub backlight_at_5v: Option<u8>,
    /// What the light sensor measures, in counts.
    pub light: u16,
    /// The light sensor does not answer.
    pub light_dead: bool,
    /// Transfers to the light sensor while 5V was enabled.
    pub light_with_5v: usize,
    pub image: Image,
    /// The network task stops making progress.
    pub net_stuck: bool,
    /// The USB host's tasks hang: no news, and nothing from the port.
    pub usb_stuck: bool,
    /// Shutting the Bluetooth stack down fails.
    pub deinit_fault: bool,
    /// Times the firmware has started.
    pub boots: u32,
    /// Buttons held down, indexed by `Button`.
    pub buttons: [bool; 3],
    pub touches: VecDeque<Touch>,
    /// Reports the computer has sent through the dongle, not yet relayed.
    pub from_computer: VecDeque<Report>,
    /// The link is lost and made again before the next pass.
    pub drop_link: bool,
    /// What the relay has sent back to it, but for keepalives.
    pub to_computer: VecDeque<Report>,
    /// `CTAPHID_KEEPALIVE`s it got.
    pub keepalives: usize,
    /// Relayed reports that reached the YubiKey.
    pub relayed: usize,
    /// Requests the page has made of the dongle's vendor interface, not yet
    /// taken by the dongle.
    pub from_page: VecDeque<Report>,
    /// Requests that reach the key unit past the dongle's one-at-a-time rule,
    /// and everything the key unit has answered.
    pub past_dongle: VecDeque<Report>,
    pub key_unit_sent: VecDeque<Answer>,
    /// The link takes its time to go down when the key unit pauses it.
    pub link_lags: bool,
    /// The touch controller lost the finger.
    pub touch_lost: bool,
    /// What the dongle has answered the page.
    pub to_page: VecDeque<Answer>,
    /// The `WiFi` network the key unit has stored.
    pub network: Option<Network>,
    /// Times the menu settings have been written.
    pub settings_stored: usize,
    /// Restart the firmware, as the RESET button does.
    pub reset: bool,
    /// In deep sleep: only the side button and RESET do anything.
    pub asleep: bool,
    /// The link is shutting down, or has.
    pub parking: bool,
    /// The link never finishes shutting down.
    pub park_hang: bool,
    /// The light sensor is measuring.
    pub light_active: bool,
}

impl Default for World {
    fn default() -> Self {
        let mut registers = [0; REGISTERS];
        // Power-on values: watchdog running, high charge current.
        registers[usize::from(REG_TIMERS)] = 0b1001_1101;
        registers[usize::from(REG_CHARGE_CURRENT)] = 0b0010_0000;
        Self {
            registers,
            cable: false,
            yubikey: true,
            dongle: false,
            dongle_button: false,
            touch_live: false,
            off_with_touch_live: 0,
            key_pairing: MemorySlots::default(),
            dongle_pairing: MemorySlots::default(),
            link_paused: false,
            forgotten: false,
            mute: false,
            key: fake_key(),
            card: fake_card(),
            unix_start: Some(UNIX_START),
            cbor_mute: false,
            key_waits: true,
            key_touched: false,
            signs_first: false,
            boost_fault: false,
            i2c_dead: false,
            adc_fault: false,
            stuck_on: false,
            watchdog_dead: false,
            fed: Duration::ZERO,
            battery_mv: 3900,
            signal: Some(-55),
            link_fault: false,
            wifi: Wifi::Up,
            dev_mode: false,
            settings: (None, None, None),
            auto_brightness: None,
            range_lock: None,
            store_fault: false,
            backlight: 100,
            backlight_at_5v: None,
            // A room, where automatic brightness gives 70 %.
            light: 4000,
            light_dead: false,
            light_with_5v: 0,
            image: Image::Confirmed,
            net_stuck: false,
            usb_stuck: false,
            deinit_fault: false,
            boots: 0,
            buttons: [false; 3],
            touches: VecDeque::new(),
            from_computer: VecDeque::new(),
            drop_link: false,
            from_page: VecDeque::new(),
            to_page: VecDeque::new(),
            past_dongle: VecDeque::new(),
            key_unit_sent: VecDeque::new(),
            link_lags: false,
            touch_lost: false,
            network: None,
            settings_stored: 0,
            to_computer: VecDeque::new(),
            keepalives: 0,
            relayed: 0,
            reset: false,
            asleep: false,
            parking: false,
            park_hang: false,
            light_active: false,
        }
    }
}

/// The default time: a multiple of 30 and 60 s, in 2027.
pub const UNIX_START: u64 = 1_800_000_000;

/// Accounts of every kind, with the seed of RFC 6238.
fn fake_card() -> Card {
    const SEED: &[u8] = b"12345678901234567890";
    let mut held = Credential::totp("AWS:ops", SEED, 6);
    held.touch = true;
    Card::new(vec![
        Credential::totp("GitHub:octocat", SEED, 6),
        Credential::totp("60/Example:alice@example.com", SEED, 8),
        held,
        Credential::hotp("bank", SEED, 6),
    ])
}

/// The fake card's bulk endpoints.
struct CardPipe<'a>(&'a mut Card);

impl BulkPipe for CardPipe<'_> {
    type Error = ();

    fn write(&mut self, message: &[u8]) -> Result<(), ()> {
        self.0.bulk_out(message);
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
        self.0.bulk_in(buf).ok_or(())
    }
}

/// The time of day, as [`World::unix_start`] says.
struct Wall(Option<u64>);

impl WallClock for Wall {
    fn unix_time(&mut self) -> Option<u64> {
        self.0
    }
}

impl World {
    pub fn adc_on(&self) -> bool {
        self.registers[usize::from(REG_ADC)] & 0xC0 != 0
    }

    /// Whether the PMU's 5V output is enabled.
    pub fn five_volts(&self) -> bool {
        self.registers[usize::from(REG_POWER)] & OTG != 0
    }

    /// The PMU's watchdog, on its own clock: it runs whatever the bus and the
    /// ESP32 do. Expiry returns the registers to their power-on values.
    fn watchdog(&mut self, now: Duration) {
        let limit = match self.registers[usize::from(REG_TIMERS)] & WATCHDOG {
            0b0001_0000 => 40,
            0b0010_0000 => 80,
            0b0011_0000 => 160,
            _ => return,
        };
        if now.saturating_sub(self.fed) < Duration::from_secs(limit) {
            return;
        }
        self.fed = now;
        if !self.watchdog_dead {
            let defaults = World::default().registers;
            self.registers = defaults;
            self.registers[usize::from(REG_POWER)] = CHARGE;
        }
    }

    fn computer_gets(&mut self, report: Report) {
        match Packet::parse(&report) {
            Packet::Init {
                command: Command::KEEPALIVE,
                ..
            } => self.keepalives += 1,
            _ => self.to_computer.push_back(report),
        }
    }

    fn boosting(&self) -> bool {
        self.five_volts() && !self.boost_fault
    }

    fn read(&self, register: u8) -> u8 {
        match register {
            // VBUS_STAT 7 is OTG, 1 a computer; bit 2 is power good.
            REG_STATUS if self.boosting() => 7 << 5,
            REG_STATUS if self.cable => {
                // Fast charge, or done with a full cell.
                let charge = if self.battery_mv < 4200 { 2 } else { 3 };
                (1 << 5) | (charge << 3) | (1 << 2)
            }
            REG_STATUS => 0,
            REG_FAULT if self.five_volts() && self.boost_fault => 1 << 6,
            REG_FAULT => 0,
            // 2600 mV and 100 mV a step; bit 7 is VBUS good.
            REG_VBUS if self.cable => (1 << 7) | 24,
            REG_VBUS if self.boosting() => 24,
            REG_VBUS => 0,
            // 2304 mV and 20 mV a step.
            REG_VBAT => (self.battery_mv.saturating_sub(2304) / 20).min(0x7F) as u8,
            _ => self
                .registers
                .get(usize::from(register))
                .map_or(0, |&value| value),
        }
    }

    fn write(&mut self, register: u8, mut value: u8, now: Duration) {
        if register == REG_POWER && value & WATCHDOG_RESET != 0 {
            self.fed = now;
            value &= !WATCHDOG_RESET;
        }
        // Armed from stopped: the time starts here.
        if register == REG_TIMERS && self.registers[usize::from(REG_TIMERS)] & WATCHDOG == 0 {
            self.fed = now;
        }
        if register == REG_POWER && self.stuck_on && self.five_volts() {
            value |= OTG;
        }
        if register == REG_POWER && value & OTG == 0 && self.five_volts() && self.touch_live {
            self.off_with_touch_live += 1;
        }
        if register == REG_POWER && value & OTG != 0 && self.cable {
            log::error!("HAZARD: 5V enabled while the port is powered");
        }
        if register == REG_POWER && value & OTG != 0 && !self.five_volts() {
            self.backlight_at_5v = Some(self.backlight);
        }
        if let Some(slot) = self.registers.get_mut(usize::from(register)) {
            *slot = value;
        }
    }
}

fn fake_key() -> Fake {
    let mut key = Fake::with_pin(PIN);
    key.credentials = vec![
        cred("webauthn.io", "testuser", 64),
        cred("github.com", "example", 64),
    ];
    key
}

/// A board's two slots for its pairing record.
#[derive(Clone)]
pub struct MemorySlots([[u8; IMAGE_LEN]; SLOTS]);

impl Default for MemorySlots {
    fn default() -> Self {
        Self([[0; IMAGE_LEN]; SLOTS])
    }
}

impl Slots for MemorySlots {
    type Error = Infallible;

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), Infallible> {
        *out = self.0[slot];
        Ok(())
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), Infallible> {
        self.0[slot] = *image;
        Ok(())
    }
}

impl MemorySlots {
    pub fn paired(&mut self) -> bool {
        SlotStore::new(self).load().is_ok()
    }

    /// A made-up record, as if paired before.
    pub fn pair(&mut self) {
        // Nothing checks the keys here; memory cannot fail.
        if let Ok(identity) = Identity::generate(&mut Counter(0)) {
            let record = PairingRecord::new(&identity, [2; KEY_LEN], [3; KEY_LEN]);
            let _ = SlotStore::new(self).save(&record);
        }
    }
}

/// The emulator's keys protect nothing.
struct Counter(u8);

impl Entropy for Counter {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        self.0 = self.0.wrapping_add(1);
        out.fill(self.0);
        Ok(())
    }
}

/// A menu job waiting for its time.
struct Running {
    job: Job,
    channel: u32,
    since: Duration,
    asked_for_touch: bool,
}

pub struct FakePmu(Arc<Mutex<World>>, Clock);

impl ErrorType for FakePmu {
    type Error = ErrorKind;
}

impl I2c for FakePmu {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let now = self.1.now();
        let mut world = lock(&self.0);
        world.watchdog(now);
        if world.i2c_dead || address != ADDRESS {
            return Err(ErrorKind::Other);
        }
        match operations {
            [Operation::Write([REG_VBAT]), Operation::Read(_)] if world.adc_fault => {
                return Err(ErrorKind::Other)
            }
            [Operation::Write([register]), Operation::Read([out])] => *out = world.read(*register),
            [Operation::Write([register, value])] => world.write(*register, *value, now),
            _ => return Err(ErrorKind::Other),
        }
        Ok(())
    }
}

/// The LTR-553 as far as the driver uses it.
pub struct FakeLight(Arc<Mutex<World>>);

impl ErrorType for FakeLight {
    type Error = ErrorKind;
}

impl I2c for FakeLight {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let mut world = lock(&self.0);
        if world.five_volts() {
            world.light_with_5v += 1;
        }
        if world.light_dead || address != ltr553::ADDRESS {
            return Err(ErrorKind::Other);
        }
        match operations {
            [Operation::Write([register]), Operation::Read(out)] => {
                let [low, high] = world.light.to_le_bytes();
                // From 0x86: part, manufacturer, channel 1, channel 0, status.
                let registers = [0x92, 0x05, 0, 0, low, high, 0];
                let from = usize::from(register.wrapping_sub(0x86));
                let values = registers
                    .get(from..from + out.len())
                    .ok_or(ErrorKind::Other)?;
                out.copy_from_slice(values);
            }
            [Operation::Write([register, value])] => {
                // `ALS_CONTR`, its active bit.
                if *register == 0x80 {
                    world.light_active = *value & 1 != 0;
                }
            }
            _ => return Err(ErrorKind::Other),
        }
        Ok(())
    }
}

/// A panel pixel as seen with the backlight at `percent`.
pub fn lit(color: u32, percent: u8) -> u32 {
    let percent = u32::from(percent.min(100));
    [16, 8, 0]
        .map(|shift| (((color >> shift) & 0xFF) * percent / 100) << shift)
        .into_iter()
        .sum()
}

/// The panel's pixels as `0x00RRGGBB`, row by row.
pub type Pixels = Arc<Mutex<Vec<u32>>>;

pub fn blank_pixels() -> Pixels {
    Arc::new(Mutex::new(vec![0; WIDTH * HEIGHT]))
}

pub struct Panel(Pixels);

impl OriginDimensions for Panel {
    fn size(&self) -> Size {
        Size::new(PANEL_WIDTH, PANEL_HEIGHT)
    }
}

impl DrawTarget for Panel {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, drawn: I) -> Result<(), Infallible>
    where
        I: IntoIterator<Item = Pixel<Rgb565>>,
    {
        let mut pixels = lock(&self.0);
        for Pixel(at, color) in drawn {
            let (Ok(x), Ok(y)) = (usize::try_from(at.x), usize::try_from(at.y)) else {
                continue;
            };
            if x < WIDTH && y < HEIGHT {
                // To 8 bits a channel, the top bits repeated in the bottom.
                let (r, g, b) = (
                    u32::from(color.r()),
                    u32::from(color.g()),
                    u32::from(color.b()),
                );
                let (r, g, b) = (
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                );
                pixels[y * WIDTH + x] = (r << 16) | (g << 8) | b;
            }
        }
        Ok(())
    }
}

/// The fake USB host, buttons and developer mode.
struct Board {
    world: Arc<Mutex<World>>,
    clock: Clock,
    started: bool,
    attached: bool,
    /// What is attached is the dongle.
    dongle_attached: bool,
    /// The dongle's pairing firmware.
    dongle: PairingDevice,
    random: Counter,
    /// USB events not yet polled.
    events: VecDeque<UsbEvent<Infallible>>,
    /// The dongle's companion channel: its rule, and what the key unit has not
    /// taken yet.
    companion: DongleCompanion,
    to_key: VecDeque<Report>,
    page: Inbox,
    key_unit: Inbox,
    /// The relay the firmware runs next to the control loop, as in a build with
    /// the BLE link.
    relay: KeyRelay,
    /// Channels the fake YubiKey has handed out.
    channels: u32,
    /// The channel of the relayed request that waits for a touch, and when the
    /// next keepalive for it is due.
    awaiting_touch: Option<(u32, Duration)>,
    /// What the fake YubiKey is receiving.
    requests: Reassembler<1024>,
    /// Clock time of this boot.
    light: Ltr553<FakeLight>,
    booted: Duration,
    /// The network task runs.
    net: bool,
    job: Option<Running>,
    last_beat: Duration,
    /// Since when the link has been asked to shut down.
    parked_since: Option<Duration>,
    /// When the USB host's tasks last ran.
    usb_beat: Duration,
    radio: Radio,
    /// [`Platform::link_stuck`].
    link_stuck: bool,
}

impl Platform for Board {
    type UsbError = Infallible;

    fn now(&self) -> Duration {
        self.clock.now().saturating_sub(self.booted)
    }

    fn buttons(&mut self) -> [bool; 3] {
        lock(&self.world).buttons
    }

    fn usb_started(&self) -> bool {
        self.started
    }

    fn usb_start(&mut self) -> Result<(), Infallible> {
        self.started = true;
        self.usb_beat = self.now();
        Ok(())
    }

    fn usb_beat(&self) -> Option<Duration> {
        self.started.then_some(self.usb_beat)
    }

    /// What is in the port enumerates while it is powered.
    fn usb_poll(&mut self) -> Option<UsbEvent<Infallible>> {
        if lock(&self.world).usb_stuck {
            return None;
        }
        let (present, dongle) = {
            let world = lock(&self.world);
            let powered = self.started && world.boosting();
            (powered && (world.yubikey || world.dongle), world.dongle)
        };
        // Also swapped without being seen empty.
        if present != self.attached || (present && dongle != self.dongle_attached) {
            if self.attached {
                if self.dongle_attached {
                    self.dongle = PairingDevice::new();
                } else {
                    lock(&self.world).key.power_cycle();
                    let errors = self.relay.close();
                    self.computer_gets(errors);
                }
                self.events.clear();
                self.events.push_back(UsbEvent::Gone);
                self.attached = false;
            } else {
                self.attached = true;
                self.dongle_attached = dongle;
                if dongle {
                    self.events.push_back(UsbEvent::Attached(dongle_lines()));
                    self.events.push_back(UsbEvent::DongleReady);
                } else {
                    self.relay.open();
                    self.events.push_back(UsbEvent::Attached(yubikey_lines()));
                    self.events.push_back(UsbEvent::FidoReady);
                }
            }
        }
        self.events.pop_front()
    }

    fn fido_send(&mut self, report: &Report) -> Result<(), Infallible> {
        if self.attached && self.dongle_attached {
            let now = millis(self.now());
            let mut slots = lock(&self.world).dongle_pairing.clone();
            let reply = self
                .dongle
                .on_report(report, now, &mut SlotStore::new(&mut slots));
            lock(&self.world).dongle_pairing = slots;
            if let Some(reply) = reply {
                self.dongle_sends(reply.reports);
            }
        } else if self.attached && !lock(&self.world).mute {
            if let Some(reply) = self.answer(report) {
                // The relay sees every IN report, the key unit's own too.
                if self.relay.from_usb(&reply, self.now()) && !self.link_down() {
                    lock(&self.world).computer_gets(reply);
                }
                self.events.push_back(UsbEvent::Report(reply));
            }
        }
        Ok(())
    }

    fn companion_poll(&mut self) -> Option<Report> {
        let past = lock(&self.world).past_dongle.pop_front();
        past.or_else(|| self.to_key.pop_front())
    }

    fn companion_send(&mut self, reports: CompanionReports) {
        let now = millis(self.now());
        for report in reports.iter().flatten() {
            let sent = self.key_unit.push(report);
            if let Some(answer) = sent.and_then(|m| decode_answer(m.as_bytes())) {
                lock(&self.world).key_unit_sent.push_back(answer);
            }
            if let Some(answer) = self.companion.from_key(report, now) {
                self.page_gets(answer);
            }
        }
    }

    fn wifi_set(&mut self) -> bool {
        lock(&self.world).network.is_some()
    }

    fn store_wifi(&mut self, wifi: Option<&Network>) -> Result<(), String> {
        let mut world = lock(&self.world);
        if world.store_fault {
            return Err("fake storage fault".into());
        }
        world.network = wifi.copied();
        Ok(())
    }

    fn has_codes(&self) -> bool {
        true
    }

    fn manage_start(&mut self, channel: u32, job: Job) -> Result<(), String> {
        self.job = Some(Running {
            job,
            channel,
            since: self.now(),
            asked_for_touch: false,
        });
        Ok(())
    }

    /// The job talks to the fake YubiKey directly.
    fn manage_report(&mut self, _report: &Report) {}

    fn manage_poll(&mut self) -> Option<Progress> {
        let now = self.now();
        let running = self.job.as_mut()?;
        let elapsed = now.saturating_sub(running.since);
        let mut world = lock(&self.world);
        if elapsed < JOB_TIME || (world.cbor_mute && elapsed < SILENCE) {
            return None;
        }
        let needs_touch = match &running.job {
            Job::Reset => !world.cbor_mute && !world.key_touched,
            Job::Code { account, .. } => {
                world.card.requires_touch(account.id()) && !world.key_touched
            }
            _ => false,
        };
        if needs_touch {
            if !running.asked_for_touch {
                running.asked_for_touch = true;
                return Some(Progress::Touch);
            }
            if elapsed < TOUCH_TIME {
                return None;
            }
            self.job = None;
            return Some(Progress::Done(Outcome::Failed(Failure::NotTouched)));
        }
        let touched = std::mem::take(&mut world.key_touched);
        let now = self.clock.now();
        let Running { job, channel, .. } = self.job.take()?;
        // Over the smart card interface, not CTAPHID.
        if matches!(job, Job::Codes { .. } | Job::Code { .. }) {
            world.card.touched = touched;
            let mut wall = Wall(world.unix_start.map(|at| at + now.as_secs()));
            let mut card = Ccid::new(CardPipe(&mut world.card));
            let outcome = oath::run(job, &mut card, &mut wall, &mut self.random, &mut || {});
            return Some(Progress::Done(outcome));
        }
        let mut pipe = Pipe::new(std::mem::replace(&mut world.key, Fake::new()));
        pipe.cid = channel;
        pipe.silent = world.cbor_mute;
        let transport = HidTransport::<Pipe, 2048>::new(pipe, channel);
        let mut client = Client::new(transport, Counter(0));
        let outcome = yubikey::run(job, &mut client);
        world.key = std::mem::replace(&mut client.transport().pipe().fake, Fake::new());
        Some(Progress::Done(outcome))
    }

    fn manage_stop(&mut self) {
        self.job = None;
    }

    fn relay_approval(&mut self, on: bool) {
        let replies = self.relay.set_approval(on, self.now());
        self.computer_gets(replies);
    }

    fn link_drops(&mut self) -> u32 {
        self.relay.link_drops()
    }

    fn relay_range(&mut self, lock: bool, near_on: Option<u32>) {
        let replies = self.relay.set_range(lock, near_on, self.now());
        self.computer_gets(replies);
    }

    fn relay_use(&mut self) -> Usage {
        self.relay.usage()
    }

    fn asking(&mut self) -> Option<Ask> {
        self.relay.asking()
    }

    fn take_event(&mut self) -> Option<Event> {
        self.relay.take_event()
    }

    fn shown(&mut self, id: u32) {
        let error = self.relay.shown(id, self.now());
        self.computer_gets(error);
    }

    fn deny(&mut self, id: u32) {
        let reply = self.relay.deny(id, self.now());
        self.computer_gets(reply);
    }

    fn relay_hold(&mut self, held: bool) {
        if held {
            let errors = self.relay.hold();
            self.computer_gets(errors);
        } else {
            self.relay.release();
        }
    }

    fn nonce(&mut self) -> [u8; 8] {
        // Changes from call to call and repeats from run to run.
        (self.clock.now().as_nanos() as u64).to_be_bytes()
    }

    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        self.random.fill(out)
    }

    fn link(&mut self) -> Link {
        let down = self.link_down();
        let world = lock(&self.world);
        match world.signal.filter(|_| !down) {
            Some(rssi) => Link::Up { rssi: Some(rssi) },
            None => Link::Down {
                fault: world.link_fault.then_some("HANDSHAKE FAILED"),
            },
        }
    }

    fn version(&self) -> &'static str {
        concat!(env!("CARGO_PKG_VERSION"), " emulator")
    }

    fn paired(&mut self) -> bool {
        lock(&self.world).key_pairing.paired()
    }

    fn pair_save(&mut self, record: &PairingRecord) -> Result<(), String> {
        let mut world = lock(&self.world);
        if world.store_fault {
            return Err("fake storage fault".into());
        }
        SlotStore::new(&mut world.key_pairing)
            .save(record)
            .map_err(|e| format!("{e:?}"))?;
        world.forgotten = false;
        Ok(())
    }

    fn link_pause(&mut self, paused: bool) {
        lock(&self.world).link_paused = paused;
    }

    fn forget_pairing(&mut self) -> Result<(), String> {
        let mut world = lock(&self.world);
        if world.store_fault {
            return Err("fake storage fault".into());
        }
        SlotStore::new(&mut world.key_pairing)
            .forget()
            .map_err(|e| format!("{e:?}"))?;
        world.forgotten = true;
        world.network = None;
        Ok(())
    }

    fn net(&self) -> Option<Net> {
        let world = lock(&self.world);
        let up = world.wifi == Wifi::Up;
        self.net.then(|| Net {
            address: up.then(|| Ipv4Addr::new(192, 168, 1, 42)),
            listening: up,
            installed: world.image == Image::Installed,
            last_beat: if world.net_stuck {
                self.last_beat
            } else {
                self.now()
            },
        })
    }

    fn store_dev_mode(&mut self, on: bool) -> Result<(), String> {
        lock(&self.world).dev_mode = on;
        Ok(())
    }

    fn store_settings(&mut self, settings: Settings) -> Result<(), String> {
        let mut world = lock(&self.world);
        if world.store_fault {
            return Err("fake storage fault".into());
        }
        world.settings = (
            Some(settings.brightness()),
            Some(settings.screen_off_seconds()),
            Some(settings.approval().into()),
        );
        world.auto_brightness = Some(settings.auto_brightness().into());
        world.range_lock = Some(settings.range_lock().into());
        world.settings_stored += 1;
        Ok(())
    }

    fn set_backlight(&mut self, percent: u8) {
        lock(&self.world).backlight = percent;
    }

    fn ambient_light(&mut self) -> Option<u16> {
        let now = self.now();
        self.light.read(now)
    }

    fn light_standby(&mut self) {
        let now = self.now();
        self.light.standby(now);
    }

    fn link_park(&mut self, park: bool) {
        self.parked_since = park.then(|| self.now());
        lock(&self.world).parking = park;
        if park {
            self.relay.link_down(self.now());
        }
    }

    /// Also after a shutdown that failed.
    fn link_parked(&mut self) -> bool {
        self.parked_since.is_some() && self.radio != Radio::Up
    }

    fn link_stuck(&self) -> bool {
        self.link_stuck
    }

    fn deep_sleep(&mut self, _wake: &[Button]) {
        let mut world = lock(&self.world);
        world.asleep = true;
        world.backlight = 0;
    }

    fn keep_image(&mut self) -> Result<(), String> {
        lock(&self.world).image = Image::Confirmed;
        Ok(())
    }

    fn reboot(&mut self) {
        lock(&self.world).reset = true;
    }
}

impl Board {
    fn link_down(&self) -> bool {
        let world = lock(&self.world);
        let paused = world.link_paused && !world.link_lags;
        world.forgotten || paused || world.parking || self.radio != Radio::Up
    }

    /// The USB host's tasks, which run while the control loop sleeps.
    fn usb_tasks(&mut self) {
        if !lock(&self.world).usb_stuck {
            self.usb_beat = self.now();
        }
    }

    /// The link task's handling of the Bluetooth stack.
    fn radio_task(&mut self) {
        let (park, fault) = {
            let world = lock(&self.world);
            (world.parking, world.deinit_fault)
        };
        match self.radio.turn(park) {
            Turn::Run | Turn::Wait => {}
            Turn::ShutDown => {
                let due = self
                    .parked_since
                    .is_some_and(|since| self.now().saturating_sub(since) >= PARK_TIME);
                if due && !lock(&self.world).park_hang {
                    self.radio.shut_down(!fault);
                }
            }
            Turn::Start => self.radio.started(),
            Turn::Stuck => self.link_stuck = true,
        }
    }

    fn page_gets(&mut self, reports: CompanionReports) {
        for report in reports.iter().flatten() {
            if let Some(message) = self.page.push(report) {
                if let Some(answer) = decode_answer(message.as_bytes()) {
                    lock(&self.world).to_page.push_back(answer);
                }
            }
        }
    }

    /// The dongle's side of the companion channel.
    fn companion_reports(&mut self) {
        let now = millis(self.now());
        let down = self.link_down() || lock(&self.world).signal.is_none();
        if down {
            self.to_key.clear();
            if let Some(answer) = self.companion.link_down(now) {
                self.page_gets(answer);
            }
        } else {
            self.companion.link_up();
        }
        loop {
            let Some(report) = lock(&self.world).from_page.pop_front() else {
                break;
            };
            match self.companion.from_page(&report, now) {
                FromPage::Nothing => {}
                FromPage::Forward(reports) => self.to_key.extend(reports.into_iter().flatten()),
                FromPage::Answer(reports) => self.page_gets(reports),
            }
        }
    }

    fn computer_gets(&mut self, reports: impl IntoIterator<Item = Report>) {
        let mut world = lock(&self.world);
        reports.into_iter().for_each(|r| world.computer_gets(r));
    }

    fn dongle_sends(&mut self, reports: Reports) {
        self.events
            .extend(reports.into_iter().flatten().map(UsbEvent::Report));
    }

    /// The dongle's clock and button.
    fn dongle_tick(&mut self) {
        if !self.attached || !self.dongle_attached {
            return;
        }
        let now = millis(self.now());
        let button = lock(&self.world).dongle_button;
        if let Some(reply) = self.dongle.tick(now, button, &mut self.random) {
            self.dongle_sends(reply.reports);
        }
    }

    /// What the BLE and USB client tasks do, apart from the control loop.
    fn relay_reports(&mut self) {
        if std::mem::take(&mut lock(&self.world).drop_link) {
            self.relay.link_down(self.now());
            let now = millis(self.now());
            self.to_key.clear();
            if let Some(answer) = self.companion.link_down(now) {
                self.page_gets(answer);
            }
        }
        self.companion_reports();
        self.touch_task();
        loop {
            let Some(report) = lock(&self.world).from_computer.pop_front() else {
                break;
            };
            // Without a link the dongle answers the computer itself.
            let error = if self.link_down() {
                refusal(&report)
            } else {
                self.relay.from_link(report, self.now())
            };
            self.computer_gets(error);
        }
        let due = self.relay.poll(self.now());
        self.computer_gets(due);
        while let Some(report) = self.relay.next_to_usb(self.now()) {
            lock(&self.world).relayed += 1;
            if !self.attached || lock(&self.world).mute {
                continue;
            }
            if let Some(reply) = self.answer(&report) {
                if self.relay.from_usb(&reply, self.now()) {
                    lock(&self.world).computer_gets(reply);
                }
            }
        }
    }

    /// The fake YubiKey: `INIT` on the broadcast channel gets a new channel, a
    /// `CBOR` request success, as if touched, and any other an error.
    /// Keepalives until the fake YubiKey is touched, then its success.
    fn touch_task(&mut self) {
        let Some((cid, due)) = self.awaiting_touch else {
            return;
        };
        if !self.attached || self.dongle_attached {
            self.awaiting_touch = None;
            return;
        }
        let now = self.now();
        let touched = std::mem::take(&mut lock(&self.world).key_touched);
        let reply = if touched {
            self.awaiting_touch = None;
            Fragmenter::new(cid, Command::CBOR, &[0])
                .ok()
                .and_then(|mut reports| reports.next())
        } else if now >= due {
            self.awaiting_touch = Some((cid, now + KEEPALIVE_PERIOD));
            Some(keepalive_packet(cid, KeepaliveStatus::UP_NEEDED))
        } else {
            None
        };
        if let Some(reply) = reply {
            if self.relay.from_usb(&reply, now) && !self.link_down() {
                lock(&self.world).computer_gets(reply);
            }
        }
    }

    fn answer(&mut self, report: &Report) -> Option<Report> {
        let message = match self.requests.push(report) {
            Ok(message) => message?,
            Err(e) => return Some(error_packet(e.cid, e.code)),
        };
        if message.command == Command::CANCEL {
            if lock(&self.world).signs_first {
                lock(&self.world).key_touched = true;
                return None;
            }
            // Only a request that waits for a touch can still be stopped.
            let (cid, _) = self.awaiting_touch.filter(|(c, _)| *c == message.cid)?;
            self.awaiting_touch = None;
            return Fragmenter::new(cid, Command::CBOR, &[Status::KEEPALIVE_CANCEL.0])
                .ok()?
                .next();
        }
        if message.command == Command::CBOR {
            let asks = matches!(bridge_core::approval::ctap2(message.data), Class::Ask(..));
            if asks && lock(&self.world).key_waits {
                self.awaiting_touch = Some((message.cid, self.now()));
                return None;
            }
            return Fragmenter::new(message.cid, Command::CBOR, &[0])
                .ok()?
                .next();
        }
        let nonce = message.data.try_into();
        let (BROADCAST_CID, Command::INIT, Ok(nonce)) = (message.cid, message.command, nonce)
        else {
            return Some(error_packet(message.cid, ErrorCode::INVALID_CMD));
        };
        self.channels += 1;
        let data = InitResponse {
            nonce,
            channel: self.channels,
            protocol_version: 2,
            device_version: [5, 4, 3],
            capabilities: Capabilities(Capabilities::WINK | Capabilities::CBOR),
        }
        .encode();
        Fragmenter::new(BROADCAST_CID, Command::INIT, &data)
            .ok()?
            .next()
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

fn dongle_lines() -> Vec<String> {
    vec![
        "1209:0001 class 00".into(),
        "fido-link dongle".into(),
        "if0 HID".into(),
    ]
}

/// Screen lines for a made-up YubiKey 5 with OTP, FIDO and CCID.
fn yubikey_lines() -> Vec<String> {
    const DEVICE: [u8; 18] = [
        18, 1, 0, 2, 0, 0, 0, 64, 0x50, 0x10, 0x07, 0x04, 0x43, 0x05, 1, 2, 0, 1,
    ];
    #[rustfmt::skip]
    const CONFIG: [u8; 57] = [
        9, 2, 57, 0, 3, 1, 0, 0x80, 15,
        9, 4, 0, 0, 1, 3, 1, 1, 0,
        7, 5, 0x81, 3, 8, 0, 10,
        9, 4, 1, 0, 2, 3, 0, 0, 0,
        7, 5, 0x04, 3, 64, 0, 2,
        7, 5, 0x84, 3, 64, 0, 2,
        9, 4, 2, 0, 0, 11, 0, 0, 0,
    ];
    match (usb_desc::device(&DEVICE), usb_desc::interfaces(&CONFIG)) {
        (Ok(device), Ok(interfaces)) => {
            usb_desc::lines(&device, "YubiKey OTP+FIDO+CCID", &interfaces)
        }
        _ => Vec::new(),
    }
}

/// The key unit: what `key-unit/src/main.rs` sets up and then loops over.
pub struct Sim {
    pub world: Arc<Mutex<World>>,
    pub pixels: Pixels,
    pub clock: Clock,
    app: App,
    pmu: Sy6970<FakePmu, Clock>,
    screen: Screen<Panel>,
    board: Board,
}

impl Sim {
    pub fn new(world: Arc<Mutex<World>>, pixels: Pixels, clock: Clock) -> Self {
        Self::boot(world, pixels, clock, None)
    }

    fn boot(
        world: Arc<Mutex<World>>,
        pixels: Pixels,
        clock: Clock,
        woken_by: Option<Button>,
    ) -> Self {
        let mut pmu = Sy6970::new(FakePmu(world.clone(), clock.clone()), clock.clone());
        // What the firmware does to the touch controller's reset pin.
        let held = world.clone();
        pmu.before_off(move || lock(&held).touch_live = false);
        let pmu_init = pmu.init();
        let Ok(mut screen) = Screen::new(Panel(pixels.clone()));
        app::show_boot(&mut screen, 1, &pmu, pmu_init);
        let (boot, net) = {
            let mut world = lock(&world);
            world.boots += 1;
            // RAM of the firmware.
            world.link_paused = false;
            world.asleep = false;
            world.parking = false;
            // What the bootloader does.
            world.image = match world.image {
                Image::Installed => Image::Trial,
                Image::Trial => {
                    log::warn!("the new image was rolled back");
                    Image::Confirmed
                }
                Image::Confirmed => Image::Confirmed,
            };
            let boot = app::Boot {
                dev_mode: world.dev_mode,
                trial: world.image == Image::Trial,
                settings: Settings::from_stored(
                    world.settings.0,
                    world.settings.1,
                    world.settings.2,
                    world.auto_brightness,
                    world.range_lock,
                ),
                woken_by,
            };
            (boot, world.dev_mode && world.wifi != Wifi::Off)
        };
        if boot.dev_mode && !net {
            screen.set(Line::Wifi, "Dev mode failed: no WiFi network set");
        }
        let app = App::new(&pmu, &mut screen, boot);
        let booted = clock.now();
        let board = Board {
            world: world.clone(),
            clock: clock.clone(),
            started: false,
            attached: false,
            dongle_attached: false,
            dongle: PairingDevice::new(),
            random: Counter(u8::try_from(lock(&world).boots % 100).unwrap_or(0) * 2),
            events: VecDeque::new(),
            relay: KeyRelay::new(),
            companion: DongleCompanion::new(),
            to_key: VecDeque::new(),
            page: Inbox::new(),
            key_unit: Inbox::new(),
            channels: 0,
            awaiting_touch: None,
            requests: Reassembler::new(),
            booted,
            light: Ltr553::new(FakeLight(world.clone())),
            net,
            job: None,
            last_beat: Duration::ZERO,
            parked_since: None,
            usb_beat: Duration::ZERO,
            radio: Radio::default(),
            link_stuck: false,
        };
        Self {
            world,
            pixels,
            clock,
            app,
            pmu,
            screen,
            board,
        }
    }

    /// One pass of the control loop. Returns how long to sleep before the next.
    pub fn step(&mut self) -> Duration {
        lock(&self.world).watchdog(self.clock.now());
        if std::mem::take(&mut lock(&self.world).reset) {
            // The PMU keeps its registers, the rest starts over.
            *self = Sim::new(self.world.clone(), self.pixels.clone(), self.clock.clone());
        }
        if lock(&self.world).asleep {
            return self.sleep();
        }
        loop {
            // Not in the condition: that would hold the lock over `touch`.
            let touch = lock(&self.world).touches.pop_front();
            match touch {
                Some(touch) => self.app.touch(touch),
                None => break,
            }
        }
        if std::mem::take(&mut lock(&self.world).touch_lost) {
            self.app.touch_lost();
        }
        let wanted = self.wants_touch();
        lock(&self.world).touch_live = wanted;
        self.board.radio_task();
        self.board.relay_reports();
        self.board.dongle_tick();
        let wait = self
            .app
            .step(&mut self.board, &mut self.pmu, &mut self.screen);
        self.board.usb_tasks();
        wait
    }

    /// Time passes with the control loop, and so the USB client task waiting on
    /// it, held up.
    pub fn stall(&mut self, duration: Duration) {
        self.clock.sleep(duration);
        lock(&self.world).watchdog(self.clock.now());
    }

    /// The board in deep sleep: the dongle, with no link, refuses what the
    /// computer sends, and a button boots the board.
    fn sleep(&mut self) -> Duration {
        lock(&self.world).touches.clear();
        self.board.relay_reports();
        let buttons = lock(&self.world).buttons;
        let woken_by = [Button::Power, Button::Demo]
            .into_iter()
            .find(|&b| buttons[b as usize]);
        if woken_by.is_some() {
            let (world, pixels) = (self.world.clone(), self.pixels.clone());
            *self = Sim::boot(world, pixels, self.clock.clone(), woken_by);
        }
        app::POLL
    }

    /// `awake`, `parking` or `asleep`.
    pub fn sleep_stage(&self) -> &'static str {
        let world = lock(&self.world);
        match (world.asleep, world.parking) {
            (true, _) => "asleep",
            (false, true) => "parking",
            (false, false) => "awake",
        }
    }

    /// Runs the loop for `duration`.
    pub fn advance(&mut self, duration: Duration) {
        let end = self.clock.now() + duration;
        loop {
            let wait = self.step();
            let left = end.saturating_sub(self.clock.now());
            if left.is_zero() {
                break;
            }
            self.clock.sleep(wait.min(left));
        }
    }

    pub fn session(&self) -> State {
        self.app.state()
    }

    /// What the menu shows.
    #[cfg(test)]
    pub fn info(&self) -> Info {
        self.app.info()
    }

    pub fn live_scene(&self) -> Option<Scene> {
        self.app.live_scene()
    }

    pub fn pairing_scene(&self) -> Option<Scene> {
        self.app.pairing_scene(self.board.now())
    }

    pub fn prompt(&self) -> Option<&Ask> {
        self.app.prompt()
    }

    pub fn question(&self) -> Option<&Change> {
        self.app.question()
    }

    /// Whether the touch controller would be out of reset.
    pub fn wants_touch(&self) -> bool {
        self.app.wants_touch(&self.pmu)
    }

    /// The diagnostics log, newest first.
    pub fn recent(&self) -> Vec<&'static str> {
        self.app.recent().lines().map(|(line, _)| line).collect()
    }

    /// What the diagnostics screen says, showing or not.
    pub fn diagnostics(&self) -> String {
        let lines = diagnostics::sections(&self.app.info());
        let lines: Vec<String> = lines.into_iter().flatten().map(|(l, _)| l).collect();
        lines.join(" ")
    }

    /// The activity log, newest first.
    pub fn activity(&self) -> impl Iterator<Item = &Event> {
        self.app.activity().entries().map(|entry| &entry.event)
    }

    pub fn code_lines(&self) -> Vec<String> {
        self.app.code_lines()
    }

    pub fn menu_title(&self) -> Option<&'static str> {
        self.app.menu_title()
    }

    /// What the status bar says, showing or not.
    pub fn bar(&self) -> String {
        let Some(bar) = self.screen.bar() else {
            return String::new();
        };
        let on = |on| if on { "on" } else { "off" };
        let battery = bar.battery.map_or_else(|| "?".into(), |p| p.to_string());
        format!(
            "battery={battery} low={} charging={} dongle={:?} dev={}",
            on(bar.low_battery),
            on(bar.charging),
            bar.dongle,
            on(bar.dev_mode),
        )
    }

    pub fn showing_art(&self) -> bool {
        self.screen.showing_art()
    }

    /// The rows of the status screen, also while the art is showing.
    pub fn status_rows(&self) -> impl Iterator<Item = String> {
        self.screen.status().rows().into_iter()
    }
}
