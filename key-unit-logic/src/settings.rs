//! The settings the menu changes and the key unit keeps, and what follows from
//! them: when the screen goes dark and how bright it is.

use core::time::Duration;

/// Manual brightness choices, in percent. A tap goes to the next one; after the
/// last comes automatic.
const BRIGHTNESS: [u8; 5] = [10, 30, 50, 70, 100];
/// Also what automatic brightness shows while the sensor gives nothing.
const DEFAULT_BRIGHTNESS: u8 = 70;
/// Idle time choices before the screen goes dark, in seconds.
const SCREEN_OFF: [u16; 4] = [15, 30, 60, 300];
const DEFAULT_SCREEN_OFF: u16 = 30;

/// Brightness steps of the backlight driver on the V1.1 board.
pub const BACKLIGHT_LEVELS: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    brightness: u8,
    auto_brightness: bool,
    screen_off_s: u16,
    approval: bool,
    range_lock: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            brightness: DEFAULT_BRIGHTNESS,
            auto_brightness: true,
            screen_off_s: DEFAULT_SCREEN_OFF,
            approval: true,
            range_lock: false,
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
        auto_brightness: Option<u8>,
        range_lock: Option<u8>,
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
            auto_brightness: auto_brightness != Some(0),
            // Only a stored "on" switches it on.
            range_lock: range_lock == Some(1),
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

    /// Whether requests are refused while the dongle is out of
    /// [range](crate::range).
    pub fn range_lock(self) -> bool {
        self.range_lock
    }

    pub fn toggle_range_lock(self) -> Self {
        Self {
            range_lock: !self.range_lock,
            ..self
        }
    }

    /// Whether the brightness follows the light sensor.
    pub fn auto_brightness(self) -> bool {
        self.auto_brightness
    }

    /// The manual brightness, in percent, never zero.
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
        let [darkest, .., brightest] = BRIGHTNESS;
        let (auto_brightness, brightness) = if self.auto_brightness {
            (false, darkest)
        } else if self.brightness == brightest {
            (true, DEFAULT_BRIGHTNESS)
        } else {
            (false, after(&BRIGHTNESS, self.brightness))
        };
        Self {
            auto_brightness,
            brightness,
            ..self
        }
    }

    /// With a brightness from the computer: one of the menu's choices, or 0
    /// for automatic.
    pub fn with_brightness(self, percent: u8) -> Option<Self> {
        let auto_brightness = percent == 0;
        let brightness = if auto_brightness {
            DEFAULT_BRIGHTNESS
        } else {
            BRIGHTNESS.contains(&percent).then_some(percent)?
        };
        Some(Self {
            brightness,
            auto_brightness,
            ..self
        })
    }

    /// With an idle time from the computer: one of the menu's choices.
    pub fn with_screen_off(self, seconds: u16) -> Option<Self> {
        SCREEN_OFF.contains(&seconds).then_some(Self {
            screen_off_s: seconds,
            ..self
        })
    }

    pub fn with_approval_on(self) -> Self {
        Self {
            approval: true,
            ..self
        }
    }

    pub fn with_range_lock_on(self) -> Self {
        Self {
            range_lock: true,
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
        assert_eq!(
            Settings::from_stored(None, None, None, None, None),
            Settings::default()
        );
        assert_eq!(
            Settings::from_stored(Some(0), Some(0), Some(7), Some(7), Some(7)),
            Settings::default()
        );
        assert!(Settings::default().approval());
        assert!(!Settings::from_stored(None, None, Some(0), None, None).approval());
        assert!(!Settings::default().range_lock());
        assert!(Settings::from_stored(None, None, None, None, Some(1)).range_lock());
        assert!(Settings::default().auto_brightness());
        let stored = Settings::from_stored(Some(30), Some(300), None, Some(0), None);
        assert!(!stored.auto_brightness());
        assert_eq!(stored.brightness(), 30);
        assert_eq!(stored.screen_off(), Duration::from_secs(300));
    }

    #[test]
    fn choices_cycle() {
        let mut settings = Settings::default();
        let mut seen = [None; 6];
        for slot in &mut seen {
            settings = settings.next_brightness();
            *slot = (!settings.auto_brightness()).then(|| settings.brightness());
        }
        assert_eq!(
            seen,
            [Some(10), Some(30), Some(50), Some(70), Some(100), None]
        );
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
