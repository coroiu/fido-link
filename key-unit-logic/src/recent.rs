//! The last few things the firmware did or that went wrong, for the diagnostics
//! log screen. Only fixed texts of our own, never anything that came from
//! outside, and kept in RAM only.

use alloc::collections::VecDeque;
use core::time::Duration;

/// What the screen has room for.
pub const CAPACITY: usize = 7;
/// Errors that come back within this many lines move up, so that two that take
/// turns on every retry do not push everything else out.
const REPEATS: usize = 3;

/// The newest lines, newest first, each with when it last happened since boot.
/// A line is at most 18 characters.
#[derive(Debug, Default)]
pub struct Recent {
    lines: VecDeque<(&'static str, Duration)>,
}

impl Recent {
    /// Something that happened. Only an immediate repeat shares a line.
    pub fn note(&mut self, line: &'static str, now: Duration) {
        self.add(line, now, 1);
    }

    /// Something that went wrong.
    pub fn fail(&mut self, line: &'static str, now: Duration) {
        self.add(line, now, REPEATS);
    }

    fn add(&mut self, line: &'static str, now: Duration, within: usize) {
        let repeat = self
            .lines
            .iter()
            .take(within)
            .position(|&(old, _)| old == line);
        if let Some(at) = repeat {
            self.lines.remove(at);
        }
        self.lines.truncate(CAPACITY - 1);
        self.lines.push_front((line, now));
    }

    pub fn lines(&self) -> impl Iterator<Item = (&'static str, Duration)> + '_ {
        self.lines.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn lines(recent: &Recent) -> Vec<&'static str> {
        recent.lines().map(|(line, _)| line).collect()
    }

    #[test]
    fn keeps_the_newest_first_up_to_its_size() {
        let mut recent = Recent::default();
        for line in ["0", "1", "2", "3", "4", "5", "6", "7"] {
            recent.note(line, Duration::ZERO);
        }
        assert_eq!(lines(&recent), ["7", "6", "5", "4", "3", "2", "1"]);
    }

    #[test]
    fn an_event_repeats_only_at_once() {
        let mut recent = Recent::default();
        recent.note("5V ON", Duration::from_secs(1));
        recent.note("5V ON", Duration::from_secs(2));
        recent.note("5V OFF", Duration::from_secs(3));
        recent.note("5V ON", Duration::from_secs(4));
        assert_eq!(lines(&recent), ["5V ON", "5V OFF", "5V ON"]);
        assert_eq!(recent.lines().last().unwrap().1, Duration::from_secs(2));
    }

    #[test]
    fn errors_that_take_turns_do_not_pile_up() {
        let mut recent = Recent::default();
        recent.note("STARTED", Duration::ZERO);
        for _ in 0..10 {
            recent.fail("PMU SETUP FAILED", Duration::ZERO);
            recent.fail("5V NOT CONFIRMED", Duration::ZERO);
        }
        assert_eq!(
            lines(&recent),
            ["5V NOT CONFIRMED", "PMU SETUP FAILED", "STARTED"]
        );
    }
}
