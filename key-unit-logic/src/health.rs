//! What the control loop does about the tasks beside it: the USB host's two, and
//! the Bluetooth stack that sleep shuts down.

use core::time::Duration;

/// The USB tasks each report at least once a second while they work, or the
/// board restarts. Above the 10 s the control loop itself may stall, during
/// which the client task blocks on the full event queue.
pub const USB_STALL_LIMIT: Duration = Duration::from_secs(15);

/// `oldest`: the older of the two tasks' last reports.
pub fn usb_stalled(oldest: Duration, now: Duration) -> bool {
    now.saturating_sub(oldest) >= USB_STALL_LIMIT
}

/// The Bluetooth stack, as the task that owns it sees it. It starts up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Radio {
    #[default]
    Up,
    Down,
    /// Shutting it down failed, leaving it in an unknown state.
    Broken,
}

/// What that task has to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Run the link.
    Run,
    /// Shut the stack down, then [`Radio::shut_down`].
    ShutDown,
    /// Parked: nothing.
    Wait,
    /// Start the stack, then [`Radio::started`].
    Start,
    /// The link is wanted and only a restart of the board can bring it back.
    Stuck,
}

impl Radio {
    /// `park`: the stack is to be down, for sleep.
    pub fn turn(self, park: bool) -> Turn {
        match (self, park) {
            (Radio::Up, false) => Turn::Run,
            (Radio::Up, true) => Turn::ShutDown,
            (Radio::Down | Radio::Broken, true) => Turn::Wait,
            (Radio::Down, false) => Turn::Start,
            (Radio::Broken, false) => Turn::Stuck,
        }
    }

    /// A failure still counts as parked: deep sleep powers the radio down, and
    /// waking is a fresh boot.
    pub fn shut_down(&mut self, ok: bool) {
        *self = if ok { Radio::Down } else { Radio::Broken };
    }

    pub fn started(&mut self) {
        *self = Radio::Up;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn silent_usb_tasks_are_stuck() {
        assert!(!usb_stalled(s(10), s(24)));
        assert!(usb_stalled(s(10), s(25)));
        // A report that landed after the clock was read.
        assert!(!usb_stalled(s(10), s(5)));
    }

    #[test]
    fn the_radio_parks_and_comes_back() {
        let mut radio = Radio::default();
        assert_eq!(radio.turn(false), Turn::Run);
        assert_eq!(radio.turn(true), Turn::ShutDown);
        radio.shut_down(true);
        assert_eq!(radio.turn(true), Turn::Wait);
        assert_eq!(radio.turn(false), Turn::Start);
        radio.started();
        assert_eq!(radio.turn(false), Turn::Run);
    }

    #[test]
    fn a_failed_shutdown_is_only_stuck_once_the_link_is_wanted() {
        let mut radio = Radio::default();
        radio.shut_down(false);
        // Asleep it does no harm, and is not tried again.
        assert_eq!(radio.turn(true), Turn::Wait);
        assert_eq!(radio.turn(false), Turn::Stuck);
    }
}
