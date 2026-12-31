//! A small touch toolkit on the pixel grid: gestures, buttons, a scrollable
//! list and a screen stack.
//!
//! Widgets are placed in grid pixels ([`crate::scene`]) and touched in panel
//! pixels, as [`Touch`] reports them.

use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::geometry::{Point, Size};
use embedded_graphics::primitives::Rectangle;

use crate::icons::{Icon, SIZE as ICON_SIZE};
use crate::input::Touch;
use crate::scene::{Frame, Ink, SCALE, WIDTH};

/// How far a finger may stray, in panel pixels on either axis, and still tap.
pub const TAP_SLOP: i32 = 12;

/// List rows, in grid pixels.
const ROW_HEIGHT: i32 = 18;
const ROW_GAP: i32 = 2;
#[cfg(test)]
const ROW_PITCH: i32 = ROW_HEIGHT + ROW_GAP;
/// Characters of a line beside a row's icon.
pub const ICON_COLUMNS: usize = 13;
/// Rows of a list with a note.
const TALL_ROW_HEIGHT: i32 = 26;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// A finger came up without having strayed; where it went down.
    Tap(Point),
    /// A finger that is no longer a tap moved by `dy` panel pixels.
    Drag { from: Point, dy: i32 },
}

#[derive(Debug, Clone, Copy)]
struct Contact {
    from: Point,
    /// Where the last drag got to; `from` until it is a drag.
    last: Point,
    dragging: bool,
}

/// Tells taps from drags. Once a contact has strayed it stays a drag, also if
/// it comes back.
#[derive(Debug, Default)]
pub struct Gestures {
    contact: Option<Contact>,
}

impl Gestures {
    /// A `Move` or `Up` without a `Down` is ignored.
    pub fn feed(&mut self, touch: Touch) -> Option<Gesture> {
        let (at, up) = match touch {
            Touch::Down(at) => {
                self.contact = Some(Contact {
                    from: at,
                    last: at,
                    dragging: false,
                });
                return None;
            }
            Touch::Move(at) => (at, false),
            Touch::Up(at) => (at, true),
        };
        let contact = self.contact.as_mut()?;
        let from = contact.from;
        let strayed = (at - from).x.abs() > TAP_SLOP || (at - from).y.abs() > TAP_SLOP;
        contact.dragging |= strayed;
        let gesture = if contact.dragging {
            let dy = at.y - contact.last.y;
            contact.last = at;
            Some(Gesture::Drag { from, dy })
        } else {
            up.then_some(Gesture::Tap(from))
        };
        if up {
            self.contact = None;
        }
        gesture
    }

    /// Where a finger that may still tap went down, to highlight what it is on.
    pub fn pressed(&self) -> Option<Point> {
        self.contact.filter(|c| !c.dragging).map(|c| c.from)
    }

    /// Forgets the contact: the rest of it does nothing.
    pub fn cancel(&mut self) {
        self.contact = None;
    }
}

/// The grid pixel under a panel pixel.
fn grid(at: Point) -> Point {
    at / SCALE as i32
}

/// A labelled rectangle.
#[derive(Debug, Clone, Copy)]
pub struct TouchButton {
    pub area: Rectangle,
    pub fill: Ink,
    pub ink: Ink,
}

impl TouchButton {
    pub const fn new(x: i32, y: i32, width: u32, height: u32, fill: Ink, ink: Ink) -> Self {
        Self {
            area: Rectangle::new(Point::new(x, y), Size::new(width, height)),
            fill,
            ink,
        }
    }

    pub fn hit(&self, at: Point) -> bool {
        self.area.contains(grid(at))
    }

    pub fn draw(&self, frame: &mut Frame, label: &str, pressed: Option<Point>) {
        let Point { x, y } = self.area.top_left;
        let (width, height) = (self.area.size.width as i32, self.area.size.height as i32);
        let held = pressed.is_some_and(|at| self.hit(at));
        frame.rect(
            x,
            y,
            width,
            height,
            if held { Ink::Star } else { self.fill },
        );
        let text_width = label.len() as i32 * 4 - 1;
        frame.text_at(
            label,
            x + (width - text_width + 1) / 2,
            y + height / 2 - 2,
            self.ink,
            1,
        );
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub label: String,
    /// A second line; empty for none.
    pub value: String,
    pub ink: Ink,
    /// A third line with its own ink; only a [tall](List::tall) list has room.
    pub note: Option<(String, Ink)>,
    /// A tile under the label, which keeps the row's whole width. The lines of
    /// `value` and the note go beside it, [`ICON_COLUMNS`] characters wide;
    /// the list's [rows must be high enough](List::with_row_height).
    pub icon: Option<Icon>,
}

impl Row {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            ink: Ink::Text,
            note: None,
            icon: None,
        }
    }
}

/// Full-width rows between two grid rows, scrolled by dragging.
#[derive(Debug)]
pub struct List {
    pub rows: Vec<Row>,
    top: i32,
    height: i32,
    row_height: i32,
    /// How far down the content is scrolled, in panel pixels.
    scroll: i32,
}

impl List {
    pub fn new(top: i32, height: i32, rows: Vec<Row>) -> Self {
        Self {
            rows,
            top,
            height,
            row_height: ROW_HEIGHT,
            scroll: 0,
        }
    }

    /// A list whose rows have room for a [note](Row::note).
    pub fn tall(top: i32, height: i32, rows: Vec<Row>) -> Self {
        Self {
            row_height: TALL_ROW_HEIGHT,
            ..Self::new(top, height, rows)
        }
    }

    pub fn with_row_height(self, row_height: i32) -> Self {
        Self { row_height, ..self }
    }

    fn pitch(&self) -> i32 {
        self.row_height + ROW_GAP
    }

    /// In panel pixels.
    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    fn content_height(&self) -> i32 {
        (self.rows.len() as i32 * self.pitch() - ROW_GAP).max(0)
    }

    fn max_scroll(&self) -> i32 {
        (self.content_height() - self.height).max(0) * SCALE as i32
    }

    fn contains(&self, at: Point) -> bool {
        (self.top..self.top + self.height).contains(&grid(at).y)
    }

    /// The content follows the finger, if the drag started on the list.
    pub fn drag(&mut self, from: Point, dy: i32) {
        if self.contains(from) {
            self.scroll = self.scroll.saturating_sub(dy).clamp(0, self.max_scroll());
        }
    }

    /// The row under `at`, if any.
    pub fn hit(&self, at: Point) -> Option<usize> {
        if !self.contains(at) {
            return None;
        }
        let y = grid(at).y - self.top + self.scroll / SCALE as i32;
        let index = (y / self.pitch()) as usize;
        (y % self.pitch() < self.row_height && index < self.rows.len()).then_some(index)
    }

    pub fn draw(&self, frame: &mut Frame, pressed: Option<Point>) {
        let held = pressed.and_then(|at| self.hit(at));
        let scrolled = self.scroll / SCALE as i32;
        frame.clipped(self.top..self.top + self.height, |frame| {
            for (i, row) in self.rows.iter().enumerate() {
                let y = self.top + i as i32 * self.pitch() - scrolled;
                let fill = if held == Some(i) {
                    Ink::Star
                } else {
                    Ink::Dark
                };
                frame.rect(2, y, WIDTH as i32 - 4, self.row_height, fill);
                if let Some(icon) = row.icon {
                    draw_with_icon(frame, row, icon, y);
                    continue;
                }
                let label_y = if row.value.is_empty() { 7 } else { 3 };
                frame.text_at(&row.label, 5, y + label_y, row.ink, 1);
                frame.text_at(&row.value, 5, y + 11, Ink::Metal, 1);
                if let Some((note, ink)) = &row.note {
                    frame.text_at(note, 5, y + 19, *ink, 1);
                }
            }
        });
        // A thumb in the free column, when there is more than fits.
        if self.max_scroll() > 0 {
            let content = self.content_height();
            let thumb = (self.height * self.height / content).max(4);
            let travel = (self.height - thumb) * scrolled / (content - self.height);
            frame.rect(WIDTH as i32 - 1, self.top + travel, 1, thumb, Ink::Metal);
        }
    }
}

/// A [`Row`] that has an icon, its top at `y`.
fn draw_with_icon(frame: &mut Frame, row: &Row, icon: Icon, y: i32) {
    frame.text_at(&row.label, 5, y + 3, row.ink, 1);
    icon.draw(frame, 5, y + 11);
    let value = row.value.lines().map(|line| (line, Ink::Metal));
    let note = row.note.iter().map(|(text, ink)| (text.as_str(), *ink));
    let lines: Vec<_> = value.chain(note).collect();
    // One line sits level with the middle of the tile.
    let top = if lines.len() == 1 { 14 } else { 11 };
    for (i, (line, ink)) in (0..).zip(lines) {
        frame.text_at(line, 7 + ICON_SIZE, y + top + 6 * i, ink, 1);
    }
}

/// The screens that are open, the last one showing.
#[derive(Debug)]
pub struct Stack<S> {
    screens: Vec<S>,
    changes: u32,
}

impl<S> Default for Stack<S> {
    fn default() -> Self {
        Self {
            screens: Vec::new(),
            changes: 0,
        }
    }
}

impl<S> Stack<S> {
    pub fn push(&mut self, screen: S) {
        self.changed();
        self.screens.push(screen);
    }

    pub fn pop(&mut self) -> Option<S> {
        let screen = self.screens.pop();
        if screen.is_some() {
            self.changed();
        }
        screen
    }

    /// Moves on whenever another screen shows.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    fn changed(&mut self) {
        self.changes = self.changes.wrapping_add(1);
    }

    pub fn top(&self) -> Option<&S> {
        self.screens.last()
    }

    pub fn top_mut(&mut self) -> Option<&mut S> {
        self.screens.last_mut()
    }

    pub fn depth(&self) -> usize {
        self.screens.len()
    }

    pub fn clear(&mut self) {
        if !self.screens.is_empty() {
            self.changed();
        }
        self.screens.clear();
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;

    const fn at(x: i32, y: i32) -> Point {
        Point::new(x, y)
    }

    fn list(count: usize) -> List {
        let rows = (0..count).map(|i| Row::new(format!("ITEM {i}"), ""));
        List::new(18, 122, rows.collect())
    }

    #[test]
    fn a_still_or_slightly_moving_finger_taps_where_it_landed() {
        let mut gestures = Gestures::default();
        assert_eq!(gestures.feed(Touch::Down(at(50, 100))), None);
        assert_eq!(gestures.pressed(), Some(at(50, 100)));
        let near = at(50 + TAP_SLOP, 100 - TAP_SLOP);
        assert_eq!(gestures.feed(Touch::Move(near)), None);
        assert_eq!(
            gestures.feed(Touch::Up(near)),
            Some(Gesture::Tap(at(50, 100)))
        );
        assert_eq!(gestures.pressed(), None);
    }

    #[test]
    fn a_strayed_finger_never_taps_again() {
        let mut gestures = Gestures::default();
        let from = at(50, 100);
        gestures.feed(Touch::Down(from));
        let dy = TAP_SLOP + 1;
        assert_eq!(
            gestures.feed(Touch::Move(at(50, 100 + dy))),
            Some(Gesture::Drag { from, dy })
        );
        assert_eq!(gestures.pressed(), None);
        assert_eq!(
            gestures.feed(Touch::Up(from)),
            Some(Gesture::Drag { from, dy: -dy })
        );
    }

    #[test]
    fn straying_sideways_or_only_on_release_is_not_a_tap() {
        for up in [at(50 + TAP_SLOP + 1, 100), at(50, 300)] {
            let mut gestures = Gestures::default();
            gestures.feed(Touch::Down(at(50, 100)));
            assert!(matches!(
                gestures.feed(Touch::Up(up)),
                Some(Gesture::Drag { .. })
            ));
        }
    }

    #[test]
    fn stray_and_cancelled_events_are_ignored() {
        let mut gestures = Gestures::default();
        assert_eq!(gestures.feed(Touch::Up(at(1, 1))), None);
        assert_eq!(gestures.feed(Touch::Move(at(1, 1))), None);
        gestures.feed(Touch::Down(at(1, 1)));
        gestures.cancel();
        assert_eq!(gestures.feed(Touch::Up(at(1, 1))), None);
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut list = list(12);
        let inside = at(100, 200);
        list.drag(inside, 50);
        assert_eq!(list.scroll(), 0);
        list.drag(inside, i32::MIN);
        // 12 rows are 238 grid pixels, 122 of which fit.
        assert_eq!(list.scroll(), (238 - 122) * 3);
        list.drag(inside, 30);
        assert_eq!(list.scroll(), (238 - 122) * 3 - 30);
    }

    #[test]
    fn a_short_list_or_a_drag_from_outside_does_not_scroll() {
        let mut short = list(6);
        short.drag(at(100, 200), -100);
        assert_eq!(short.scroll(), 0);
        let mut long = list(12);
        long.drag(at(100, 450), -100);
        assert_eq!(long.scroll(), 0);
    }

    #[test]
    fn hits_follow_the_scroll_and_miss_the_gaps() {
        let mut list = list(12);
        assert_eq!(list.hit(at(100, 18 * 3)), Some(0));
        assert_eq!(list.hit(at(100, 36 * 3)), None);
        assert_eq!(list.hit(at(100, 38 * 3)), Some(1));
        assert_eq!(list.hit(at(100, 17 * 3)), None);
        assert_eq!(list.hit(at(100, 140 * 3)), None);
        list.drag(at(100, 200), -ROW_PITCH * 3);
        assert_eq!(list.hit(at(100, 18 * 3)), Some(1));
        list.drag(at(100, 200), i32::MIN);
        assert_eq!(list.hit(at(100, 139 * 3)), Some(11));
    }

    #[test]
    fn rows_stay_between_the_ends_of_the_list() {
        let mut list = list(12);
        list.drag(at(100, 200), -100);
        let mut frame = Frame::new();
        list.draw(&mut frame, None);
        for y in (0..18).chain(140..160) {
            assert!(frame.row(y).iter().all(|&ink| ink == Ink::Bg), "row {y}");
        }
    }

    #[test]
    fn a_button_is_hit_inside_its_area_only() {
        let button = TouchButton::new(2, 142, 70, 16, Ink::Ground, Ink::Request);
        assert!(button.hit(at(6, 426)));
        assert!(button.hit(at(215, 473)));
        assert!(!button.hit(at(111, 425)));
        assert!(!button.hit(at(111, 474)));
    }
}
