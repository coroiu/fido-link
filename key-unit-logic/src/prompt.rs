//! The screen that asks the user to allow or deny a registration or sign-in,
//! drawn on the pixel grid like the menu.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::approval::Operation;

use crate::approval::{Ask, Name, APPROVAL_TIMEOUT};
use crate::input::Touch;
use crate::menu::{centred, SETTLE_TIME};
use crate::scene::{Frame, Ink};
use crate::ui::{Gesture, Gestures, TouchButton};

const ALLOW: TouchButton = TouchButton::new(4, 92, 66, 30, Ink::Ok, Ink::Bg);
const DENY: TouchButton = TouchButton::new(4, 132, 66, 22, Ink::Bad, Ink::Bg);
/// Characters of the site on a line, and lines of it.
const SITE_COLUMNS: usize = 18;
const SITE_LINES: usize = 6;

/// A question on screen.
pub(crate) struct Prompt {
    ask: Ask,
    since: Duration,
    /// Up long enough that what lands on it was meant for it.
    settled: bool,
    gestures: Gestures,
    /// A tap on a button, not yet taken.
    tapped: Option<bool>,
}

impl Prompt {
    /// The prompt for what is asked now, keeping the one on screen if that is
    /// the same question.
    pub(crate) fn follow(current: Option<Self>, ask: Option<Ask>, now: Duration) -> Option<Self> {
        let ask = ask?;
        let mut prompt = match current {
            Some(prompt) if prompt.ask.id == ask.id => prompt,
            _ => Self {
                ask,
                since: now,
                settled: false,
                gestures: Gestures::default(),
                tapped: None,
            },
        };
        prompt.settled = now.saturating_sub(prompt.since) >= SETTLE_TIME;
        Some(prompt)
    }

    pub(crate) fn ask(&self) -> &Ask {
        &self.ask
    }

    pub(crate) fn settled(&self) -> bool {
        self.settled
    }

    pub(crate) fn touch(&mut self, touch: Touch) {
        if matches!(touch, Touch::Down(_)) && !self.settled {
            // The whole contact does nothing.
            self.gestures.cancel();
            return;
        }
        if let Some(Gesture::Tap(at)) = self.gestures.feed(touch) {
            if ALLOW.hit(at) {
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
        };
        let top = 49 - 4 * lines.len() as i32;
        for (row, line) in (0..).zip(&lines) {
            centred(frame, line, top + 8 * row, ink, 1);
        }
        // Time left.
        let left = APPROVAL_TIMEOUT.saturating_sub(now.saturating_sub(self.since));
        let width = (left.as_millis() * 66 / APPROVAL_TIMEOUT.as_millis()) as i32;
        frame.rect(4, 80, width, 2, Ink::Metal);
        let pressed = self.gestures.pressed();
        ALLOW.draw(frame, "ALLOW", pressed);
        DENY.draw(frame, "DENY", pressed);
    }
}

/// A relying party ID as lines of the screen's font. What the font cannot show
/// becomes `?`, never a blank. Of one too long to fit, the end is kept: that is
/// where the domain is.
fn site_lines(id: &str) -> Vec<String> {
    let mut shown: Vec<char> = id
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase(),
            '.' | '-' | '_' | ':' | '/' | '@' | '+' => c,
            _ => '?',
        })
        .collect();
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

    #[test]
    fn taps_answer_the_question_shown_once_it_has_settled() {
        let mut prompt = Prompt::follow(None, Some(ask(1)), ms(0)).unwrap();
        assert_eq!(tap(&mut prompt, ALLOW_AT), None);
        let mut prompt = Prompt::follow(Some(prompt), Some(ask(1)), ms(400)).unwrap();
        assert_eq!(tap(&mut prompt, Point::new(111, 60)), None);
        assert_eq!(tap(&mut prompt, ALLOW_AT), Some((1, true)));
        assert_eq!(tap(&mut prompt, DENY_AT), Some((1, false)));
    }

    #[test]
    fn a_finger_down_across_two_questions_answers_neither() {
        let prompt = Prompt::follow(None, Some(ask(1)), ms(0));
        let mut prompt = Prompt::follow(prompt, Some(ask(1)), ms(400)).unwrap();
        prompt.touch(Touch::Down(ALLOW_AT));
        let mut prompt = Prompt::follow(Some(prompt), Some(ask(2)), ms(500)).unwrap();
        prompt.touch(Touch::Up(ALLOW_AT));
        assert_eq!(prompt.take_tap(), None);
        assert!(!prompt.settled());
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
}
