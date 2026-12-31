//! When the 5V output should be switched off again.
//!
//! 5V is never left on without a device: it goes off if nothing enumerates in
//! time and as soon as the device disappears, so the port is unpowered before
//! a cable to a computer can be plugged in.
//!
//! A forgotten one goes off too, after [`IDLE_LIMIT`] without use. What counts
//! as use is the control loop's to say.

use core::time::Duration;

pub const ENUMERATION_TIMEOUT: Duration = Duration::from_secs(30);

/// How long 5V stays on with nothing using it.
pub const IDLE_LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Off,
    /// 5V on since the given time, nothing enumerated yet.
    Waiting {
        since: Duration,
    },
    Attached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    PoweredOn,
    PoweredOff,
    DeviceAttached,
    DeviceGone,
    Tick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffReason {
    NoDevice,
    DeviceGone,
}

/// Returns the next state and, if 5V must now be switched off, why.
pub fn step(state: State, event: Event, now: Duration) -> (State, Option<OffReason>) {
    match (state, event) {
        (_, Event::PoweredOn) => (State::Waiting { since: now }, None),
        (_, Event::PoweredOff) => (State::Off, None),
        (State::Waiting { .. }, Event::DeviceAttached) => (State::Attached, None),
        // Also while waiting: the host can lose a device it failed to describe.
        (State::Waiting { .. } | State::Attached, Event::DeviceGone) => {
            (State::Off, Some(OffReason::DeviceGone))
        }
        (State::Waiting { since }, _) if now.saturating_sub(since) >= ENUMERATION_TIMEOUT => {
            (State::Off, Some(OffReason::NoDevice))
        }
        (state, _) => (state, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn switches_off_when_nothing_enumerates() {
        let (state, _) = step(State::Off, Event::PoweredOn, s(5));
        assert_eq!(step(state, Event::Tick, s(34)), (state, None));
        assert_eq!(
            step(state, Event::Tick, s(35)),
            (State::Off, Some(OffReason::NoDevice))
        );
    }

    #[test]
    fn an_attached_device_stops_the_timeout() {
        let waiting = State::Waiting { since: s(0) };
        let (state, _) = step(waiting, Event::DeviceAttached, s(1));
        assert_eq!(step(state, Event::Tick, s(999)), (State::Attached, None));
    }

    #[test]
    fn switches_off_when_the_device_goes() {
        for state in [State::Attached, State::Waiting { since: s(0) }] {
            assert_eq!(
                step(state, Event::DeviceGone, s(1)),
                (State::Off, Some(OffReason::DeviceGone))
            );
        }
    }

    #[test]
    fn late_device_events_while_off_are_ignored() {
        for event in [Event::DeviceAttached, Event::DeviceGone, Event::Tick] {
            assert_eq!(step(State::Off, event, s(99)), (State::Off, None));
        }
    }
}
