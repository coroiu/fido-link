//! When the reports of one burst passed each point: counts and times only.

/// A burst ends after this long without a report.
pub const IDLE_US: u64 = 500_000;

/// Where a report was seen.
#[derive(Clone, Copy, Debug)]
pub enum Point {
    /// Read from the computer.
    FromComputer,
    /// Queued as a notification.
    ToKey,
    /// Written by the key unit without response.
    FromKeyCommand,
    /// Written by the key unit with response.
    FromKeyRequest,
    /// Taken by the computer.
    ToComputer,
}

impl Point {
    pub const ALL: [Self; 5] = [
        Self::FromComputer,
        Self::ToKey,
        Self::FromKeyCommand,
        Self::FromKeyRequest,
        Self::ToComputer,
    ];
}

/// One point's reports. Times are from the start of the burst.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub count: u32,
    pub first_us: u64,
    pub last_us: u64,
    /// Longest time between two of them.
    pub gap_us: u64,
}

#[derive(Default)]
pub struct Timeline {
    start_us: u64,
    last_us: u64,
    seen: [Seen; Point::ALL.len()],
    busy: bool,
}

impl Timeline {
    pub const fn new() -> Self {
        const NONE: Seen = Seen {
            count: 0,
            first_us: 0,
            last_us: 0,
            gap_us: 0,
        };
        Self {
            start_us: 0,
            last_us: 0,
            seen: [NONE; Point::ALL.len()],
            busy: false,
        }
    }

    pub fn record(&mut self, point: Point, now_us: u64) {
        if !self.busy {
            *self = Self::new();
            self.busy = true;
            self.start_us = now_us;
        }
        self.last_us = now_us;
        let at = now_us.saturating_sub(self.start_us);
        let seen = &mut self.seen[point as usize];
        if seen.count == 0 {
            seen.first_us = at;
        } else {
            seen.gap_us = seen.gap_us.max(at.saturating_sub(seen.last_us));
        }
        seen.last_us = at;
        seen.count = seen.count.saturating_add(1);
    }

    /// The finished burst, once: indexed like [`Point::ALL`].
    pub fn take_if_idle(&mut self, now_us: u64) -> Option<[Seen; Point::ALL.len()]> {
        if !self.busy || now_us.saturating_sub(self.last_us) < IDLE_US {
            return None;
        }
        self.busy = false;
        Some(self.seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_reported_once_after_it_goes_quiet() {
        let mut timeline = Timeline::new();
        assert_eq!(timeline.take_if_idle(IDLE_US), None);
        timeline.record(Point::FromComputer, 1000);
        timeline.record(Point::ToKey, 1500);
        timeline.record(Point::ToKey, 1600);
        timeline.record(Point::ToKey, 2000);
        assert_eq!(timeline.take_if_idle(2000 + IDLE_US - 1), None);
        let seen = timeline.take_if_idle(2000 + IDLE_US).unwrap();
        assert_eq!(
            seen[Point::ToKey as usize],
            Seen {
                count: 3,
                first_us: 500,
                last_us: 1000,
                gap_us: 400
            }
        );
        assert_eq!(seen[Point::ToComputer as usize], Seen::default());
        assert_eq!(timeline.take_if_idle(u64::MAX), None);
        timeline.record(Point::ToComputer, 9_000_000);
        let seen = timeline.take_if_idle(u64::MAX).unwrap();
        assert_eq!(seen[Point::ToKey as usize].count, 0);
        assert_eq!(seen[Point::ToComputer as usize].first_us, 0);
    }
}
