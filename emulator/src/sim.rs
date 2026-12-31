//! The faked key unit hardware around the firmware's own control loop.
//!
//! The PMU driver, control loop, screens and drawing are `key-unit-logic`,
//! unchanged. Only the PMU's registers, the USB host, the buttons, the panel
//! and WiFi are made up here.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation};
use key_unit_logic::app::{self, App, Platform, UsbEvent};
use key_unit_logic::input::Touch;
use key_unit_logic::screen::{Line, Screen, PANEL_HEIGHT, PANEL_WIDTH};
use key_unit_logic::session::State;
use key_unit_logic::sy6970::{Sy6970, ADDRESS};
use key_unit_logic::usb_desc;

pub const WIDTH: usize = PANEL_WIDTH as usize;
pub const HEIGHT: usize = PANEL_HEIGHT as usize;

// SY6970 registers and bits, as the datasheet numbers them.
const REG_POWER: u8 = 0x03;
const REG_CHARGE_CURRENT: u8 = 0x04;
const REG_TIMERS: u8 = 0x07;
const REG_STATUS: u8 = 0x0B;
const REG_FAULT: u8 = 0x0C;
const REG_VBAT: u8 = 0x0E;
const REG_VBUS: u8 = 0x11;
const REGISTERS: usize = 0x15;
const OTG: u8 = 1 << 5;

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
    /// Built without credentials.
    Off,
    Down,
    Up,
}

/// Everything outside the firmware, set by the window or the script.
pub struct World {
    registers: [u8; REGISTERS],
    /// Something else is powering the USB-C port.
    pub cable: bool,
    /// A YubiKey is in the port.
    pub yubikey: bool,
    /// The 5V boost does not come up.
    pub boost_fault: bool,
    /// The PMU does not answer.
    pub i2c_dead: bool,
    /// Writes cannot clear the 5V enable bit.
    pub stuck_on: bool,
    pub battery_mv: u16,
    pub wifi: Wifi,
    /// Buttons held down, indexed by `Button`.
    pub buttons: [bool; 2],
    pub touches: VecDeque<Touch>,
    /// Restart the firmware, as the RESET button does.
    pub reset: bool,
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
            boost_fault: false,
            i2c_dead: false,
            stuck_on: false,
            battery_mv: 3900,
            wifi: Wifi::Off,
            buttons: [false; 2],
            touches: VecDeque::new(),
            reset: false,
        }
    }
}

impl World {
    /// Whether the PMU's 5V output is enabled.
    pub fn five_volts(&self) -> bool {
        self.registers[usize::from(REG_POWER)] & OTG != 0
    }

    fn boosting(&self) -> bool {
        self.five_volts() && !self.boost_fault
    }

    fn read(&self, register: u8) -> u8 {
        match register {
            // VBUS_STAT 7 is OTG, 1 a computer; bit 2 is power good.
            REG_STATUS if self.boosting() => 7 << 5,
            REG_STATUS if self.cable => (1 << 5) | (1 << 2),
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

    fn write(&mut self, register: u8, mut value: u8) {
        if register == REG_POWER && self.stuck_on && self.five_volts() {
            value |= OTG;
        }
        if register == REG_POWER && value & OTG != 0 && self.cable {
            log::error!("HAZARD: 5V enabled while the port is powered");
        }
        if let Some(slot) = self.registers.get_mut(usize::from(register)) {
            *slot = value;
        }
    }
}

pub struct FakePmu(Arc<Mutex<World>>);

impl ErrorType for FakePmu {
    type Error = ErrorKind;
}

impl I2c for FakePmu {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let mut world = lock(&self.0);
        if world.i2c_dead || address != ADDRESS {
            return Err(ErrorKind::Other);
        }
        match operations {
            [Operation::Write([register]), Operation::Read([out])] => *out = world.read(*register),
            [Operation::Write([register, value])] => world.write(*register, *value),
            _ => return Err(ErrorKind::Other),
        }
        Ok(())
    }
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

/// The fake USB host and buttons.
struct Board {
    world: Arc<Mutex<World>>,
    clock: Clock,
    started: bool,
    attached: bool,
}

impl Platform for Board {
    type UsbError = Infallible;

    fn now(&self) -> Duration {
        self.clock.now()
    }

    fn buttons(&mut self) -> [bool; 2] {
        lock(&self.world).buttons
    }

    fn usb_started(&self) -> bool {
        self.started
    }

    fn usb_start(&mut self) -> Result<(), Infallible> {
        self.started = true;
        Ok(())
    }

    /// A YubiKey enumerates while it is in the port and powered.
    fn usb_poll(&mut self) -> Option<UsbEvent<Infallible>> {
        let world = lock(&self.world);
        let present = self.started && world.yubikey && world.boosting();
        if present == self.attached {
            return None;
        }
        self.attached = present;
        Some(if present {
            UsbEvent::Attached(yubikey_lines())
        } else {
            UsbEvent::Gone
        })
    }

    fn wifi_status(&self) -> Option<&'static str> {
        // The strings of `key-unit/src/wifi_log.rs`.
        match lock(&self.world).wifi {
            Wifi::Off => Some("WiFi log off (built without WIFI_SSID)"),
            Wifi::Down => None,
            Wifi::Up => Some("WiFi up: logging over UDP"),
        }
    }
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
        let mut pmu = Sy6970::new(FakePmu(world.clone()), clock.clone());
        let pmu_init = pmu.init();
        let Ok(mut screen) = Screen::new(Panel(pixels.clone()));
        app::show_boot(&mut screen, 1, &pmu, pmu_init);
        screen.set(Line::Wifi, "WiFi: not connected");
        let app = App::new(&pmu, &mut screen);
        let board = Board {
            world: world.clone(),
            clock: clock.clone(),
            started: false,
            attached: false,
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
        if std::mem::take(&mut lock(&self.world).reset) {
            // The PMU keeps its registers, the rest starts over.
            *self = Sim::new(self.world.clone(), self.pixels.clone(), self.clock.clone());
        }
        loop {
            // Not in the condition: that would hold the lock over `touch`.
            let touch = lock(&self.world).touches.pop_front();
            match touch {
                Some(touch) => self.app.touch(touch),
                None => break,
            }
        }
        self.app
            .step(&mut self.board, &mut self.pmu, &mut self.screen)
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

    pub fn menu_title(&self) -> Option<&'static str> {
        self.app.menu_title()
    }

    pub fn showing_art(&self) -> bool {
        self.screen.showing_art()
    }

    /// The rows of the status screen, also while the art is showing.
    pub fn status_rows(&self) -> impl Iterator<Item = String> {
        self.screen.status().rows().into_iter()
    }
}
