//! Whether the dongle is near enough for its requests to be relayed, from the
//! link's signal. The menu's range lock acts on it; it is off by default, as
//! the thresholds are not calibrated (`key-unit/README.md`, bring-up).
//!
//! It fails closed. Out of range until a reading says otherwise: at boot, and
//! after every loss of the link, which counts as out of range at once. A link
//! that is up but gives no reading counts as a weak one. Weak readings have to
//! last for [`LEAVE_AFTER`], so that one bad sample does not end a question.
//!
//! The firmware measures once a second, in the task that receives the dongle's
//! reports. The control loop decides from that, so a decision trails a reading
//! by one pass, and by a few seconds while the loop is switching 5V on.

use core::time::Duration;

use crate::diagnostics::Link;

/// A reading this strong, in dBm, brings the dongle into range.
pub const ENTER_DBM: i8 = -72;
/// Readings weaker than this take it out of range. Between the two, nothing
/// changes.
pub const LEAVE_DBM: i8 = -80;
/// How long readings have to be weak, or missing.
pub const LEAVE_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub struct Range {
    near: bool,
    weak_since: Option<Duration>,
    /// Links lost before the one being judged.
    link_drops: u32,
}

impl Range {
    /// Call before [`update`](Self::update) with the number of links lost so
    /// far, read before the signal. True if one has gone since the last call,
    /// seen as [`Link::Down`] or not: what was measured on it no longer counts.
    pub fn lost(&mut self, link_drops: u32) -> bool {
        let lost = link_drops != self.link_drops;
        if lost {
            *self = Self {
                link_drops,
                ..Self::default()
            };
        }
        lost
    }

    /// Call on every pass. Returns whether the dongle is in range.
    pub fn update(&mut self, link: Link, now: Duration) -> bool {
        match link {
            Link::Down { .. } => {
                self.near = false;
                self.weak_since = None;
            }
            Link::Up { rssi: Some(dbm) } if dbm >= ENTER_DBM => {
                self.near = true;
                self.weak_since = None;
            }
            Link::Up { rssi: Some(dbm) } if dbm >= LEAVE_DBM => self.weak_since = None,
            Link::Up { .. } => {
                let since = *self.weak_since.get_or_insert(now);
                if now.saturating_sub(since) >= LEAVE_AFTER {
                    self.near = false;
                }
            }
        }
        self.near
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn up(dbm: i8) -> Link {
        Link::Up { rssi: Some(dbm) }
    }

    const NO_READING: Link = Link::Up { rssi: None };

    #[test]
    fn starts_out_of_range_and_enters_only_on_a_strong_reading() {
        let mut range = Range::default();
        assert!(!range.update(NO_READING, s(0)));
        assert!(!range.update(up(ENTER_DBM - 1), s(1)));
        assert!(range.update(up(ENTER_DBM), s(2)));
    }

    #[test]
    fn has_hysteresis() {
        let mut range = Range::default();
        range.update(up(-50), s(0));
        for at in 1..20 {
            assert!(range.update(up(LEAVE_DBM), s(at)));
        }
        range.update(up(LEAVE_DBM - 1), s(20));
        assert!(!range.update(up(LEAVE_DBM - 1), s(23)));
        assert!(!range.update(up(ENTER_DBM - 1), s(24)));
        assert!(range.update(up(ENTER_DBM), s(25)));
    }

    #[test]
    fn weak_or_missing_readings_have_to_last() {
        for weak in [up(-100), NO_READING] {
            let mut range = Range::default();
            range.update(up(-50), s(0));
            assert!(range.update(weak, s(10)));
            assert!(range.update(weak, s(12)));
            // A reading in between starts the time over.
            assert!(range.update(up(LEAVE_DBM), s(12)));
            assert!(range.update(weak, s(13)));
            assert!(range.update(weak, s(15)));
            assert!(!range.update(weak, s(16)));
        }
    }

    #[test]
    fn a_lost_link_is_out_of_range_at_once() {
        let mut range = Range::default();
        range.update(up(-50), s(0));
        assert!(!range.update(Link::Down { fault: None }, s(1)));
        // And has to prove itself again.
        assert!(!range.update(up(LEAVE_DBM), s(2)));
    }

    #[test]
    fn a_link_lost_unseen_has_to_be_proved_again() {
        let mut range = Range::default();
        assert!(!range.lost(0));
        range.update(up(-50), s(0));
        assert!(range.lost(1));
        assert!(!range.lost(1));
        assert!(!range.update(up(LEAVE_DBM), s(5)));
        assert!(range.update(up(ENTER_DBM), s(6)));
    }
}
