//! What the computer may ask through the dongle, and the question the key unit
//! asks before it does the rest:
//! `.planning/decisions/2026-12-31-companion-channel.md`, section 4. The codec
//! is [`bridge_core::companion`]; the control loop ([`crate::app`]) carries the
//! verdicts out.
//!
//! The computer is not trusted. A `WiFi` password goes into the store and
//! nowhere else: not onto the screen, into a log or back to the computer.

use core::time::Duration;

use bridge_core::companion::{Inbox, Request, Status, Wifi};
use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::geometry::{OriginDimensions, Point, Size};
use embedded_graphics::mono_font::ascii::FONT_6X10;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::text::{Baseline, Text};
use embedded_graphics::{Drawable, Pixel};

use crate::approval::APPROVAL_TIMEOUT;
use crate::input::Touch;
use crate::menu::{centred, HOLD_TIME};
use crate::scene::{Frame, Ink, HEIGHT, WIDTH};
use crate::settings::Settings;
use crate::ui::{Gesture, Gestures, TouchButton};

/// No further question for this long after a denial or a timeout.
pub const QUESTION_PAUSE: Duration = Duration::from_secs(30);
/// The free settings are written at most this often.
pub const STORE_PERIOD: Duration = Duration::from_secs(5);
/// Reports taken on one pass of the control loop, so that a computer that keeps
/// sending cannot hold it up.
pub(crate) const REPORTS_PER_PASS: usize = 4;

const HOLD: TouchButton = TouchButton::new(4, 100, 66, 22, Ink::Reply, Ink::Bg);
const DENY: TouchButton = TouchButton::new(4, 132, 66, 22, Ink::Dark, Ink::Text);
/// Characters of a network name on a line, in the larger font.
const NAME_COLUMNS: usize = 12;
const NAME_ADVANCE: i32 = 6;
const NAME_LINE: i32 = 11;

/// What a question asks to change. Copied from the request when it is asked:
/// what is shown is what is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    ApprovalOn,
    RangeLockOn,
    /// `Debug` leaves the password out.
    SetWifi(Wifi),
    ClearWifi,
}

/// What a request gets. Each operation has its tier here; one without a
/// variant of [`Request`] cannot be asked for at all.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// Free: what the key unit says about itself.
    Info,
    /// Free: use these settings.
    Use(Settings),
    /// Confirm: ask first.
    Ask(Change),
    /// Answer with this and do nothing.
    Answer(Status),
}

/// `settings` are in use, `saved` stored: they differ while a write is pending
/// or after one failed.
pub(crate) fn rule(request: Request, settings: Settings, saved: Settings, wifi_set: bool) -> Rule {
    let choice =
        |settings: Option<Settings>| settings.map_or(Rule::Answer(Status::BadRequest), Rule::Use);
    match request {
        Request::GetInfo => Rule::Info,
        Request::SetBrightness(percent) => choice(settings.with_brightness(percent)),
        Request::SetScreenOff(seconds) => choice(settings.with_screen_off(seconds)),
        // What is so already, and stays so, needs no question. One that could
        // not be stored is asked again, to write it.
        Request::ApprovalOn if settings.approval() && saved.approval() => Rule::Answer(Status::Ok),
        Request::ApprovalOn => Rule::Ask(Change::ApprovalOn),
        Request::RangeLockOn if settings.range_lock() && saved.range_lock() => {
            Rule::Answer(Status::Ok)
        }
        Request::RangeLockOn => Rule::Ask(Change::RangeLockOn),
        // Always asked, also for what is stored: anything else would tell the
        // computer whether it guessed the password.
        Request::SetWifi(wifi) => Rule::Ask(Change::SetWifi(wifi)),
        Request::ClearWifi if !wifi_set => Rule::Answer(Status::Ok),
        Request::ClearWifi => Rule::Ask(Change::ClearWifi),
        Request::ApprovalOff | Request::RangeLockOff => Rule::Answer(Status::NotAllowed),
    }
}

/// How a question ended by the user or by time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decided {
    Allowed,
    Denied,
    TimedOut,
}

/// A question on screen. `ALLOW` is held, not tapped, so that a reflex meant
/// for a sign-in cannot confirm it.
pub(crate) struct Question {
    pub(crate) id: u16,
    pub(crate) operation: u8,
    pub(crate) change: Change,
    /// The links lost before the one it was asked over.
    pub(crate) link_drops: u32,
    since: Duration,
    /// How long `HOLD` does nothing.
    arm: Duration,
    armed: bool,
    /// The finger now down landed while armed.
    landed_armed: bool,
    held_since: Option<Duration>,
    progress: u8,
    denied: bool,
    gestures: Gestures,
}

impl Question {
    pub(crate) fn new(
        id: u16,
        operation: u8,
        change: Change,
        link_drops: u32,
        arm: Duration,
        now: Duration,
    ) -> Self {
        Self {
            id,
            operation,
            change,
            link_drops,
            since: now,
            arm,
            armed: false,
            landed_armed: false,
            held_since: None,
            progress: 0,
            denied: false,
            gestures: Gestures::default(),
        }
    }

    /// `DENY` counts at once, `HOLD` only for a finger that landed on an armed
    /// question.
    pub(crate) fn touch(&mut self, touch: Touch) {
        if matches!(touch, Touch::Down(_)) {
            self.landed_armed = self.armed;
            self.release();
        }
        if let Some(Gesture::Tap(at)) = self.gestures.feed(touch) {
            self.denied |= DENY.hit(at);
        }
        if !self.holding() {
            self.release();
        }
    }

    pub(crate) fn touch_lost(&mut self) {
        self.gestures.cancel();
        self.release();
    }

    pub(crate) fn deny(&mut self) {
        self.denied = true;
    }

    fn holding(&self) -> bool {
        self.landed_armed && self.gestures.pressed().is_some_and(|at| HOLD.hit(at))
    }

    fn release(&mut self) {
        self.held_since = None;
        self.progress = 0;
    }

    /// Call on every pass.
    pub(crate) fn tick(&mut self, now: Duration) -> Option<Decided> {
        let age = now.saturating_sub(self.since);
        if self.denied {
            return Some(Decided::Denied);
        }
        if age >= APPROVAL_TIMEOUT {
            return Some(Decided::TimedOut);
        }
        self.armed = age >= self.arm;
        if !self.holding() {
            self.release();
            return None;
        }
        let held = now.saturating_sub(*self.held_since.get_or_insert(now));
        if held >= HOLD_TIME {
            return Some(Decided::Allowed);
        }
        self.progress = (held.as_millis() * 100 / HOLD_TIME.as_millis()) as u8;
        None
    }

    /// Covers the whole frame, and looks unlike the sign-in question.
    pub(crate) fn draw(&self, frame: &mut Frame, now: Duration) {
        frame.fill(Ink::Bg);
        frame.rect(0, 0, 74, 23, Ink::Reply);
        centred(frame, "COMPUTER ASKS", 3, Ink::Bg, 1);
        centred(frame, "CHANGE?", 10, Ink::Bg, 2);
        match &self.change {
            Change::ApprovalOn => {
                centred(frame, "TURN ON", 36, Ink::Text, 1);
                centred(frame, "APPROVAL", 48, Ink::Gold, 2);
            }
            Change::RangeLockOn => {
                centred(frame, "TURN ON", 36, Ink::Text, 1);
                centred(frame, "RANGE", 48, Ink::Gold, 2);
                centred(frame, "LOCK", 60, Ink::Gold, 2);
            }
            Change::SetWifi(wifi) => {
                centred(frame, "USE THIS WIFI", 27, Ink::Metal, 1);
                draw_name(frame, wifi.ssid(), 37);
                if wifi.password().is_empty() {
                    centred(frame, "NO PASSWORD", 74, Ink::Bad, 1);
                } else {
                    centred(frame, "WITH PASSWORD", 74, Ink::Metal, 1);
                }
            }
            Change::ClearWifi => {
                centred(frame, "FORGET THE", 36, Ink::Text, 1);
                centred(frame, "WIFI", 48, Ink::Gold, 2);
                centred(frame, "NETWORK", 62, Ink::Text, 1);
            }
        }
        // Time left.
        let left = APPROVAL_TIMEOUT.saturating_sub(now.saturating_sub(self.since));
        let width = (left.as_millis() * 66 / APPROVAL_TIMEOUT.as_millis()) as i32;
        frame.rect(4, 84, width, 2, Ink::Metal);
        // Held is shown by the bar. Dim until it counts.
        let hold = if self.armed {
            HOLD
        } else {
            TouchButton {
                fill: Ink::Dark,
                ink: Ink::Metal,
                ..HOLD
            }
        };
        hold.draw(frame, "HOLD 3 SEC", None);
        let held = 66 * i32::from(self.progress.min(100)) / 100;
        frame.rect(4, 94, held, 4, Ink::Flash);
        DENY.draw(frame, "DENY", self.gestures.pressed());
    }
}

/// The control loop's side of the channel.
#[derive(Default)]
pub(crate) struct Companion {
    pub(crate) inbox: Inbox,
    pub(crate) question: Option<Question>,
    /// No question before this.
    pub(crate) quiet_until: Duration,
    /// The links lost, as of the last pass.
    pub(crate) link_drops: u32,
}

/// Draws one-bit pixels in an ink.
struct Stencil<'a>(&'a mut Frame, Ink);

impl OriginDimensions for Stencil<'_> {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Stencil<'_> {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<BinaryColor>>,
    {
        for Pixel(at, color) in pixels {
            if color.is_on() {
                self.0.rect(at.x, at.y, 1, 1, self.1);
            }
        }
        Ok(())
    }
}

/// A network name exactly as it is: the screens' own font has capitals only, so
/// this one is a full ASCII font, and a space is marked so that one at either
/// end or a double one is seen.
fn draw_name(frame: &mut Frame, name: &str, top: i32) {
    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    // A name too short to wrap is centred.
    let columns = name.len().min(NAME_COLUMNS) as i32;
    let left = (WIDTH as i32 - columns * NAME_ADVANCE) / 2;
    // Printable ASCII: a byte is a character.
    for (i, byte) in name.bytes().enumerate() {
        let x = left + (i % NAME_COLUMNS) as i32 * NAME_ADVANCE;
        let y = top + (i / NAME_COLUMNS) as i32 * NAME_LINE;
        if byte == b' ' {
            frame.rect(x, y + 6, 1, 3, Ink::Reply);
            frame.rect(x + 4, y + 6, 1, 3, Ink::Reply);
            frame.rect(x, y + 8, 5, 1, Ink::Reply);
            continue;
        }
        let glyph = [byte];
        let glyph = core::str::from_utf8(&glyph).unwrap_or("?");
        let text = Text::with_baseline(glyph, Point::new(x, y), style, Baseline::Top);
        // Never fails.
        let _ = text.draw(&mut Stencil(frame, Ink::Text));
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    const HOLD_AT: Point = Point::new(111, 333);
    const DENY_AT: Point = Point::new(111, 430);

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn question(change: Change) -> Question {
        Question::new(1, 0x10, change, 0, ms(300), ms(0))
    }

    fn wifi(name: &str, password: &str) -> Change {
        Change::SetWifi(Wifi::new(name.as_bytes(), password.as_bytes()).unwrap())
    }

    fn drawn(question: &Question) -> Vec<Ink> {
        let mut frame = Frame::new();
        question.draw(&mut frame, ms(0));
        (0..HEIGHT).flat_map(|y| frame.row(y).to_vec()).collect()
    }

    #[test]
    fn every_operation_has_its_tier() {
        let on = Settings::default().with_range_lock_on();
        let off = Settings::default().toggle_approval();
        let network = Wifi::new(b"home", b"").unwrap();
        let no = Rule::Answer(Status::NotAllowed);
        assert_eq!(rule(Request::GetInfo, on, on, false), Rule::Info);
        assert!(matches!(
            rule(Request::SetBrightness(10), on, on, false),
            Rule::Use(_)
        ));
        assert!(matches!(
            rule(Request::SetScreenOff(300), on, on, false),
            Rule::Use(_)
        ));
        // Only the menu's choices.
        let bad = Rule::Answer(Status::BadRequest);
        assert_eq!(rule(Request::SetBrightness(11), on, on, false), bad);
        assert_eq!(rule(Request::SetScreenOff(0), on, on, false), bad);
        assert_eq!(rule(Request::SetScreenOff(3600), on, on, false), bad);
        assert_eq!(
            rule(Request::ApprovalOn, off, off, false),
            Rule::Ask(Change::ApprovalOn)
        );
        assert_eq!(
            rule(Request::RangeLockOn, off, off, false),
            Rule::Ask(Change::RangeLockOn)
        );
        assert_eq!(
            rule(Request::SetWifi(network), on, on, true),
            Rule::Ask(Change::SetWifi(network))
        );
        assert_eq!(
            rule(Request::ClearWifi, on, on, true),
            Rule::Ask(Change::ClearWifi)
        );
        // Off is for the menu alone, whatever is set now.
        for settings in [on, off] {
            assert_eq!(rule(Request::ApprovalOff, settings, settings, true), no);
            assert_eq!(rule(Request::RangeLockOff, settings, settings, true), no);
        }
        let done = Rule::Answer(Status::Ok);
        assert_eq!(rule(Request::ApprovalOn, on, on, false), done);
        assert_eq!(rule(Request::RangeLockOn, on, on, false), done);
        assert_eq!(rule(Request::ClearWifi, on, on, false), done);
        // On, but not stored as that: asked, so that it is written.
        assert_eq!(
            rule(Request::ApprovalOn, on, off, false),
            Rule::Ask(Change::ApprovalOn)
        );
        assert_eq!(
            rule(Request::RangeLockOn, on, off, false),
            Rule::Ask(Change::RangeLockOn)
        );
    }

    #[test]
    fn only_a_hold_of_three_seconds_allows() {
        let mut q = question(Change::ApprovalOn);
        // Before it is armed: however long.
        q.touch(Touch::Down(HOLD_AT));
        for at in (0..10_000).step_by(50) {
            assert_eq!(q.tick(ms(at)), None);
        }
        q.touch(Touch::Up(HOLD_AT));
        // A tap, and a hold let go too soon.
        q.touch(Touch::Down(HOLD_AT));
        assert_eq!(q.tick(ms(10_000)), None);
        assert_eq!(q.tick(ms(12_999)), None);
        q.touch(Touch::Up(HOLD_AT));
        q.touch(Touch::Down(HOLD_AT));
        assert_eq!(q.tick(ms(13_000)), None);
        assert_eq!(q.tick(ms(15_999)), None);
        assert_eq!(q.tick(ms(16_000)), Some(Decided::Allowed));
    }

    #[test]
    fn a_hold_that_strays_or_is_lost_starts_over() {
        for stray in [Some(DENY_AT), None] {
            let mut q = question(Change::ApprovalOn);
            q.tick(ms(400));
            q.touch(Touch::Down(HOLD_AT));
            q.tick(ms(500));
            match stray {
                Some(at) => q.touch(Touch::Move(at)),
                None => q.touch_lost(),
            }
            q.touch(Touch::Move(HOLD_AT));
            assert_eq!(q.tick(ms(5000)), None);
            assert_eq!(q.tick(ms(9000)), None);
        }
    }

    #[test]
    fn deny_counts_at_once_and_time_runs_out() {
        let mut q = question(Change::ApprovalOn);
        q.touch(Touch::Down(DENY_AT));
        q.touch(Touch::Up(DENY_AT));
        assert_eq!(q.tick(ms(0)), Some(Decided::Denied));
        let mut q = question(Change::ApprovalOn);
        q.tick(ms(400));
        // A hold that would end after the time is up does not count.
        q.touch(Touch::Down(HOLD_AT));
        assert_eq!(q.tick(ms(28_000)), None);
        assert_eq!(q.tick(ms(31_000)), Some(Decided::TimedOut));
    }

    #[test]
    fn the_password_is_neither_drawn_nor_printed() {
        let secret = wifi("home", "hunter2hunter2");
        let other = wifi("home", "a different one, longer");
        assert_eq!(drawn(&question(secret)), drawn(&question(other)));
        assert_ne!(drawn(&question(secret)), drawn(&question(wifi("home", ""))));
        let printed = alloc::format!("{secret:?} {:?}", Rule::Ask(secret));
        assert!(printed.contains("home") && !printed.contains("hunter2"));
    }

    #[test]
    fn every_name_looks_like_no_other() {
        let shown = |name: &str| drawn(&question(wifi(name, "")));
        let pictures: Vec<Vec<Ink>> = (b' '..=b'~')
            .map(|c| shown(core::str::from_utf8(&[b'a', c, b'a']).unwrap()))
            .collect();
        for (i, one) in pictures.iter().enumerate() {
            assert!(!pictures[..i].contains(one), "{}", (b' ' + i as u8) as char);
        }
        for (one, other) in [("home", "home "), ("home", " home"), ("a b", "a  b")] {
            assert_ne!(shown(one), shown(other), "{one:?} {other:?}");
        }
        let long = "abcdefghijklmnopqrstuvwxyz01234";
        assert_ne!(
            shown(&alloc::format!("{long}5")),
            shown(&alloc::format!("{long}6"))
        );
    }
}
