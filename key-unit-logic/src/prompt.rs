//! The screen that asks the user to allow or deny a registration or sign-in,
//! drawn on the pixel grid like the menu.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::approval::Operation;

use crate::approval::{Ask, Name, APPROVAL_TIMEOUT};
use crate::icons::{Icon, SIZE as ICON_SIZE};
use crate::input::Touch;
use crate::menu::{centred, SETTLE_TIME};
use crate::scene::{Frame, Ink};
use crate::ui::{Gesture, Gestures, TouchButton};

const ALLOW: TouchButton = TouchButton::new(4, 92, 66, 30, Ink::Ok, Ink::Bg);
const DENY: TouchButton = TouchButton::new(4, 132, 66, 22, Ink::Bad, Ink::Bg);
/// How long a question that follows another ignores `ALLOW`: long enough to
/// see that it is not the one that was being answered.
pub(crate) const FOLLOW_ARM: Duration = Duration::from_secs(1);
/// A question this soon after the last one follows it.
pub(crate) const FOLLOWS: Duration = Duration::from_secs(10);
/// Characters of the site on a line, one fewer than fit so that a line that
/// goes on can be marked, and lines of it.
const SITE_COLUMNS: usize = 17;
const SITE_LINES: usize = 6;
/// Between the icon and the first line.
const ICON_GAP: i32 = 2;

/// A question on screen.
pub(crate) struct Prompt {
    ask: Ask,
    since: Duration,
    /// How long `ALLOW` does nothing.
    arm: Duration,
    /// `ALLOW` counts for a finger that lands now.
    armed: bool,
    /// The finger now down landed while armed.
    landed_armed: bool,
    gestures: Gestures,
    /// A tap on a button, not yet taken.
    tapped: Option<bool>,
}

impl Prompt {
    /// The prompt for what is asked now, keeping the one on screen if that is
    /// the same question. `last` is when a question was last on screen.
    pub(crate) fn follow(
        current: Option<Self>,
        ask: Option<Ask>,
        last: Option<Duration>,
        now: Duration,
    ) -> Option<Self> {
        let ask = ask?;
        let mut prompt = match current {
            Some(prompt) if prompt.ask.id == ask.id => prompt,
            _ => Self {
                ask,
                since: now,
                arm: if last.is_some_and(|at| now.saturating_sub(at) < FOLLOWS) {
                    FOLLOW_ARM
                } else {
                    SETTLE_TIME
                },
                armed: false,
                landed_armed: false,
                gestures: Gestures::default(),
                tapped: None,
            },
        };
        prompt.armed = now.saturating_sub(prompt.since) >= prompt.arm;
        Some(prompt)
    }

    pub(crate) fn ask(&self) -> &Ask {
        &self.ask
    }

    /// `DENY` counts at once; `ALLOW` only for a finger that landed on an
    /// armed question.
    pub(crate) fn touch(&mut self, touch: Touch) {
        if matches!(touch, Touch::Down(_)) {
            self.landed_armed = self.armed;
        }
        if let Some(Gesture::Tap(at)) = self.gestures.feed(touch) {
            if ALLOW.hit(at) && self.landed_armed {
                self.tapped = Some(true);
            } else if DENY.hit(at) {
                self.tapped = Some(false);
            }
        }
    }

    pub(crate) fn touch_lost(&mut self) {
        self.gestures.cancel();
    }

    /// The question and the answer of a tap since the last call.
    pub(crate) fn take_tap(&mut self) -> Option<(u32, bool)> {
        self.tapped.take().map(|allow| (self.ask.id, allow))
    }

    /// Covers the whole frame.
    pub(crate) fn draw(&self, frame: &mut Frame, now: Duration) {
        frame.fill(Ink::Bg);
        frame.rect(0, 0, 74, 20, Ink::Ground);
        let title = match self.ask.operation {
            Operation::Register => "REGISTER?",
            Operation::SignIn => "SIGN IN?",
            Operation::Reset => "RESET?",
        };
        centred(frame, title, 5, Ink::Gold, 2);
        let (lines, ink) = match &self.ask.site {
            Name::Domain(id) => (site_lines(id), Ink::Text),
            Name::Hash([a, b, c, d]) => (
                Vec::from([
                    String::from("SITE NOT NAMED"),
                    String::from("(U2F)"),
                    format!("ID {a:02X}{b:02X}{c:02X}{d:02X}"),
                ]),
                Ink::Reply,
            ),
            Name::Key => (
                Vec::from([String::from("ERASES ALL"), String::from("PASSKEYS")]),
                Ink::Bad,
            ),
        };
        // The site's icon above its lines, the two centred between the title
        // and the time bar. A reset is not about a site.
        let icon = Icon::of_name(&self.ask.site);
        let tile = icon.map_or(0, |_| ICON_SIZE + ICON_GAP);
        let text = 8 * lines.len() as i32 - 3;
        let above = 52 - (tile + text) / 2;
        if let Some(icon) = icon {
            icon.draw(frame, 37 - ICON_SIZE / 2, above);
        }
        let top = above + tile;
        // Only a site's name wraps.
        let wraps = matches!(self.ask.site, Name::Domain(_));
        for (row, line) in (0..).zip(&lines) {
            let y = top + 8 * row;
            if wraps && row + 1 < lines.len() as i32 {
                frame.text_at(line, 2, y, ink, 1);
                frame.text_at(">", 2 + SITE_COLUMNS as i32 * 4, y, Ink::Gold, 1);
            } else {
                centred(frame, line, y, ink, 1);
            }
        }
        // Time left.
        let left = APPROVAL_TIMEOUT.saturating_sub(now.saturating_sub(self.since));
        let width = (left.as_millis() * 66 / APPROVAL_TIMEOUT.as_millis()) as i32;
        frame.rect(4, 85, width, 2, Ink::Metal);
        let pressed = self.gestures.pressed();
        // Dim until it counts.
        let allow = if self.armed {
            ALLOW
        } else {
            TouchButton {
                fill: Ink::Dark,
                ink: Ink::Metal,
                ..ALLOW
            }
        };
        allow.draw(frame, "ALLOW", pressed);
        DENY.draw(frame, "DENY", pressed);
    }
}

/// A character of a relying party ID as the screen's font shows it.
pub(crate) fn shown_char(c: char) -> char {
    match c {
        c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase(),
        '.' | '-' | '_' | ':' | '/' | '@' | '+' => c,
        _ => '?',
    }
}

/// A relying party ID as lines of the screen's font. What the font cannot show
/// becomes `?`, never a blank. Of one too long to fit, the end is kept: that is
/// where the domain is.
fn site_lines(id: &str) -> Vec<String> {
    let mut shown: Vec<char> = id.chars().map(shown_char).collect();
    let room = SITE_COLUMNS * SITE_LINES;
    if shown.len() > room {
        shown.drain(..shown.len() - room + 3);
        shown.splice(0..0, ['.'; 3]);
    }
    shown
        .chunks(SITE_COLUMNS)
        .map(|line| line.iter().collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use embedded_graphics::geometry::Point;

    use super::*;

    const ALLOW_AT: Point = Point::new(111, 320);
    const DENY_AT: Point = Point::new(111, 430);

    fn ask(id: u32) -> Ask {
        Ask {
            id,
            operation: Operation::SignIn,
            site: Name::Domain("webauthn.io".into()),
        }
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn tap(prompt: &mut Prompt, at: Point) -> Option<(u32, bool)> {
        prompt.touch(Touch::Down(at));
        prompt.touch(Touch::Up(at));
        prompt.take_tap()
    }

    fn follow(prompt: Option<Prompt>, id: u32, last: Option<u64>, now: u64) -> Prompt {
        Prompt::follow(prompt, Some(ask(id)), last.map(ms), ms(now)).unwrap()
    }

    #[test]
    fn allow_waits_and_deny_does_not() {
        let mut prompt = follow(None, 1, None, 0);
        assert_eq!(tap(&mut prompt, ALLOW_AT), None);
        assert_eq!(tap(&mut prompt, DENY_AT), Some((1, false)));
        let mut prompt = follow(Some(prompt), 1, Some(0), 300);
        assert_eq!(tap(&mut prompt, Point::new(111, 60)), None);
        assert_eq!(tap(&mut prompt, ALLOW_AT), Some((1, true)));
    }

    #[test]
    fn a_question_that_follows_another_arms_later() {
        for (id, last) in [(2, 500), (3, 100)] {
            let mut prompt = follow(None, id, Some(last), 500);
            prompt = follow(Some(prompt), id, Some(1499), 1499);
            assert_eq!(tap(&mut prompt, ALLOW_AT), None);
            // Landed too early, lifted after.
            prompt.touch(Touch::Down(ALLOW_AT));
            prompt = follow(Some(prompt), id, Some(1500), 1500);
            prompt.touch(Touch::Up(ALLOW_AT));
            assert_eq!(prompt.take_tap(), None);
            assert_eq!(tap(&mut prompt, ALLOW_AT), Some((id, true)));
        }
        // Long after the last one, it is a first question again.
        let prompt = follow(None, 4, Some(0), 10_000);
        let mut prompt = follow(Some(prompt), 4, Some(10_000), 10_300);
        assert_eq!(tap(&mut prompt, ALLOW_AT), Some((4, true)));
    }

    #[test]
    fn a_finger_down_across_two_questions_answers_neither() {
        let prompt = follow(None, 1, None, 0);
        let mut prompt = follow(Some(prompt), 1, Some(0), 400);
        prompt.touch(Touch::Down(ALLOW_AT));
        let mut prompt = follow(Some(prompt), 2, Some(400), 500);
        prompt.touch(Touch::Up(ALLOW_AT));
        assert_eq!(prompt.take_tap(), None);
    }

    #[test]
    fn a_long_site_keeps_its_end_and_nothing_shows_blank() {
        assert_eq!(site_lines("webauthn.io"), ["WEBAUTHN.IO"]);
        assert_eq!(site_lines("a b\u{e9}.io"), ["A?B?.IO"]);
        let long = format!("{}.evil.example", "login.paypal.com.".repeat(20));
        let lines = site_lines(&long);
        assert_eq!(lines.len(), SITE_LINES);
        assert!(lines[0].starts_with("..."));
        assert!(lines.concat().ends_with(".EVIL.EXAMPLE"));
    }

    #[test]
    fn the_longest_site_and_its_icon_fit_between_title_and_time_bar() {
        let question = Ask {
            site: Name::Domain("a".repeat(SITE_COLUMNS * SITE_LINES)),
            ..ask(1)
        };
        let prompt = Prompt::follow(None, Some(question), None, ms(0)).unwrap();
        let mut frame = Frame::new();
        prompt.draw(&mut frame, ms(0));
        let blank = |y: usize| frame.row(y).iter().all(|&ink| ink == Ink::Bg);
        assert!((20..23).chain(82..85).all(blank));
        assert!(!blank(23) && !blank(81));
    }

    #[test]
    fn only_a_line_that_goes_on_is_marked() {
        let marked = |site: &str| {
            let question = Ask {
                site: Name::Domain(site.into()),
                ..ask(1)
            };
            let prompt = Prompt::follow(None, Some(question), None, ms(0)).unwrap();
            let mut frame = Frame::new();
            prompt.draw(&mut frame, ms(0));
            // The marker's column, between the title and the time bar.
            (20..84)
                .filter(|&y| frame.row(y)[70..73].contains(&Ink::Gold))
                .count()
        };
        assert_eq!(marked("webauthn.io"), 0);
        assert_eq!(marked("abcdefghijklmnopq"), 0);
        assert!(marked("abcdefghijklmnopqr") > 0);
    }
}
