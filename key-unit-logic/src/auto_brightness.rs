//! The backlight that follows the light sensor: smoothed, with hysteresis, and
//! changed one step at a time.

use core::time::Duration;

/// How often to ask the sensor.
pub const READ_PERIOD: Duration = Duration::from_millis(500);
/// Between two steps of a change.
const STEP_PERIOD: Duration = Duration::from_millis(250);
/// In percent. Each is its own step of the backlight driver.
const STEP: u8 = 10;
/// Also the lowest, for a dark room.
const DARKEST: u8 = 20;

/// The sensor counts from which each brightness applies, `DARKEST` first. The
/// data sheet gives about 8 counts per lux at the settings used. **Not
/// calibrated on the board.**
const FROM: [u16; 9] = [0, 40, 160, 500, 1200, 3000, 7000, 18000, 40000];

#[derive(Debug, Default)]
pub struct AutoBrightness {
    /// Of the sensor's counts; `None` until the first reading.
    smoothed: Option<u32>,
    /// Index into `FROM`.
    band: usize,
    /// In percent.
    level: u8,
    next_step: Duration,
}

impl AutoBrightness {
    /// Takes one reading of the sensor.
    pub fn reading(&mut self, counts: u16) {
        let counts = u32::from(counts);
        let first = self.smoothed.is_none();
        let smoothed = self.smoothed.map_or(counts, |s| u32::midpoint(s, counts));
        self.smoothed = Some(smoothed);
        // A band is left only well past its edge, so that it cannot flicker.
        while FROM
            .get(self.band + 1)
            .is_some_and(|&from| smoothed >= margin(first, from, 9))
        {
            self.band += 1;
        }
        while self.band > 0 && smoothed < margin(first, FROM[self.band], 6) {
            self.band -= 1;
        }
        if first {
            self.level = self.target();
        }
    }

    /// The smoothed counts, for calibrating on the board.
    pub fn counts(&self) -> Option<u32> {
        self.smoothed
    }

    fn target(&self) -> u8 {
        DARKEST + STEP * self.band as u8
    }

    /// Moves one step towards what the light asks for, if it is time, and
    /// returns the brightness in percent. `None` until the sensor has been
    /// read.
    pub fn percent(&mut self, now: Duration) -> Option<u8> {
        self.smoothed?;
        let target = self.target();
        if self.level != target && now >= self.next_step {
            self.next_step = now + STEP_PERIOD;
            self.level = if self.level < target {
                self.level + STEP
            } else {
                self.level - STEP
            };
        }
        Some(self.level)
    }
}

/// `from` raised by an eighth (9) or lowered by a quarter (6), except for the
/// first reading.
fn margin(first: bool, from: u16, eighths: u32) -> u32 {
    let eighths = if first { 8 } else { eighths };
    u32::from(from) * eighths / 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::backlight_level;

    fn settle(auto: &mut AutoBrightness, counts: u16) -> u8 {
        for _ in 0..60 {
            auto.reading(counts);
        }
        for second in 0..60 {
            auto.percent(Duration::from_secs(1000 + second));
        }
        auto.next_step = Duration::ZERO;
        auto.level
    }

    #[test]
    fn nothing_until_read_then_at_once() {
        let mut auto = AutoBrightness::default();
        assert_eq!(auto.percent(Duration::ZERO), None);
        auto.reading(3200);
        assert_eq!(auto.percent(Duration::ZERO), Some(70));
    }

    #[test]
    fn darker_and_brighter_stay_within_the_ends() {
        let mut auto = AutoBrightness::default();
        assert_eq!(settle(&mut auto, 0), 20);
        assert_eq!(settle(&mut auto, u16::MAX), 100);
    }

    #[test]
    fn a_change_is_made_in_steps() {
        let mut auto = AutoBrightness::default();
        auto.reading(u16::MAX);
        for _ in 0..60 {
            auto.reading(0);
        }
        let mut seen = 100;
        for ms in (0..3000).step_by(50) {
            let now = auto.percent(Duration::from_millis(ms)).unwrap();
            assert!(now == seen || now + STEP == seen, "{seen} to {now}");
            seen = now;
        }
        assert_eq!(seen, 20);
    }

    #[test]
    fn one_odd_reading_and_noise_at_an_edge_change_little() {
        let mut auto = AutoBrightness::default();
        auto.reading(5000);
        assert_eq!(auto.target(), 70);
        // A shadow passing.
        auto.reading(0);
        assert_eq!(auto.target(), 70);
        let mut auto = AutoBrightness::default();
        auto.reading(3100);
        for i in 0..100 {
            auto.reading(if i % 2 == 0 { 2800 } else { 3200 });
            assert_eq!(auto.target(), 70);
        }
    }

    #[test]
    fn every_percent_is_its_own_backlight_step() {
        let levels: alloc::vec::Vec<u8> = (0..FROM.len() as u8)
            .map(|i| backlight_level(DARKEST + STEP * i))
            .collect();
        assert!(levels.windows(2).all(|w| w[0] < w[1]), "{levels:?}");
    }
}
