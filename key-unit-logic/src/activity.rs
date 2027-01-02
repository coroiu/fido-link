//! What became of the recent requests the user was, or would have been, asked
//! about. Sites are browsing history: it is kept in RAM only, so a restart
//! clears it, holds [`CAPACITY`] entries, and is never logged. No payloads, user
//! names or credential ids come anywhere near it.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use core::time::Duration;

use bridge_core::approval::Operation;

use crate::approval::Name;

/// Entries kept; a new one pushes the oldest out.
pub const CAPACITY: usize = 16;
/// Characters of a site kept: its end, where the domain is.
pub const SITE_KEPT: usize = 64;

/// How a request ended. Only [`Succeeded`](Self::Succeeded) and
/// [`Withheld`](Self::Withheld) say that the YubiKey was touched; nothing else
/// says whether it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The YubiKey answered with success.
    Succeeded,
    /// The YubiKey answered with an error.
    Failed,
    Denied,
    /// Nobody answered in time.
    TimedOut,
    /// Turned down without the user: asked just after a denial or a timeout,
    /// the dongle went out of range, or approval was switched.
    Refused,
    /// It went away unanswered: the computer gave up, or the link or the
    /// YubiKey was lost.
    Cancelled,
    /// Denied, timed out, refused or given up here, but too late: the YubiKey
    /// had already done it. The computer did not get the answer.
    Withheld,
}

/// One ended request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub operation: Operation,
    pub site: Name,
    pub outcome: Outcome,
}

impl Event {
    pub fn new(operation: Operation, mut site: Name, outcome: Outcome) -> Self {
        if let Name::Domain(id) = &mut site {
            if let Some((at, _)) = id.char_indices().rev().nth(SITE_KEPT - 1) {
                // A new string: the long one's room is given back.
                *id = String::from(&id[at..]);
            }
        }
        Self {
            operation,
            site,
            outcome,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub event: Event,
    /// Since boot.
    pub at: Duration,
}

/// The newest entries, newest first.
#[derive(Debug, Default)]
pub struct Log {
    entries: VecDeque<Entry>,
}

impl Log {
    pub fn record(&mut self, event: Event, now: Duration) {
        // A computer that retries is refused over and over: one entry, so that
        // it does not push the rest out.
        if let Some(newest) = self.entries.front_mut() {
            if event.outcome == Outcome::Refused && newest.event == event {
                newest.at = now;
                return;
            }
        }
        self.entries.truncate(CAPACITY - 1);
        self.entries.push_front(Entry { event, at: now });
    }

    pub fn entries(&self) -> impl ExactSizeIterator<Item = &Entry> {
        self.entries.iter()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// How long ago, in one unit, rounded down.
pub fn age(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (count, unit) = match seconds {
        0..60 => (seconds, 'S'),
        60..3600 => (seconds / 60, 'M'),
        3600..86_400 => (seconds / 3600, 'H'),
        _ => (seconds / 86_400, 'D'),
    };
    format!("{count}{unit} AGO")
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec::Vec;

    use super::*;

    fn event(site: &str, outcome: Outcome) -> Event {
        Event::new(Operation::SignIn, Name::Domain(site.into()), outcome)
    }

    fn sites(log: &Log) -> Vec<String> {
        log.entries()
            .map(|e| match &e.event.site {
                Name::Domain(id) => id.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn keeps_the_newest_first_up_to_its_size() {
        let mut log = Log::default();
        for i in 0..CAPACITY + 3 {
            log.record(event(&i.to_string(), Outcome::Succeeded), Duration::ZERO);
        }
        let sites = sites(&log);
        assert_eq!(sites.len(), CAPACITY);
        assert_eq!(sites.first().map(String::as_str), Some("18"));
        assert_eq!(sites.last().map(String::as_str), Some("3"));
        log.clear();
        assert_eq!(log.entries().len(), 0);
    }

    #[test]
    fn only_repeated_refusals_share_an_entry() {
        let mut log = Log::default();
        let at = Duration::from_secs;
        log.record(event("a.io", Outcome::Denied), at(1));
        for second in 2..50 {
            log.record(event("a.io", Outcome::Refused), at(second));
        }
        assert_eq!(log.entries().len(), 2);
        assert_eq!(log.entries().next().map(|e| e.at), Some(at(49)));
        log.record(event("b.io", Outcome::Refused), at(50));
        log.record(event("b.io", Outcome::Succeeded), at(51));
        log.record(event("b.io", Outcome::Succeeded), at(52));
        assert_eq!(log.entries().len(), 5);
    }

    #[test]
    fn a_long_site_keeps_its_end() {
        let long = format!("{}.\u{e9}vil.example", "a".repeat(5000));
        let Name::Domain(kept) = event(&long, Outcome::Succeeded).site else {
            panic!("not a domain");
        };
        assert_eq!(kept.chars().count(), SITE_KEPT);
        assert!(long.ends_with(&kept));
        assert!(kept.capacity() <= 2 * SITE_KEPT);
        assert_eq!(
            event("a.io", Outcome::Succeeded).site,
            Name::Domain("a.io".into())
        );
    }

    #[test]
    fn ages_in_one_unit() {
        for (seconds, text) in [
            (0, "0S AGO"),
            (59, "59S AGO"),
            (60, "1M AGO"),
            (3599, "59M AGO"),
            (3600, "1H AGO"),
            (86_399, "23H AGO"),
            (200_000, "2D AGO"),
        ] {
            assert_eq!(age(Duration::from_secs(seconds)), text);
        }
    }
}
