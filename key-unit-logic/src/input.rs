//! What the user does to the key unit: the side button, BOOT and the
//! touchscreen.

use core::time::Duration;

use embedded_graphics::geometry::Point;

/// The buttons, in the order [`crate::app::Platform::buttons`]
/// reports them. Buttons are polled levels, not events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// One end of the side rocker, GPIO12. The two ends are too close to be
    /// pressed apart, so they are one button: [`SideButton`].
    Power = 0,
    /// The other end, GPIO16.
    Demo = 1,
    /// GPIO0. Only a strapping pin while the chip is being reset.
    Boot = 2,
}

/// One finger on the screen, in panel pixels (222x480, origin top left). A
/// contact is `Down`, any number of `Move`s, then `Up`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down(Point),
    Move(Point),
    Up(Point),
}

/// How long both ends have to be let go before a press counts again.
pub const SIDE_RELEASE: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, Copy, Default)]
enum Side {
    /// Not looked at yet: a button held through boot is not a press.
    #[default]
    Unknown,
    Down,
    /// Let go since then.
    Releasing(Duration),
    Up,
}

/// The side rocker as one button, from the two signals: whichever ends fire,
/// and however far apart, one press is one click.
#[derive(Debug, Default)]
pub struct SideButton(Side);

impl SideButton {
    /// `pressed`: either end is down. True on the pass where a press starts.
    pub fn update(&mut self, pressed: bool, now: Duration) -> bool {
        // A slow pass may see the release only once, long enough ago.
        let released = match self.0 {
            Side::Up => true,
            Side::Releasing(since) => now.saturating_sub(since) >= SIDE_RELEASE,
            Side::Unknown | Side::Down => false,
        };
        let clicked = pressed && released;
        self.0 = match self.0 {
            _ if pressed => Side::Down,
            Side::Unknown | Side::Up => Side::Up,
            Side::Down => Side::Releasing(now),
            Side::Releasing(since) if now.saturating_sub(since) >= SIDE_RELEASE => Side::Up,
            releasing => releasing,
        };
        clicked
    }

    /// Whatever is down now has had its say.
    pub fn consume(&mut self) {
        self.0 = Side::Down;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clicks in `levels`, one every 50 ms.
    fn clicks(levels: &[bool]) -> usize {
        let mut side = SideButton::default();
        (0..)
            .zip(levels)
            .filter(|&(i, &down)| side.update(down, Duration::from_millis(50 * i)))
            .count()
    }

    #[test]
    fn a_press_is_one_click_however_the_ends_follow_each_other() {
        const F: bool = false;
        const T: bool = true;
        assert_eq!(clicks(&[F, T, T, T, F, F, F]), 1);
        // One end lets go just before the other takes over.
        assert_eq!(clicks(&[F, T, F, T, F, F, F]), 1);
        assert_eq!(clicks(&[F, T, F, F, F, T]), 2);
        // Held through boot.
        assert_eq!(clicks(&[T, T, F, F, F, T]), 1);
    }

    #[test]
    fn a_release_seen_once_by_a_slow_pass_counts() {
        let mut side = SideButton::default();
        let mut at = |ms, down| side.update(down, Duration::from_millis(ms));
        assert!(!at(0, false));
        assert!(at(200, true));
        assert!(!at(400, false));
        assert!(at(600, true));
    }

    #[test]
    fn a_consumed_press_has_to_be_let_go() {
        let mut side = SideButton::default();
        side.consume();
        assert!(!side.update(true, Duration::ZERO));
        assert!(!side.update(false, Duration::from_millis(50)));
        assert!(!side.update(false, Duration::from_millis(130)));
        assert!(side.update(true, Duration::from_millis(180)));
    }
}
