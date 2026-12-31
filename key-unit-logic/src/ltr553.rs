//! LTR-553ALS-01 ambient light sensor, on the PMU's I2C bus. Only its light
//! channel is used; the proximity sensor and its emitter stay in standby.
//!
//! Registers and timing follow Lite-On's data sheet DS86-2014-0007, which
//! LilyGO ships as `datasheet/C492375.PDF.pdf`; the address is the one their
//! `LTR553ALS_Sensor` example uses. **Not verified on hardware.**

use core::time::Duration;

use embedded_hal::i2c::I2c;
use log::warn;

pub const ADDRESS: u8 = 0x23;

const REG_CONTR: u8 = 0x80;
const REG_MEAS_RATE: u8 = 0x85;
const REG_PART_ID: u8 = 0x86;
const REG_DATA: u8 = 0x88;
const REG_STATUS: u8 = 0x8C;

/// `PART_ID` (its revision nibble aside) and `MANUFAC_ID`, which follows it.
const PART: u8 = 0x9;
const MANUFACTURER: u8 = 0x05;
/// Integration time 100 ms, one measurement every 500 ms.
const MEAS_RATE: u8 = 0x03;
/// Gain 8 (up to about 8k lux), active.
const CONTR_ACTIVE: u8 = 0b011 << 2 | 1;
const CONTR_STANDBY: u8 = 0;
const STATUS_INVALID: u8 = 1 << 7;

/// Wake-up (10 ms) and the first integration.
const WAKE: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
enum State {
    /// Not set up; try again from then on.
    Unset(Duration),
    /// Measuring; the first result is due then.
    Active(Duration),
}

pub struct Ltr553<I> {
    i2c: I,
    state: State,
}

impl<I: I2c> Ltr553<I> {
    /// The bus has to bound how long a transfer may take.
    pub fn new(i2c: I) -> Self {
        Self {
            i2c,
            state: State::Unset(Duration::ZERO),
        }
    }

    /// The visible and infrared channel, in counts. `None` if there is nothing
    /// to report yet. Sets the sensor up first, and again after an error, at
    /// most every 10 s.
    pub fn read(&mut self, now: Duration) -> Option<u16> {
        match self.state {
            State::Unset(at) if now >= at => {
                self.state = match self.set_up() {
                    Ok(true) => State::Active(now + WAKE),
                    Ok(false) => {
                        warn!("light sensor: not an LTR-553");
                        State::Unset(now + RETRY)
                    }
                    Err(e) => {
                        warn!("light sensor: {e:?}");
                        State::Unset(now + RETRY)
                    }
                };
                None
            }
            State::Active(at) if now >= at => match self.measure() {
                Ok(counts) => counts,
                Err(e) => {
                    warn!("light sensor: {e:?}");
                    self.state = State::Unset(now + RETRY);
                    None
                }
            },
            State::Unset(_) | State::Active(_) => None,
        }
    }

    /// Stops measuring, for sleep. The next [`Ltr553::read`] sets the sensor up
    /// again.
    pub fn standby(&mut self, now: Duration) {
        if let Err(e) = self.i2c.write(ADDRESS, &[REG_CONTR, CONTR_STANDBY]) {
            warn!("light sensor: {e:?}");
        }
        self.state = State::Unset(now);
    }

    fn set_up(&mut self) -> Result<bool, I::Error> {
        let mut id = [0; 2];
        self.i2c.write_read(ADDRESS, &[REG_PART_ID], &mut id)?;
        if id[0] >> 4 != PART || id[1] != MANUFACTURER {
            return Ok(false);
        }
        self.i2c.write(ADDRESS, &[REG_MEAS_RATE, MEAS_RATE])?;
        self.i2c.write(ADDRESS, &[REG_CONTR, CONTR_ACTIVE])?;
        Ok(true)
    }

    fn measure(&mut self) -> Result<Option<u16>, I::Error> {
        let mut status = [0];
        self.i2c.write_read(ADDRESS, &[REG_STATUS], &mut status)?;
        if status[0] & STATUS_INVALID != 0 {
            return Ok(None);
        }
        // Channel 1, then channel 0, in one read: the sensor holds all four
        // registers until the last one has been read.
        let mut data = [0; 4];
        self.i2c.write_read(ADDRESS, &[REG_DATA], &mut data)?;
        Ok(Some(u16::from_le_bytes([data[2], data[3]])))
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    use super::*;

    struct Fake {
        regs: [u8; 0x100],
        dead: bool,
        writes: Vec<(u8, u8)>,
        transfers: usize,
    }

    impl Fake {
        fn new() -> Self {
            let mut regs = [0; 0x100];
            regs[usize::from(REG_PART_ID)] = 0x92;
            regs[usize::from(REG_PART_ID) + 1] = MANUFACTURER;
            // Channel 1 reads 0x1122, channel 0 0x3344.
            regs[0x88..0x8C].copy_from_slice(&[0x22, 0x11, 0x44, 0x33]);
            Self {
                regs,
                dead: false,
                writes: Vec::new(),
                transfers: 0,
            }
        }
    }

    impl ErrorType for Fake {
        type Error = ErrorKind;
    }

    impl I2c for Fake {
        fn transaction(&mut self, addr: u8, ops: &mut [Operation<'_>]) -> Result<(), ErrorKind> {
            assert_eq!(addr, ADDRESS);
            self.transfers += 1;
            if self.dead {
                return Err(ErrorKind::Other);
            }
            match ops {
                [Operation::Write([reg]), Operation::Read(out)] => {
                    let at = usize::from(*reg);
                    out.copy_from_slice(&self.regs[at..at + out.len()]);
                }
                [Operation::Write([reg, value])] => self.writes.push((*reg, *value)),
                _ => panic!("unexpected transaction"),
            }
            Ok(())
        }
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn sets_up_then_reads_channel_0_after_the_wake_up() {
        let mut sensor = Ltr553::new(Fake::new());
        assert_eq!(sensor.read(ms(0)), None);
        assert_eq!(sensor.i2c.writes, [(0x85, 0x03), (0x80, 0x0D)]);
        assert_eq!(sensor.read(ms(199)), None);
        assert_eq!(sensor.read(ms(200)), Some(0x3344));
        sensor.i2c.regs[usize::from(REG_STATUS)] = STATUS_INVALID;
        assert_eq!(sensor.read(ms(700)), None);
    }

    #[test]
    fn standby_stops_it_until_the_next_read() {
        let mut sensor = Ltr553::new(Fake::new());
        sensor.read(ms(0));
        sensor.standby(ms(500));
        assert_eq!(sensor.i2c.writes.last(), Some(&(REG_CONTR, 0)));
        assert_eq!(sensor.read(ms(600)), None);
        assert_eq!(sensor.i2c.writes.last(), Some(&(REG_CONTR, CONTR_ACTIVE)));
        assert_eq!(sensor.read(ms(800)), Some(0x3344));
    }

    #[test]
    fn an_error_or_another_chip_is_retried_only_after_a_while() {
        let mut sensor = Ltr553::new(Fake::new());
        sensor.i2c.dead = true;
        assert_eq!(sensor.read(ms(0)), None);
        assert_eq!(sensor.read(ms(9_999)), None);
        assert_eq!(sensor.i2c.transfers, 1);
        sensor.i2c.dead = false;
        sensor.i2c.regs[usize::from(REG_PART_ID)] = 0;
        assert_eq!(sensor.read(ms(10_000)), None);
        assert!(sensor.i2c.writes.is_empty());
        sensor.i2c.regs[usize::from(REG_PART_ID)] = 0x92;
        assert_eq!(sensor.read(ms(20_000)), None);
        assert_eq!(sensor.read(ms(20_200)), Some(0x3344));
        sensor.i2c.dead = true;
        assert_eq!(sensor.read(ms(20_700)), None);
        let transfers = sensor.i2c.transfers;
        assert_eq!(sensor.read(ms(21_200)), None);
        assert_eq!(sensor.i2c.transfers, transfers);
    }
}
