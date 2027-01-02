//! The screen that shows a registration or sign-in while the YubiKey waits for
//! the touch that allows it, with `DENY`. Drawn on the pixel grid like the menu.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::approval::Operation;

use crate::approval::{Ask, Name, APPROVAL_TIMEOUT};
use crate::icons::{Icon, SIZE as ICON_SIZE};
use crate::input::Touch;
use crate::menu::centred;
use crate::scene::{Frame, Ink};
use crate::ui::{Gesture, Gestures, TouchButton};

const DENY: TouchButton = TouchButton::new(4, 132, 66, 22, Ink::Bad, Ink::Bg);
/// How long a confirmation of the computer's that follows a question ignores a
/// hold: long enough to see that it is not what was being answered.
pub(crate) const FOLLOW_ARM: Duration = Duration::from_secs(1);
/// A confirmation this soon after a question follows it.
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
    gestures: Gestures,
    /// A tap on `DENY`, not yet taken.
    denied: bool,
}

impl Prompt {
    /// The prompt for what is asked now, keeping the one on screen if that is
    /// the same question.
    pub(crate) fn follow(current: Option<Self>, ask: Option<Ask>, now: Duration) -> Option<Self> {
        let ask = ask?;
        Some(match current {
            Some(prompt) if prompt.ask.id == ask.id => prompt,
            _ => Self {
                ask,
                since: now,
                gestures: Gestures::default(),
                denied: false,
            },
        })
    }

    pub(crate) fn ask(&self) -> &Ask {
        &self.ask
    }

    /// `DENY` counts at once, for a finger that landed on this question.
    pub(crate) fn touch(&mut self, touch: Touch) {
        if let Some(Gesture::Tap(at)) = self.gestures.feed(touch) {
            self.denied |= DENY.hit(at);
        }
    }

    pub(crate) fn touch_lost(&mut self) {
        self.gestures.cancel();
    }

    /// The question, if `DENY` was tapped since the last call.
    pub(crate) fn take_deny(&mut self) -> Option<u32> {
        core::mem::take(&mut self.denied).then_some(self.ask.id)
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
        centred(frame, title, 8, Ink::Gold, 2);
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
        // Allowing is not done here.
        centred(frame, "TOUCH YOUR KEY", 100, Ink::Ok, 1);
        centred(frame, "TO ALLOW", 108, Ink::Ok, 1);
        DENY.draw(frame, "DENY", self.gestures.pressed());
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

    fn tap(prompt: &mut Prompt, at: Point) -> Option<u32> {
        prompt.touch(Touch::Down(at));
        prompt.touch(Touch::Up(at));
        prompt.take_deny()
    }

    fn follow(prompt: Option<Prompt>, id: u32) -> Prompt {
        Prompt::follow(prompt, Some(ask(id)), ms(0)).unwrap()
    }

    #[test]
    fn only_deny_is_there_to_tap() {
        let mut prompt = follow(None, 1);
        // Where ALLOW used to be, and the site.
        assert_eq!(tap(&mut prompt, Point::new(111, 320)), None);
        assert_eq!(tap(&mut prompt, Point::new(111, 60)), None);
        assert_eq!(tap(&mut prompt, DENY_AT), Some(1));
        assert_eq!(prompt.take_deny(), None);
    }

    #[test]
    fn a_finger_down_across_two_questions_denies_neither() {
        let mut prompt = follow(None, 1);
        prompt.touch(Touch::Down(DENY_AT));
        let mut prompt = follow(Some(prompt), 2);
        prompt.touch(Touch::Up(DENY_AT));
        assert_eq!(prompt.take_deny(), None);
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
        let prompt = Prompt::follow(None, Some(question), ms(0)).unwrap();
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
            let prompt = Prompt::follow(None, Some(question), ms(0)).unwrap();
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
