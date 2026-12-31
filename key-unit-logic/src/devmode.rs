//! WiFi developer mode: the button that toggles it, the stored setting, when a
//! freshly updated image is kept, and when the network task counts as stuck.

use core::time::Duration;

/// How long the BOOT button is held to toggle developer mode.
pub const TOGGLE_HOLD: Duration = Duration::from_secs(3);

/// The stored value that means on. Anything else, or nothing, is off.
pub const SETTING_ON: u8 = 1;

pub fn is_on(stored: Option<u8>) -> bool {
    stored == Some(SETTING_ON)
}

pub fn stored(on: bool) -> u8 {
    u8::from(on)
}

/// Fires once when a button has been held for [`TOGGLE_HOLD`].
#[derive(Debug, Default)]
pub struct LongPress {
    /// The button has been seen released, so a button held since boot does
    /// nothing.
    armed: bool,
    since: Option<Duration>,
}

impl LongPress {
    pub fn update(&mut self, pressed: bool, now: Duration) -> bool {
        if !pressed {
            self.armed = true;
            self.since = None;
            return false;
        }
        if !self.armed {
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.saturating_sub(since) < TOGGLE_HOLD {
            return false;
        }
        self.armed = false;
        true
    }
}

/// How long a new image must stay healthy before it is kept.
pub const HEALTHY_FOR: Duration = Duration::from_secs(10);
/// A new image not confirmed by then is rolled back.
pub const TRIAL_DEADLINE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Mark the image valid, then call [`Trial::confirmed`].
    Keep,
    /// Reboot without marking it, which brings the previous image back.
    RollBack,
}

/// The first boot of an image received over WiFi.
#[derive(Debug)]
pub struct Trial {
    pending: bool,
    healthy_since: Option<Duration>,
}

impl Trial {
    pub fn new(pending: bool) -> Self {
        Self {
            pending,
            healthy_since: None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn confirmed(&mut self) {
        self.pending = false;
    }

    /// `now` counts from boot. `None` while there is nothing to do.
    pub fn poll(&mut self, healthy: bool, now: Duration) -> Option<Verdict> {
        if !self.pending {
            return None;
        }
        if healthy {
            let since = *self.healthy_since.get_or_insert(now);
            if now.saturating_sub(since) >= HEALTHY_FOR {
                return Some(Verdict::Keep);
            }
        } else {
            self.healthy_since = None;
        }
        (now >= TRIAL_DEADLINE).then_some(Verdict::RollBack)
    }
}

/// The network task reports at least this often, through connecting, erasing
/// and receiving, or the board reboots to get it back.
pub const STALL_LIMIT: Duration = Duration::from_secs(120);

pub fn stalled(last_beat: Duration, now: Duration) -> bool {
    now.saturating_sub(last_beat) >= STALL_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn off_unless_stored_as_on() {
        assert!(!is_on(None));
        assert!(!is_on(Some(0)));
        assert!(!is_on(Some(0xFF)));
        assert!(is_on(Some(stored(true))));
        assert!(!is_on(Some(stored(false))));
    }

    #[test]
    fn a_long_press_fires_once() {
        let mut press = LongPress::default();
        assert!(!press.update(false, s(0)));
        assert!(!press.update(true, s(1)));
        assert!(!press.update(true, s(3)));
        assert!(press.update(true, s(4)));
        assert!(!press.update(true, s(60)));
        assert!(!press.update(false, s(61)));
        assert!(!press.update(true, s(62)));
        assert!(press.update(true, s(65)));
    }

    #[test]
    fn letting_go_starts_the_hold_over() {
        let mut press = LongPress::default();
        press.update(false, s(0));
        press.update(true, s(1));
        press.update(false, s(3));
        assert!(!press.update(true, s(4)));
        assert!(!press.update(true, s(6)));
    }

    #[test]
    fn a_button_held_since_boot_does_nothing() {
        let mut press = LongPress::default();
        assert!(!press.update(true, s(0)));
        assert!(!press.update(true, s(60)));
    }

    #[test]
    fn an_image_that_is_not_on_trial_needs_nothing() {
        let mut trial = Trial::new(false);
        assert_eq!(trial.poll(false, s(999)), None);
    }

    #[test]
    fn keeps_an_image_that_stays_healthy() {
        let mut trial = Trial::new(true);
        assert_eq!(trial.poll(false, s(1)), None);
        assert_eq!(trial.poll(true, s(20)), None);
        assert_eq!(trial.poll(true, s(29)), None);
        assert_eq!(trial.poll(true, s(30)), Some(Verdict::Keep));
        // Until the caller has managed to mark it.
        assert_eq!(trial.poll(true, s(31)), Some(Verdict::Keep));
        trial.confirmed();
        assert_eq!(trial.poll(false, s(999)), None);
    }

    #[test]
    fn health_must_be_continuous() {
        let mut trial = Trial::new(true);
        trial.poll(true, s(1));
        trial.poll(false, s(5));
        assert_eq!(trial.poll(true, s(12)), None);
        assert_eq!(trial.poll(true, s(22)), Some(Verdict::Keep));
    }

    #[test]
    fn rolls_back_an_image_that_does_not_come_up() {
        let mut trial = Trial::new(true);
        assert_eq!(trial.poll(false, s(119)), None);
        assert_eq!(trial.poll(false, s(120)), Some(Verdict::RollBack));
        // Healthy too late is still too late.
        assert_eq!(trial.poll(true, s(121)), Some(Verdict::RollBack));
    }

    #[test]
    fn a_silent_network_task_is_stuck() {
        assert!(!stalled(s(10), s(129)));
        assert!(stalled(s(10), s(130)));
        assert!(!stalled(s(10), s(5)));
    }
}
