//! The settings the menu changes and the key unit keeps, and what follows from
//! them: when the screen goes dark and how bright it is.

use core::time::Duration;

/// Brightness choices, in percent. A tap goes to the next one.
const BRIGHTNESS: [u8; 5] = [10, 30, 50, 70, 100];
const DEFAULT_BRIGHTNESS: u8 = 70;
/// Idle time choices before the screen goes dark, in seconds.
const SCREEN_OFF: [u16; 4] = [15, 30, 60, 300];
const DEFAULT_SCREEN_OFF: u16 = 30;

/// Brightness steps of the backlight driver on the V1.1 board.
pub const BACKLIGHT_LEVELS: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    brightness: u8,
    screen_off_s: u16,
    approval: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            brightness: DEFAULT_BRIGHTNESS,
            screen_off_s: DEFAULT_SCREEN_OFF,
            approval: true,
        }
    }
}

impl Settings {
    /// From what is stored. Anything missing or not one of the choices is the
    /// default.
    pub fn from_stored(
        brightness: Option<u8>,
        screen_off_s: Option<u16>,
        approval: Option<u8>,
    ) -> Self {
        let default = Self::default();
        Self {
            brightness: brightness
                .filter(|b| BRIGHTNESS.contains(b))
                .unwrap_or(default.brightness),
            screen_off_s: screen_off_s
                .filter(|s| SCREEN_OFF.contains(s))
                .unwrap_or(default.screen_off_s),
            // Only a stored "off" switches it off.
            approval: approval != Some(0),
        }
    }

    /// Whether registrations and sign-ins have to be approved on the key unit.
    pub fn approval(self) -> bool {
        self.approval
    }

    pub fn toggle_approval(self) -> Self {
        Self {
            approval: !self.approval,
            ..self
        }
    }

    /// In percent, never zero.
    pub fn brightness(self) -> u8 {
        self.brightness
    }

    /// As stored.
    pub fn screen_off_seconds(self) -> u16 {
        self.screen_off_s
    }

    /// How long without input before the screen goes dark.
    pub fn screen_off(self) -> Duration {
        Duration::from_secs(self.screen_off_s.into())
    }

    pub fn next_brightness(self) -> Self {
        Self {
            brightness: after(&BRIGHTNESS, self.brightness),
            ..self
        }
    }

    pub fn next_screen_off(self) -> Self {
        Self {
            screen_off_s: after(&SCREEN_OFF, self.screen_off_s),
            ..self
        }
    }
}

/// The choice after `current`, wrapping around.
fn after<T: Copy + PartialEq>(choices: &[T], current: T) -> T {
    let next = choices
        .iter()
        .position(|&c| c == current)
        .map_or(0, |i| i + 1);
    choices[next % choices.len()]
}

/// The backlight driver step for a brightness in percent: 0 is off, anything
/// else at least 1.
pub fn backlight_level(percent: u8) -> u8 {
    let percent = u16::from(percent.min(100));
    let level = (percent * u16::from(BACKLIGHT_LEVELS) + 50) / 100;
    if percent == 0 {
        0
    } else {
        level.max(1) as u8
    }
}

/// A rough state of charge from the cell voltage, in percent. The curve is a
/// generic lithium cell's, not measured on this one, and reads high while
/// charging.
pub fn battery_percent(mv: u16) -> u8 {
    const CURVE: [(u16, u8); 8] = [
        (3300, 0),
        (3600, 10),
        (3700, 30),
        (3800, 50),
        (3900, 65),
        (4000, 80),
        (4100, 90),
        (4200, 100),
    ];
    let mut below = CURVE[0];
    for above in CURVE {
        if mv < above.0 {
            if above.0 == below.0 {
                return below.1;
            }
            let into = u32::from(mv.saturating_sub(below.0));
            let rise = u32::from(above.1 - below.1);
            return below.1 + (into * rise / u32::from(above.0 - below.0)) as u8;
        }
        below = above;
    }
    below.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_values_that_are_not_choices_become_the_defaults() {
        assert_eq!(Settings::from_stored(None, None, None), Settings::default());
        assert_eq!(
            Settings::from_stored(Some(0), Some(0), Some(7)),
            Settings::default()
        );
        assert!(Settings::default().approval());
        assert!(!Settings::from_stored(None, None, Some(0)).approval());
        let stored = Settings::from_stored(Some(30), Some(300), None);
        assert_eq!(stored.brightness(), 30);
        assert_eq!(stored.screen_off(), Duration::from_secs(300));
    }

    #[test]
    fn choices_cycle() {
        let mut settings = Settings::default();
        let mut seen = [0; 5];
        for slot in &mut seen {
            settings = settings.next_brightness();
            *slot = settings.brightness();
        }
        assert_eq!(seen, [100, 10, 30, 50, 70]);
        for wanted in [60, 300, 15, 30] {
            settings = settings.next_screen_off();
            assert_eq!(settings.screen_off_seconds(), wanted);
        }
    }

    #[test]
    fn backlight_levels() {
        assert_eq!(backlight_level(0), 0);
        assert_eq!(backlight_level(1), 1);
        assert_eq!(backlight_level(10), 2);
        assert_eq!(backlight_level(70), 11);
        assert_eq!(backlight_level(100), BACKLIGHT_LEVELS);
        assert_eq!(backlight_level(255), BACKLIGHT_LEVELS);
    }

    #[test]
    fn battery_estimate() {
        for (mv, percent) in [
            (0, 0),
            (3300, 0),
            (3600, 10),
            (3750, 40),
            (4200, 100),
            (5000, 100),
        ] {
            assert_eq!(battery_percent(mv), percent, "{mv} mV");
        }
    }
}
