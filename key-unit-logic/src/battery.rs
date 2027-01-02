//! When to warn that the battery is low, from the PMU's voltage readings.

/// Below this the battery counts as low: about 10 % of
/// [`battery_percent`](crate::settings::battery_percent)'s curve.
pub const LOW_MV: u16 = 3600;
/// At or above this it no longer does.
pub const RECOVERED_MV: u16 = 3700;
/// Readings in a row (one a second) that it takes either way, so that the sag
/// under a load step does not count.
const STREAK: u8 = 3;
/// Below this there was no conversion (the ADC reads 2304 mV then): a cell
/// that low could not run the board.
pub(crate) const NO_READING_MV: u16 = 2500;

#[derive(Debug, Default)]
pub struct LowBattery {
    low: bool,
    streak: u8,
}

impl LowBattery {
    pub fn is_low(&self) -> bool {
        self.low
    }

    /// Takes one reading, `None` if it failed, which changes nothing but breaks
    /// the run. True if the battery has just become low.
    pub fn update(&mut self, mv: Option<u16>) -> bool {
        let across = match mv.filter(|&mv| mv >= NO_READING_MV) {
            Some(mv) if self.low => mv >= RECOVERED_MV,
            Some(mv) => mv < LOW_MV,
            None => false,
        };
        if !across {
            self.streak = 0;
            return false;
        }
        self.streak += 1;
        if self.streak < STREAK {
            return false;
        }
        self.streak = 0;
        self.low = !self.low;
        self.low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(battery: &mut LowBattery, mv: u16, times: usize) -> usize {
        (0..times).filter(|_| battery.update(Some(mv))).count()
    }

    #[test]
    fn warns_once_after_a_run_of_low_readings() {
        let mut battery = LowBattery::default();
        assert_eq!(feed(&mut battery, LOW_MV, 10), 0);
        assert_eq!(feed(&mut battery, LOW_MV - 20, 2), 0);
        assert!(!battery.is_low());
        assert!(battery.update(Some(LOW_MV - 20)));
        assert_eq!(feed(&mut battery, LOW_MV - 20, 10), 0);
        assert!(battery.is_low());
    }

    #[test]
    fn a_short_sag_is_ignored() {
        let mut battery = LowBattery::default();
        for mv in [3500, 3500, 3900, 3500, 3500] {
            battery.update(Some(mv));
        }
        battery.update(None);
        battery.update(Some(3500));
        assert!(!battery.is_low());
    }

    #[test]
    fn stays_low_until_well_above_the_threshold() {
        let mut battery = LowBattery::default();
        feed(&mut battery, 3500, 3);
        feed(&mut battery, RECOVERED_MV - 20, 10);
        assert!(battery.is_low());
        feed(&mut battery, RECOVERED_MV, 3);
        assert!(!battery.is_low());
    }

    #[test]
    fn a_missing_reading_is_neither_low_nor_recovered() {
        let mut battery = LowBattery::default();
        for _ in 0..10 {
            battery.update(Some(2304));
            battery.update(None);
        }
        assert!(!battery.is_low());
        feed(&mut battery, 3500, 3);
        for _ in 0..10 {
            battery.update(None);
        }
        assert!(battery.is_low());
    }
}
