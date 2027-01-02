//! SY6970 PMU: the registers needed to supply 5V (OTG boost) on the USB-C port.
//!
//! The PMU bus pin is wired straight to USB-C VBUS, so the boost must never be
//! enabled while something else is powering the port. [`Sy6970::enable_5v`]
//! checks that first and refuses on any doubt, including an I2C error. 5V counts
//! as off only once the output bit has been read back clear; until then
//! [`Sy6970::maybe_on`] stays true and the caller must keep retrying.
//!
//! The PMU's own watchdog runs while 5V is on, and only then, so that 5V does
//! not outlive the firmware's control of it: the caller [feeds](Sy6970::feed)
//! it, and if that stops, the PMU is expected to return to its defaults, which
//! have the boost off. That expiry is not verified for the SY6970. See
//! `.planning/decisions/2026-12-31-5v-dead-man-switch.md`.
//!
//! Register layout follows LilyGO's XPowersLib (`PowersSY6970.hpp`) and, where
//! that has no accessor, the register-compatible BQ25896 datasheet. None of it
//! is verified on hardware.

use alloc::boxed::Box;
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;

pub const ADDRESS: u8 = 0x6A;

const REG_ADC: u8 = 0x02;
const REG_POWER: u8 = 0x03;
const REG_CHARGE_CURRENT: u8 = 0x04;
const REG_SMALL_CURRENTS: u8 = 0x05;
const REG_TIMERS: u8 = 0x07;
const REG_STATUS: u8 = 0x0B;
const REG_FAULT: u8 = 0x0C;
const REG_VBAT: u8 = 0x0E;
const REG_VBUS: u8 = 0x11;

const ADC_CONTINUOUS: u8 = 0b1100_0000;
/// Write 1 to restart the watchdog; reads as 0.
const POWER_WATCHDOG_RESET: u8 = 1 << 6;
const POWER_OTG: u8 = 1 << 5;
const POWER_CHARGE: u8 = 1 << 4;
const TIMERS_WATCHDOG: u8 = 0b0011_0000;
/// 40 s, the shortest setting.
const TIMERS_WATCHDOG_40S: u8 = 0b0001_0000;
const STATUS_POWER_GOOD: u8 = 1 << 2;
/// `CHRG_STAT`: 1 is precharge, 2 fast charge, 3 done.
const STATUS_CHARGE_SHIFT: u8 = 3;
const FAULT_BOOST: u8 = 1 << 6;
const VBUS_GOOD: u8 = 1 << 7;
const BUS_NO_INPUT: u8 = 0;
const BUS_OTG: u8 = 7;

/// Charge current, about 0.5C for the listed 470 mAh. The cell's rating is
/// unverified, and the chip default is far higher.
const CHARGE_CURRENT_MA: u16 = 256;
const CHARGE_CURRENT_STEP_MA: u16 = 64;
/// Precharge (high nibble) and termination (low nibble) both at the 64 mA
/// minimum. The default termination current may equal the charge current above.
/// Unverified against the cell; the termination field follows the BQ25896.
const SMALL_CURRENTS_MIN: u8 = 0;

/// Above this the port counts as powered. An unpowered port reads 2600 mV,
/// the bottom of the ADC range.
const VBUS_PRESENT_MV: u16 = 3000;

/// Time for VBUS to discharge and for the 1 s ADC cycle to see it.
const SETTLE_MS: u32 = 1200;
/// Time for the boost converter to start.
const BOOST_START_MS: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// `VBUS_STAT`: 0 is no input, 7 is OTG.
    pub bus: u8,
    pub power_good: bool,
    pub vbus_good: bool,
    pub vbus_mv: u16,
}

impl Status {
    fn has_input(&self) -> bool {
        self.bus != BUS_NO_INPUT
            || self.power_good
            || self.vbus_good
            || self.vbus_mv > VBUS_PRESENT_MV
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    I2c(E),
    /// Something is already powering the port; 5V was left off.
    InputPresent(Status),
    /// The output bit stayed set after being cleared.
    StillOn,
    /// The watchdog setting did not read back; 5V was left off.
    WatchdogNotSet,
    /// There is no 5V whose watchdog could be fed.
    NotFeeding,
    /// The boost did not come up. See [`Sy6970::maybe_on`] for whether 5V is off.
    BoostFailed {
        status: Status,
        fault: u8,
    },
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Error::I2c(e)
    }
}

pub struct Sy6970<I, D> {
    i2c: I,
    delay: D,
    maybe_on: bool,
    configured: bool,
    /// Charging is only switched on while the current limits are set.
    charger_limited: bool,
    /// The boost came up and no switch-off has been attempted since.
    feeding: bool,
    before_off: Option<Box<dyn FnMut()>>,
}

impl<I: I2c, D: DelayNs> Sy6970<I, D> {
    pub fn new(i2c: I, delay: D) -> Self {
        Self {
            i2c,
            delay,
            // The PMU stays powered across an ESP32 reset.
            maybe_on: true,
            configured: false,
            charger_limited: false,
            feeding: false,
            before_off: None,
        }
    }

    /// Runs `hook` before every switch-off of 5V, ahead of the first transfer
    /// of it: for whatever else is on the bus and could jam it.
    pub fn before_off(&mut self, hook: impl FnMut() + 'static) {
        self.before_off = Some(Box::new(hook));
    }

    /// True until the 5V output has been confirmed off.
    pub fn maybe_on(&self) -> bool {
        self.maybe_on
    }

    /// True once [`Sy6970::init`] has succeeded and 5V is confirmed off.
    pub fn is_ready(&self) -> bool {
        self.configured && !self.maybe_on
    }

    /// Run at boot, and again until it succeeds. Also switches off a 5V output
    /// left on by the previous run.
    pub fn init(&mut self) -> Result<(), Error<I::Error>> {
        self.configured = false;
        self.charger_limited = false;
        // 5V off, confirmed, before anything else: this is also what disarms
        // the watchdog, whose expiry would reset the limits set next. Charging
        // stays off until they are set.
        self.disable_5v()?;
        self.configure_charger()?;
        self.charger_limited = true;
        self.update(REG_POWER, POWER_CHARGE | POWER_WATCHDOG_RESET, POWER_CHARGE)?;
        self.update(REG_ADC, ADC_CONTINUOUS, ADC_CONTINUOUS)?;
        self.configured = true;
        Ok(())
    }

    /// What the PMU holds before it is set up again, which after a watchdog
    /// expiry is what the expiry left. Reading clears latched faults. Nothing
    /// is logged if the bus does not answer.
    fn log_registers(&mut self) {
        let mut read = || -> Result<_, I::Error> {
            Ok([
                self.read(REG_POWER)?,
                self.read(REG_CHARGE_CURRENT)?,
                self.read(REG_TIMERS)?,
                self.read(REG_FAULT)?,
            ])
        };
        if let Ok([power, current, timers, fault]) = read() {
            log::info!(
                "PMU registers: 03={power:02x} 04={current:02x} 07={timers:02x} 0C={fault:02x}"
            );
        }
    }

    fn configure_charger(&mut self) -> Result<(), I::Error> {
        self.update(
            REG_CHARGE_CURRENT,
            0x7F,
            (CHARGE_CURRENT_MA / CHARGE_CURRENT_STEP_MA) as u8,
        )?;
        self.update(REG_SMALL_CURRENTS, 0xFF, SMALL_CURRENTS_MIN)
    }

    /// Switches 5V off and confirms it by reading back, then stops the
    /// watchdog. Charging goes back on if the current limits are set, and off
    /// otherwise. An I2C error with [`Sy6970::maybe_on`] false means that only
    /// the watchdog could not be stopped; [`Sy6970::init`] is then due again.
    pub fn disable_5v(&mut self) -> Result<(), Error<I::Error>> {
        // From here on the watchdog is left to finish the job, should the
        // switch-off fail.
        self.feeding = false;
        if let Some(hook) = self.before_off.as_mut() {
            hook();
        }
        // Only with a setup due: at boot, and after a failure.
        if !self.configured {
            self.log_registers();
        }
        let charge = if self.charger_limited {
            POWER_CHARGE
        } else {
            0
        };
        self.update(
            REG_POWER,
            POWER_OTG | POWER_CHARGE | POWER_WATCHDOG_RESET,
            charge,
        )?;
        if self.read(REG_POWER)? & POWER_OTG != 0 {
            self.maybe_on = true;
            return Err(Error::StillOn);
        }
        self.maybe_on = false;
        // Only now: until 5V is confirmed off the watchdog is its backstop.
        if let Err(e) = self.update(REG_TIMERS, TIMERS_WATCHDOG, 0) {
            self.configured = false;
            return Err(e.into());
        }
        Ok(())
    }

    /// Switches any 5V output off, waits, and fails if the port is still powered.
    pub fn check_no_input(&mut self) -> Result<(), Error<I::Error>> {
        self.disable_5v()?;
        self.delay.delay_ms(SETTLE_MS);
        let status = self.status()?;
        if status.has_input() {
            return Err(Error::InputPresent(status));
        }
        Ok(())
    }

    /// Whether something powers the port, read now, with 5V off. A failed read
    /// counts as yes.
    pub fn input_present(&mut self) -> bool {
        self.status().map_or(true, |status| status.has_input())
    }

    /// The last thing before the board sleeps: confirms 5V off again, fails if
    /// the port is powered, and stops the ADC. [`Sy6970::init`] starts it again.
    pub fn prepare_sleep(&mut self) -> Result<(), Error<I::Error>> {
        self.disable_5v()?;
        let status = self.status()?;
        if status.has_input() {
            return Err(Error::InputPresent(status));
        }
        // Only costs current: not a reason to stay awake.
        if self.update(REG_ADC, ADC_CONTINUOUS, 0).is_err() {
            log::warn!("PMU: the ADC was not stopped");
        }
        Ok(())
    }

    /// Supplies 5V on the port, only if nothing else is powering it.
    pub fn enable_5v(&mut self) -> Result<(), Error<I::Error>> {
        self.init()?;
        self.check_no_input()?;
        // Reading clears latched faults from earlier.
        self.read(REG_FAULT)?;
        let result = self.arm().and_then(|()| self.start_boost());
        if result.is_err() {
            // The first error is the one worth reporting. If this fails
            // the PMU counts as not set up, so that `init` is retried: the
            // boost may be on, or the watchdog still running.
            if self.disable_5v().is_err() {
                self.configured = false;
            }
        }
        result
    }

    /// Starts the watchdog, ahead of 5V.
    fn arm(&mut self) -> Result<(), Error<I::Error>> {
        self.update(REG_TIMERS, TIMERS_WATCHDOG, TIMERS_WATCHDOG_40S)?;
        if self.read(REG_TIMERS)? & TIMERS_WATCHDOG != TIMERS_WATCHDOG_40S {
            return Err(Error::WatchdogNotSet);
        }
        Ok(())
    }

    fn start_boost(&mut self) -> Result<(), Error<I::Error>> {
        // Before the write: a failed write may still have reached the chip.
        self.maybe_on = true;
        let bits = POWER_OTG | POWER_WATCHDOG_RESET;
        self.update(REG_POWER, bits, bits)?;
        self.delay.delay_ms(BOOST_START_MS);
        self.check_boost()?;
        self.feeding = true;
        Ok(())
    }

    /// Restarts the watchdog of a 5V output that is on. Call every second or
    /// so while it is wanted, after [`Sy6970::check_boost`]; never from a timer
    /// or a task of its own, which would go on while the caller hangs. It never
    /// switches 5V on: with the output bit clear it is an error.
    pub fn feed(&mut self) -> Result<(), Error<I::Error>> {
        if !self.feeding {
            return Err(Error::NotFeeding);
        }
        let power = self.read(REG_POWER)?;
        if power & POWER_OTG == 0 {
            let status = self.status()?;
            let fault = self.read(REG_FAULT)?;
            self.lost();
            return Err(Error::BoostFailed { status, fault });
        }
        let value = power | POWER_WATCHDOG_RESET;
        self.i2c.write(ADDRESS, &[REG_POWER, value])?;
        Ok(())
    }

    /// The PMU may have reset itself, and with it the current limits.
    fn lost(&mut self) {
        self.configured = false;
        self.charger_limited = false;
        self.feeding = false;
    }

    /// Verifies that the 5V output is still on and has not faulted. After a
    /// failure the PMU counts as not set up, and charging stays off until
    /// [`Sy6970::init`].
    pub fn check_boost(&mut self) -> Result<(), Error<I::Error>> {
        let result = self.read_boost();
        if result.is_err() {
            self.lost();
        }
        result
    }

    fn read_boost(&mut self) -> Result<(), Error<I::Error>> {
        let enabled = self.read(REG_POWER)? & POWER_OTG != 0;
        let fault = self.read(REG_FAULT)?;
        let status = self.status()?;
        if !enabled || fault & FAULT_BOOST != 0 || status.bus != BUS_OTG {
            return Err(Error::BoostFailed { status, fault });
        }
        Ok(())
    }

    pub fn status(&mut self) -> Result<Status, Error<I::Error>> {
        let status = self.read(REG_STATUS)?;
        let vbus = self.read(REG_VBUS)?;
        Ok(Status {
            bus: status >> 5,
            power_good: status & STATUS_POWER_GOOD != 0,
            vbus_good: vbus & VBUS_GOOD != 0,
            vbus_mv: 2600 + 100 * u16::from(vbus & 0x7F),
        })
    }

    /// Whether the cell is taking charge; not once it is full.
    pub fn charging(&mut self) -> Result<bool, Error<I::Error>> {
        let state = (self.read(REG_STATUS)? >> STATUS_CHARGE_SHIFT) & 0b11;
        Ok(state == 1 || state == 2)
    }

    pub fn battery_mv(&mut self) -> Result<u16, Error<I::Error>> {
        Ok(2304 + 20 * u16::from(self.read(REG_VBAT)? & 0x7F))
    }

    fn read(&mut self, reg: u8) -> Result<u8, I::Error> {
        let mut value = [0];
        self.i2c.write_read(ADDRESS, &[reg], &mut value)?;
        Ok(value[0])
    }

    fn update(&mut self, reg: u8, mask: u8, bits: u8) -> Result<(), I::Error> {
        let old = self.read(reg)?;
        self.i2c
            .write(ADDRESS, &[reg, (old & !mask) | (bits & mask)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    /// Register file that reports OTG status while the boost bit is set.
    struct Fake {
        regs: [u8; 0x15],
        boost_works: bool,
        fail_reads_of: Option<u8>,
        otg_writes: usize,
        /// The bus stops working right after the boost bit is set.
        dies_after_otg: bool,
        dead: bool,
        /// Writes that clear the boost bit are silently lost.
        stuck_on: bool,
        /// Writes to the timer register are silently lost.
        timers_stuck: bool,
        /// Writing the timer register fails.
        timers_write_fails: bool,
        /// The bus stops working right after the watchdog is started.
        dies_after_arm: bool,
        /// Seconds since the watchdog was last restarted.
        unfed: u32,
        /// Writes that restarted the watchdog.
        feeds: usize,
        /// Set while something else is live on the bus.
        other_live: Option<alloc::rc::Rc<core::cell::Cell<bool>>>,
    }

    impl Fake {
        fn new() -> Self {
            let mut regs = [0; 0x15];
            regs[REG_TIMERS as usize] = 0b1001_1101;
            regs[REG_CHARGE_CURRENT as usize] = 0b0010_0000;
            Self {
                regs,
                boost_works: true,
                fail_reads_of: None,
                otg_writes: 0,
                dies_after_otg: false,
                dead: false,
                stuck_on: false,
                timers_stuck: false,
                timers_write_fails: false,
                dies_after_arm: false,
                unfed: 0,
                feeds: 0,
                other_live: None,
            }
        }

        fn otg_on(&self) -> bool {
            self.regs[REG_POWER as usize] & POWER_OTG != 0
        }

        fn armed(&self) -> bool {
            self.regs[REG_TIMERS as usize] & TIMERS_WATCHDOG != 0
        }

        /// Time passes, on the PMU's own clock: whatever the bus does.
        fn tick(&mut self, seconds: u32) {
            for _ in 0..seconds {
                self.unfed += 1;
                if self.armed() && self.unfed >= 40 {
                    // Back to the power-on values.
                    let defaults = Fake::new().regs;
                    for reg in [REG_POWER, REG_CHARGE_CURRENT, REG_TIMERS] {
                        self.regs[reg as usize] = defaults[reg as usize];
                    }
                    self.regs[REG_POWER as usize] = POWER_CHARGE;
                    self.unfed = 0;
                }
            }
        }
    }

    impl ErrorType for Fake {
        type Error = ErrorKind;
    }

    impl I2c for Fake {
        fn transaction(&mut self, addr: u8, ops: &mut [Operation<'_>]) -> Result<(), ErrorKind> {
            assert_eq!(addr, ADDRESS);
            assert!(self.other_live.as_ref().is_none_or(|live| !live.get()));
            if self.dead {
                return Err(ErrorKind::Other);
            }
            match ops {
                [Operation::Write([reg]), Operation::Read(out)] => {
                    if self.fail_reads_of == Some(*reg) {
                        return Err(ErrorKind::Other);
                    }
                    out[0] = self.regs[*reg as usize];
                    if *reg == REG_STATUS && self.otg_on() && self.boost_works {
                        out[0] = BUS_OTG << 5;
                    }
                }
                [Operation::Write([reg, value])] => {
                    if *reg == REG_POWER && *value & POWER_OTG != 0 {
                        self.otg_writes += 1;
                        self.dead = self.dies_after_otg;
                    }
                    if *reg == REG_POWER && self.stuck_on && self.otg_on() {
                        return Ok(());
                    }
                    let mut value = *value;
                    if *reg == REG_TIMERS {
                        if self.timers_write_fails {
                            return Err(ErrorKind::Other);
                        }
                        if self.timers_stuck {
                            return Ok(());
                        }
                        // Never disarmed while 5V may be on.
                        if value & TIMERS_WATCHDOG == 0 {
                            assert!(!self.otg_on(), "disarmed with 5V on");
                        }
                    }
                    if *reg == REG_POWER {
                        // Never on without the watchdog.
                        if value & POWER_OTG != 0 {
                            assert!(self.armed(), "5V without the watchdog");
                        }
                        if value & POWER_WATCHDOG_RESET != 0 {
                            self.unfed = 0;
                            self.feeds += 1;
                            value &= !POWER_WATCHDOG_RESET;
                        }
                    }
                    self.regs[*reg as usize] = value;
                    if *reg == REG_TIMERS && self.dies_after_arm && self.armed() {
                        self.dead = true;
                        return Err(ErrorKind::Other);
                    }
                }
                _ => panic!("unexpected transaction"),
            }
            Ok(())
        }
    }

    struct NoDelay;
    impl DelayNs for NoDelay {
        fn delay_ns(&mut self, _: u32) {}
    }

    fn pmu(fake: Fake) -> Sy6970<Fake, NoDelay> {
        Sy6970::new(fake, NoDelay)
    }

    #[test]
    fn the_bus_is_cleared_before_every_switch_off() {
        use alloc::rc::Rc;
        use core::cell::Cell;

        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        // Something else is on the bus: the fake PMU fails the test on any
        // transfer before the hook has put it away.
        let live = Rc::new(Cell::new(true));
        p.i2c.other_live = Some(live.clone());
        let hook = live.clone();
        p.before_off(move || hook.set(false));
        // The write and the read-back.
        p.disable_5v().unwrap();
        assert!(!p.maybe_on());
        // Also when the bus then fails.
        live.set(true);
        p.i2c.dead = true;
        assert!(p.disable_5v().is_err());
        assert!(!live.get());
    }

    #[test]
    fn init_disarms_the_watchdog_clears_a_leftover_boost_and_limits_charging() {
        let mut fake = Fake::new();
        fake.regs[REG_POWER as usize] = POWER_OTG;
        let mut p = pmu(fake);
        p.init().unwrap();
        assert_eq!(p.i2c.regs[REG_TIMERS as usize], 0b1000_1101);
        assert_eq!(p.i2c.regs[REG_POWER as usize], POWER_CHARGE);
        assert_eq!(p.i2c.regs[REG_CHARGE_CURRENT as usize], 4);
        assert_eq!(p.i2c.regs[REG_SMALL_CURRENTS as usize], 0);
        assert!(p.is_ready());
    }

    #[test]
    fn five_volts_counts_as_on_until_a_disable_is_confirmed() {
        let mut fake = Fake::new();
        fake.dies_after_otg = true;
        let mut p = pmu(fake);
        assert!(matches!(p.enable_5v(), Err(Error::I2c(_))));
        assert!(p.i2c.otg_on());
        assert!(p.maybe_on());
        assert!(p.init().is_err());
        assert!(p.maybe_on() && !p.is_ready());

        p.i2c.dead = false;
        p.init().unwrap();
        assert!(!p.i2c.otg_on());
        assert!(p.is_ready());
    }

    #[test]
    fn a_lost_disable_write_is_noticed() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.stuck_on = true;
        assert_eq!(p.disable_5v(), Err(Error::StillOn));
        assert!(p.maybe_on());
    }

    #[test]
    fn init_retries_until_the_bus_answers() {
        let mut fake = Fake::new();
        fake.regs[REG_POWER as usize] = POWER_OTG;
        fake.dead = true;
        let mut p = pmu(fake);
        assert!(p.init().is_err());
        assert!(p.maybe_on() && !p.is_ready());
        p.i2c.dead = false;
        p.init().unwrap();
        assert!(p.is_ready());
    }

    #[test]
    fn a_failed_charger_setup_still_switches_5v_off_without_charging() {
        let mut fake = Fake::new();
        fake.regs[REG_POWER as usize] = POWER_OTG | POWER_CHARGE;
        fake.fail_reads_of = Some(REG_CHARGE_CURRENT);
        let mut p = pmu(fake);
        assert!(p.init().is_err());
        assert_eq!(p.i2c.regs[REG_POWER as usize], 0);
        assert!(!p.maybe_on() && !p.is_ready());
        p.check_no_input().unwrap();
        assert_eq!(p.i2c.regs[REG_POWER as usize], 0);

        p.i2c.fail_reads_of = None;
        p.init().unwrap();
        assert_eq!(p.i2c.regs[REG_POWER as usize], POWER_CHARGE);
    }

    #[test]
    fn enables_5v_on_an_unpowered_port() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        assert!(p.i2c.otg_on());
        p.check_boost().unwrap();
    }

    #[test]
    fn refuses_when_any_sign_of_input_power() {
        for (reg, value) in [
            (REG_STATUS, 1 << 5),
            (REG_STATUS, STATUS_POWER_GOOD),
            (REG_VBUS, VBUS_GOOD),
            (REG_VBUS, 24), // 5000 mV
        ] {
            let mut fake = Fake::new();
            fake.regs[reg as usize] = value;
            let mut p = pmu(fake);
            assert!(matches!(p.enable_5v(), Err(Error::InputPresent(_))));
            assert_eq!(p.i2c.otg_writes, 0, "reg {reg:#x} value {value:#x}");
        }
    }

    #[test]
    fn refuses_when_the_port_cannot_be_read() {
        for reg in [REG_STATUS, REG_VBUS] {
            let mut fake = Fake::new();
            fake.fail_reads_of = Some(reg);
            let mut p = pmu(fake);
            assert!(matches!(p.enable_5v(), Err(Error::I2c(_))));
            assert_eq!(p.i2c.otg_writes, 0);
        }
    }

    #[test]
    fn switches_off_again_if_the_boost_does_not_come_up() {
        let mut fake = Fake::new();
        fake.boost_works = false;
        let mut p = pmu(fake);
        assert!(matches!(p.enable_5v(), Err(Error::BoostFailed { .. })));
        assert_eq!(p.i2c.otg_writes, 1);
        assert!(!p.i2c.otg_on());
    }

    #[test]
    fn a_boost_fault_fails_the_health_check() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.regs[REG_FAULT as usize] = FAULT_BOOST;
        assert!(matches!(p.check_boost(), Err(Error::BoostFailed { .. })));
    }

    #[test]
    fn no_5v_unless_the_watchdog_setting_reads_back() {
        let mut fake = Fake::new();
        fake.timers_stuck = true;
        fake.regs[REG_TIMERS as usize] = 0;
        let mut p = pmu(fake);
        assert_eq!(p.enable_5v(), Err(Error::WatchdogNotSet));
        assert_eq!(p.i2c.otg_writes, 0);
        assert!(!p.maybe_on());
    }

    #[test]
    fn a_switch_off_that_fails_after_arming_has_init_retried() {
        let mut fake = Fake::new();
        // Disarmed, so that only arming can trigger the failure.
        fake.dies_after_arm = true;
        let mut p = pmu(fake);
        assert!(matches!(p.enable_5v(), Err(Error::I2c(_))));
        assert_eq!(p.i2c.otg_writes, 0);
        assert!(p.i2c.armed());
        assert!(!p.is_ready());
        p.i2c.dead = false;
        p.i2c.dies_after_arm = false;
        p.init().unwrap();
        assert!(!p.i2c.armed() && p.is_ready());
    }

    #[test]
    fn the_watchdog_runs_only_while_5v_is_on() {
        let mut p = pmu(Fake::new());
        p.init().unwrap();
        assert!(!p.i2c.armed());
        p.enable_5v().unwrap();
        assert_eq!(p.i2c.regs[REG_TIMERS as usize], 0b1001_1101);
        assert_eq!(p.i2c.feeds, 1);
        p.disable_5v().unwrap();
        assert!(!p.i2c.armed());
        assert_eq!(p.feed(), Err(Error::NotFeeding));
    }

    #[test]
    fn fed_5v_stays_on_and_unfed_5v_goes_off() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        for _ in 0..600 {
            p.i2c.tick(1);
            p.check_boost().unwrap();
            p.feed().unwrap();
        }
        p.i2c.tick(39);
        assert!(p.i2c.otg_on());
        p.i2c.tick(1);
        assert!(!p.i2c.otg_on());
    }

    #[test]
    fn a_dead_bus_leaves_the_watchdog_to_switch_off() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.dead = true;
        assert!(p.check_boost().is_err());
        assert!(p.disable_5v().is_err());
        p.i2c.tick(40);
        assert!(!p.i2c.otg_on());
        // Not known until the bus is back.
        assert!(p.maybe_on());
        assert!(p.init().is_err());
        p.i2c.dead = false;
        p.init().unwrap();
        assert!(!p.maybe_on() && p.is_ready());
    }

    #[test]
    fn a_failed_switch_off_is_never_followed_by_a_feed() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.stuck_on = true;
        assert_eq!(p.disable_5v(), Err(Error::StillOn));
        assert!(p.i2c.armed());
        assert_eq!(p.feed(), Err(Error::NotFeeding));
        assert_eq!(p.i2c.feeds, 1);
        p.i2c.tick(40);
        assert!(!p.i2c.otg_on());
    }

    #[test]
    fn feeding_after_an_expiry_fails_and_leaves_5v_and_charging_off() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.tick(40);
        assert!(matches!(p.feed(), Err(Error::BoostFailed { .. })));
        assert!(!p.i2c.otg_on());
        assert!(!p.is_ready());
        // The limits are the chip's defaults now: no charging until they are
        // set again.
        p.disable_5v().unwrap();
        assert_eq!(p.i2c.regs[REG_POWER as usize], 0);
        p.init().unwrap();
        assert_eq!(p.i2c.regs[REG_POWER as usize], POWER_CHARGE);
        assert_eq!(p.i2c.regs[REG_CHARGE_CURRENT as usize], 4);
    }

    #[test]
    fn a_failed_health_check_keeps_charging_off_until_init() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.tick(40);
        assert!(p.check_boost().is_err());
        p.disable_5v().unwrap();
        assert_eq!(p.i2c.regs[REG_POWER as usize], 0);
        assert!(!p.is_ready());
    }

    #[test]
    fn a_watchdog_that_cannot_be_stopped_is_stopped_by_init() {
        let mut p = pmu(Fake::new());
        p.enable_5v().unwrap();
        p.i2c.timers_write_fails = true;
        assert!(p.disable_5v().is_err());
        // 5V is confirmed off all the same.
        assert!(!p.maybe_on() && !p.is_ready());
        p.i2c.timers_write_fails = false;
        p.init().unwrap();
        assert!(!p.i2c.armed() && p.is_ready());
    }

    #[test]
    fn battery_voltage() {
        let mut fake = Fake::new();
        fake.regs[REG_VBAT as usize] = 0x80 | 75;
        assert_eq!(pmu(fake).battery_mv(), Ok(3804));
    }

    #[test]
    fn prepare_sleep_stops_the_adc_until_init() {
        let mut pmu = Sy6970::new(Fake::new(), NoDelay);
        pmu.init().unwrap();
        assert!(!pmu.input_present());
        pmu.prepare_sleep().unwrap();
        assert_eq!(pmu.i2c.regs[REG_ADC as usize] & ADC_CONTINUOUS, 0);
        pmu.init().unwrap();
        assert_eq!(
            pmu.i2c.regs[REG_ADC as usize] & ADC_CONTINUOUS,
            ADC_CONTINUOUS
        );
    }

    #[test]
    fn a_powered_or_silent_port_does_not_sleep() {
        let mut pmu = Sy6970::new(Fake::new(), NoDelay);
        pmu.init().unwrap();
        pmu.i2c.regs[REG_STATUS as usize] = STATUS_POWER_GOOD;
        assert!(pmu.input_present());
        assert!(matches!(pmu.prepare_sleep(), Err(Error::InputPresent(_))));
        assert_ne!(pmu.i2c.regs[REG_ADC as usize] & ADC_CONTINUOUS, 0);
        pmu.i2c.regs[REG_STATUS as usize] = 0;
        pmu.i2c.fail_reads_of = Some(REG_STATUS);
        assert!(pmu.input_present());
        assert!(pmu.prepare_sleep().is_err());
    }

    #[test]
    fn a_5v_that_stays_on_does_not_sleep() {
        let mut pmu = Sy6970::new(Fake::new(), NoDelay);
        pmu.init().unwrap();
        pmu.enable_5v().unwrap();
        pmu.i2c.stuck_on = true;
        assert!(matches!(pmu.prepare_sleep(), Err(Error::StillOn)));
        assert!(pmu.maybe_on());
    }
}
