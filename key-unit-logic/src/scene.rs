//! The pixel art screens, drawn on a 74x160 grid that the panel shows at 3x.
//!
//! A port of `Portrait.dc.html` (rings style) and `Pairing.dc.html` in
//! `.planning/design/project/`. The numbers are the mocks'; keep them in step.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use bridge_core::approval::Operation;
use libm::{cos, floor, sin};

pub const WIDTH: usize = 74;
pub const HEIGHT: usize = 160;
pub const SCALE: usize = 3;
/// One animation tick, a frame: 30 a second.
pub const TICK_MS: u64 = 33;
/// The mocks' tick. The scenes' speeds and blink times are in these, so the
/// frame rate does not change them.
const STEP_MS: u64 = 80;
/// Rows of changes are sent as one area if that adds at most this many
/// unchanged grid pixels: about what it costs to address another area.
const MERGE_WASTE: usize = 16;

/// The words on a scene that depend on what is going on.
struct Caption {
    site: &'static str,
    done: &'static str,
    after_done: &'static str,
    /// 5V is off.
    off: bool,
}

/// As in the mock.
const DEMO: Caption = Caption {
    site: "WEBAUTHN.IO",
    done: "SIGNED IN",
    after_done: "SLEEPING SOON",
    off: false,
};

/// Centre column of text and rings.
const CENTRE: i32 = 37;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    Searching,
    /// Linked, with nothing to relay.
    Idle,
    /// Alternates between a request and its reply.
    Relaying,
    Touch,
    Done,
    /// Pairing over the cable: confirm on the key unit.
    Confirm,
    /// Then confirm on the dongle.
    Dongle,
    /// The two swap keys.
    Swapping,
    Paired,
    PairingFailed,
}

impl Scene {
    /// In the order the demo shows them.
    pub const ALL: [Scene; 10] = [
        Scene::Searching,
        Scene::Idle,
        Scene::Relaying,
        Scene::Touch,
        Scene::Done,
        Scene::Confirm,
        Scene::Dongle,
        Scene::Swapping,
        Scene::Paired,
        Scene::PairingFailed,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Bg,
    Star,
    Ground,
    Metal,
    Dark,
    Screen,
    Request,
    Reply,
    Gold,
    Ok,
    Text,
    Skin,
    Flash,
    Bad,
}

impl Ink {
    /// [`CELL_BYTES`] of it.
    pub fn wire(self) -> [u8; CELL_BYTES] {
        let (r, g, b) = self.rgb();
        let pixel = u16::from(r >> 3) << 11 | u16::from(g >> 2) << 5 | u16::from(b >> 3);
        let [high, low] = pixel.to_be_bytes();
        core::array::from_fn(|i| if i % 2 == 0 { high } else { low })
    }

    pub const fn rgb(self) -> (u8, u8, u8) {
        match self {
            Ink::Bg => (0x0d, 0x0f, 0x1f),
            Ink::Star => (0x3b, 0x3f, 0x66),
            Ink::Ground => (0x1c, 0x20, 0x40),
            Ink::Metal => (0x8b, 0x93, 0xb8),
            Ink::Dark => (0x2a, 0x2f, 0x52),
            Ink::Screen => (0x14, 0x20, 0x3a),
            Ink::Request => (0x4d, 0xe1, 0xff),
            Ink::Reply => (0xff, 0xb3, 0x47),
            Ink::Gold => (0xff, 0xd7, 0x5e),
            Ink::Ok => (0x6d, 0xff, 0x9c),
            Ink::Text => (0xe8, 0xe8, 0xf0),
            Ink::Skin => (0xe0, 0xa9, 0x8a),
            Ink::Flash => (0xff, 0xf6, 0xc8),
            Ink::Bad => (0xff, 0x6b, 0x7a),
        }
    }
}

/// A grid pixel as the panel's bytes: [`SCALE`] panel pixels of RGB565, big
/// endian.
pub const CELL_BYTES: usize = SCALE * 2;

/// A rectangle drawn over the grid that moves down by single panel pixels, for
/// motion too slow to look smooth in whole grid pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mote {
    x: usize,
    /// In panel pixels.
    top: usize,
    /// In grid pixels, like `x`.
    width: usize,
    height: usize,
    ink: Ink,
}

impl Mote {
    fn columns(&self) -> Range<usize> {
        self.x..self.x + self.width
    }

    /// In panel pixels.
    fn lines(&self) -> Range<usize> {
        self.top..self.top + self.height * SCALE
    }

    /// The grid rows it is on, whole or in part.
    fn rows(&self) -> Range<usize> {
        self.top / SCALE..self.lines().end.div_ceil(SCALE)
    }
}

/// A run of changed pixels in one row: columns `start..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub y: usize,
    pub start: usize,
    pub end: usize,
}

/// A rectangle of the grid to send to the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub rows: Range<usize>,
    pub columns: Range<usize>,
}

pub struct Frame {
    pixels: Vec<Ink>,
    /// The rows that drawing is limited to, as `start..end`.
    clip: (usize, usize),
    mote: Option<Mote>,
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl Frame {
    pub fn new() -> Self {
        Self {
            pixels: vec![Ink::Bg; WIDTH * HEIGHT],
            clip: (0, HEIGHT),
            mote: None,
        }
    }

    pub fn row(&self, y: usize) -> &[Ink] {
        &self.pixels[y * WIDTH..(y + 1) * WIDTH]
    }

    /// The inks of `columns` on panel line `line`, one a grid pixel.
    pub fn line(&self, line: usize, columns: Range<usize>) -> impl Iterator<Item = Ink> + '_ {
        let mote = self.mote.filter(|m| m.lines().contains(&line));
        self.row(line / SCALE)[columns.clone()]
            .iter()
            .zip(columns)
            .map(move |(&ink, x)| match mote {
                Some(m) if m.columns().contains(&x) => m.ink,
                _ => ink,
            })
    }

    /// `area` as the bytes the panel takes, a grid pixel at a time, panel line
    /// by panel line.
    pub fn wire(&self, area: Area) -> impl Iterator<Item = [u8; CELL_BYTES]> + '_ {
        let Area { rows, columns } = area;
        (rows.start * SCALE..rows.end * SCALE)
            .flat_map(move |line| self.line(line, columns.clone()).map(Ink::wire))
    }

    /// For each row that differs from `old`, the span covering the changes.
    pub fn changes<'a>(&'a self, previous: &'a Frame) -> impl Iterator<Item = Span> + 'a {
        (0..HEIGHT).filter_map(move |y| {
            let (new, old) = (self.row(y), previous.row(y));
            let first = new.iter().zip(old).position(|(a, b)| a != b);
            let last = new.iter().zip(old).rposition(|(a, b)| a != b);
            let mut span = first.zip(last).map(|(first, last)| first..last + 1);
            if self.mote != previous.mote {
                // Where it was and where it is.
                for mote in [self.mote, previous.mote].into_iter().flatten() {
                    if mote.rows().contains(&y) {
                        let m = mote.columns();
                        span = Some(
                            span.map_or(m.clone(), |s| s.start.min(m.start)..s.end.max(m.end)),
                        );
                    }
                }
            }
            span.map(|Range { start, end }| Span { y, start, end })
        })
    }

    /// [`changes`](Self::changes) as rectangles, neighbouring rows joined where
    /// their columns are nearly the same.
    pub fn areas<'a>(&'a self, old: &'a Frame) -> impl Iterator<Item = Area> + 'a {
        let mut spans = self.changes(old).peekable();
        core::iter::from_fn(move || {
            let first = spans.next()?;
            let mut area = Area {
                rows: first.y..first.y + 1,
                columns: first.start..first.end,
            };
            while let Some(&next) = spans.peek() {
                let columns = area.columns.start.min(next.start)..area.columns.end.max(next.end);
                let apart = area.columns.len() * area.rows.len() + next.end - next.start;
                let joined = columns.len() * (area.rows.len() + 1);
                if next.y != area.rows.end || joined > apart + MERGE_WASTE {
                    break;
                }
                area = Area {
                    rows: area.rows.start..next.y + 1,
                    columns,
                };
                spans.next();
            }
            Some(area)
        })
    }

    /// Draws `scene` as it looks `tick` ticks after it appeared, with the
    /// demo's made-up site.
    pub fn render(&mut self, scene: Scene, tick: u32) {
        self.draw(scene, tick, &DEMO);
    }

    /// As [`render`](Self::render) for what is really going on: no site, which
    /// nothing supplies, and `done` is what [`Scene::Done`] reports. With 5V
    /// off (`powered` false), [`Scene::Idle`] and [`Scene::Searching`] say so
    /// and how to switch it on: **only a screen with that caption, or the
    /// status text, may tell the user that a computer can be plugged in.**
    pub fn render_live(&mut self, scene: Scene, tick: u32, done: Option<Operation>, powered: bool) {
        let done = match done {
            Some(Operation::Register) => "REGISTERED",
            Some(Operation::Reset) => "KEY RESET",
            Some(Operation::SignIn) | None => "SIGNED IN",
        };
        let caption = Caption {
            site: "",
            done,
            after_done: "",
            off: !powered,
        };
        self.draw(scene, tick, &caption);
    }

    fn draw(&mut self, scene: Scene, tick: u32, caption: &Caption) {
        // Whole steps for what jumps and blinks, the exact one for what moves.
        let ms = u64::from(tick) * TICK_MS;
        let step = (ms / STEP_MS) as u32;
        let exact = ms as f64 / STEP_MS as f64;
        self.backdrop(step);
        match scene {
            Scene::Searching | Scene::Idle | Scene::Relaying | Scene::Touch | Scene::Done => {
                self.radio_devices(step)
            }
            Scene::Confirm
            | Scene::Dongle
            | Scene::Swapping
            | Scene::Paired
            | Scene::PairingFailed => self.cabled_devices(scene, step),
        }
        let blink = step % 10 < 5;
        match scene {
            Scene::Searching if caption.off => {
                self.rings(Direction::Up, Ink::Reply, exact, 0.55);
                self.text("5V OFF", 8, Ink::Text, 2);
                self.text("NO HOST", 19, Ink::Reply, 1);
                self.how_to_power();
            }
            Scene::Searching => {
                self.rings(Direction::Up, Ink::Reply, exact, 0.55);
                self.text("LOOKING FOR", 10, Ink::Text, 1);
                self.text("HOST", 17, Ink::Text, 1);
                let dots = 1 + (step / 6) as usize % 3;
                self.text(&"..."[..dots], 151, Ink::Reply, 1);
            }
            Scene::Idle => {
                for y in (48..=88).step_by(5) {
                    self.rect(CENTRE, y, 1, 1, Ink::Star);
                }
                // Down 40 rows and back up, a row a step, moved by panel pixels.
                let travel = 40 * SCALE;
                let gone = (ms * SCALE as u64 / STEP_MS % (2 * travel as u64)) as usize;
                self.mote = Some(Mote {
                    x: 36,
                    top: 47 * SCALE + gone.min(2 * travel - gone),
                    width: 3,
                    height: 3,
                    ink: Ink::Ok,
                });
                self.rect(60, 43, 2, 2, Ink::Ok);
                if caption.off {
                    self.text("5V OFF", 8, Ink::Text, 3);
                    self.how_to_power();
                } else {
                    self.text("READY", 8, Ink::Ok, 3);
                    self.text("CONNECTED", 151, Ink::Text, 1);
                }
            }
            Scene::Relaying => {
                let (direction, ink, word) = if step % 72 < 36 {
                    (Direction::Down, Ink::Request, "REQUEST")
                } else {
                    (Direction::Up, Ink::Reply, "REPLY")
                };
                self.rings(direction, ink, exact % 36.0, 1.0);
                self.text(word, 9, ink, 2);
                self.text(caption.site, 151, Ink::Text, 1);
            }
            Scene::Touch => {
                let on = step % 10 < 5;
                self.rect(35, 100, 4, 4, if on { Ink::Flash } else { Ink::Gold });
                if on {
                    for (x, y) in [(29, 101), (44, 101), (29, 95), (44, 95)] {
                        self.rect(x, y, 2, 1, Ink::Gold);
                    }
                }
                let finger = if on { 43 } else { 48 };
                self.rect(finger - 3, 100, 9, 4, Ink::Skin);
                self.rect(finger + 6, 98, 8, 9, Ink::Skin);
                self.text("TOUCH", 52, Ink::Gold, 3);
                self.text("YOUR KEY", 71, Ink::Gold, 2);
                self.text(caption.site, 151, Ink::Text, 1);
            }
            Scene::Done => {
                for i in 0..6 {
                    self.rect(27 + i, 66 + i, 3, 3, Ink::Ok);
                }
                for i in 0..12 {
                    self.rect(32 + i, 71 - i, 3, 3, Ink::Ok);
                }
                let radius = 14.0 + exact % 14.0;
                for i in 0..8 {
                    let angle = f64::from(i) * core::f64::consts::PI / 4.0;
                    let x = round(f64::from(CENTRE) + cos(angle) * radius);
                    let y = round(66.0 + sin(angle) * radius);
                    self.rect(x, y, 1, 1, Ink::Ok);
                }
                self.text(caption.done, 10, Ink::Ok, 1);
                self.text(caption.after_done, 151, Ink::Text, 1);
            }
            Scene::Confirm => {
                self.text("PRESS", 8, Ink::Gold, 2);
                self.text("TO PAIR", 20, Ink::Gold, 2);
                if blink {
                    self.rect(41, 140, 3, 3, Ink::Gold);
                }
                self.finger(if blink { 45 } else { 49 }, 139);
                self.text("OR UNPLUG", 151, Ink::Text, 1);
            }
            Scene::Dongle => {
                self.text("NOW PRESS", 9, Ink::Gold, 1);
                self.text("DONGLE", 17, Ink::Gold, 2);
                if blink {
                    self.rect(32, 54, 3, 3, Ink::Gold);
                }
                self.finger(if blink { 36 } else { 40 }, 54);
                // A tick on the key unit's screen.
                self.rect(33, 122, 3, 3, Ink::Ok);
                self.rect(36, 125, 2, 2, Ink::Ok);
                self.rect(38, 120, 3, 5, Ink::Ok);
                self.text("KEY UNIT OK", 151, Ink::Ok, 1);
            }
            Scene::Swapping => {
                self.text("SWAPPING", 9, Ink::Text, 1);
                self.text("KEYS", 17, Ink::Text, 2);
                self.orbit(exact);
                self.text("KEEP PLUGGED", 151, Ink::Text, 1);
            }
            Scene::Paired => {
                self.text("PAIRED", 10, Ink::Ok, 2);
                let radius = 10.0 + exact % 16.0;
                for i in 0..10 {
                    let angle = f64::from(i) * core::f64::consts::PI / 5.0;
                    let x = round(f64::from(CENTRE) + cos(angle) * radius);
                    let y = round(84.0 + sin(angle) * radius);
                    self.rect(x, y, 1, 1, Ink::Ok);
                }
                self.text("UNPLUG NOW", 151, Ink::Text, 1);
            }
            Scene::PairingFailed => {
                self.text("PAIRING", 8, Ink::Bad, 2);
                self.text("FAILED", 20, Ink::Bad, 2);
                self.text("REPLUG CABLE", 151, Ink::Text, 1);
            }
        }
    }

    /// The home screen's footer while 5V is off. Kept off the last rows,
    /// where the panel's edge would hide part of it.
    fn how_to_power(&mut self) {
        self.rect(0, 146, 74, 14, Ink::Ground);
        self.text("SIDE BUTTON", 147, Ink::Text, 1);
        self.text("FOR 5V ON", 153, Ink::Text, 1);
    }

    /// Fills the whole frame.
    pub(crate) fn fill(&mut self, ink: Ink) {
        self.pixels.fill(ink);
        self.mote = None;
    }

    /// Runs `draw` with everything outside `rows` left untouched.
    pub(crate) fn clipped(&mut self, rows: Range<i32>, draw: impl FnOnce(&mut Self)) {
        let outer = self.clip;
        let clip = |v: i32| (v.max(0) as usize).clamp(outer.0, outer.1);
        self.clip = (clip(rows.start), clip(rows.end));
        draw(self);
        self.clip = outer;
    }

    /// Background, stars and ground.
    fn backdrop(&mut self, tick: u32) {
        self.fill(Ink::Bg);
        for i in 0..40 {
            if (tick % 40 + i as u32 * 7) % 40 > 4 {
                self.rect((i * 29) % 74, (i * 47) % 140 + 2, 1, 1, Ink::Star);
            }
        }
        self.rect(0, 148, 74, 12, Ink::Ground);
    }

    /// The laptop with the dongle above, the key unit below.
    fn radio_devices(&mut self, tick: u32) {
        // Laptop with dongle.
        self.rect(23, 24, 28, 19, Ink::Metal);
        self.rect(25, 26, 24, 15, Ink::Screen);
        self.rect(28, 29, 10, 1, Ink::Request);
        self.rect(28, 32, 16, 1, Ink::Metal);
        self.rect(28, 35, 7, 1, Ink::Reply);
        self.rect(19, 43, 36, 3, Ink::Metal);
        self.rect(32, 43, 10, 1, Ink::Dark);
        self.rect(55, 43, 3, 2, Ink::Gold);
        self.rect(58, 41, 6, 8, Ink::Dark);
        let led = if tick % 12 < 6 {
            Ink::Request
        } else {
            Ink::Screen
        };
        self.rect(60, 43, 2, 2, led);

        // Key unit with the YubiKey on top.
        self.rect(25, 110, 24, 36, Ink::Metal);
        self.rect(26, 111, 22, 34, Ink::Dark);
        self.rect(29, 115, 16, 22, Ink::Screen);
        self.rect(30, 140, 3, 3, Ink::Metal);
        self.rect(41, 140, 3, 3, Ink::Metal);
        self.rect(34, 107, 6, 3, Ink::Metal);
        self.rect(32, 93, 10, 14, Ink::Dark);
        self.rect(35, 95, 4, 2, Ink::Bg);
        self.rect(35, 100, 4, 4, Ink::Gold);
    }

    /// The dongle and the key unit, joined by a cable.
    fn cabled_devices(&mut self, scene: Scene, tick: u32) {
        let tone = match scene {
            Scene::PairingFailed => Ink::Bad,
            Scene::Paired => Ink::Ok,
            _ => Ink::Request,
        };

        // Dongle. Its light blinks while it waits for the button.
        self.rect(30, 40, 14, 20, Ink::Dark);
        self.rect(32, 42, 10, 3, Ink::Metal);
        self.rect(34, 60, 6, 3, Ink::Metal);
        let off = scene == Scene::Dongle && tick % 10 >= 5;
        self.rect(36, 49, 2, 2, if off { Ink::Screen } else { tone });
        self.rect(32, 54, 3, 3, Ink::Metal);

        // Key unit.
        self.rect(25, 108, 24, 38, Ink::Metal);
        self.rect(26, 109, 22, 36, Ink::Dark);
        self.rect(29, 113, 16, 24, Ink::Screen);
        self.rect(30, 140, 3, 3, Ink::Metal);
        self.rect(41, 140, 3, 3, Ink::Metal);
        self.rect(34, 105, 6, 3, Ink::Metal);

        // Cable.
        self.rect(35, 63, 4, 5, Ink::Metal);
        self.rect(35, 100, 4, 5, Ink::Metal);
        if scene == Scene::PairingFailed {
            self.rect(36, 68, 2, 12, Ink::Metal);
            self.rect(36, 88, 2, 12, Ink::Metal);
            for (dx, dy) in [(-5, -3), (5, -3), (-7, 2), (7, 2)] {
                self.rect(36 + dx, 83 + dy, 2, 1, Ink::Bad);
            }
        } else {
            self.rect(36, 68, 2, 32, Ink::Metal);
        }
    }

    /// Two keys circling each other, each with a trail.
    fn orbit(&mut self, step: f64) {
        const KEYS: [(f64, Ink); 2] = [(0.0, Ink::Request), (core::f64::consts::PI, Ink::Reply)];
        let turn = step * 0.18;
        for k in (1..=8).rev() {
            for (offset, ink) in KEYS {
                let angle = turn + offset - f64::from(k) * 0.16;
                let x = round(f64::from(CENTRE) + cos(angle) * 19.0);
                let y = round(84.0 + sin(angle) * 12.0);
                self.rect(x, y, 1, 1, ink);
            }
        }
        for (offset, ink) in KEYS {
            let x = round(31.0 + cos(turn + offset) * 19.0);
            let y = round(82.0 + sin(turn + offset) * 12.0);
            self.key(x, y, ink);
        }
    }

    fn key(&mut self, x: i32, y: i32, ink: Ink) {
        const SHAPE: [&[u8; 12]; 5] = [
            b".###........",
            b"##.##.......",
            b"#...########",
            b"##.##...#.#.",
            b".###....#.#.",
        ];
        for (row, cells) in (0..).zip(SHAPE) {
            for (column, &cell) in (0..).zip(cells) {
                if cell == b'#' {
                    self.rect(x + column, y + row, 1, 1, ink);
                }
            }
        }
    }

    /// A finger pressing from the right.
    fn finger(&mut self, x: i32, y: i32) {
        self.rect(x, y, 9, 4, Ink::Skin);
        self.rect(x + 9, y - 2, 8, 9, Ink::Skin);
    }

    /// Three arcs travelling from one device to the other. `strength` is the
    /// part of the way they reach.
    fn rings(&mut self, direction: Direction, ink: Ink, step: f64, strength: f64) {
        let (from, sign) = match direction {
            Direction::Down => (46.0, 1.0),
            Direction::Up => (90.0, -1.0),
        };
        for k in 0..3 {
            let r = (step * 1.5 + f64::from(k) * 16.0) % 48.0;
            if r < 3.0 || r > 46.0 * strength {
                continue;
            }
            let width = if r < 24.0 { 2 } else { 1 };
            let mut angle = -0.7;
            while angle <= 0.7 {
                let x = round(f64::from(CENTRE) + r * sin(angle));
                let y = round(from + sign * r * cos(angle));
                self.rect(x, y, width, 1, ink);
                angle += 1.4 / (r * 1.6);
            }
        }
    }

    /// Text in a 3x5 font, centred, `zoom` grid pixels per font pixel.
    fn text(&mut self, text: &str, y: i32, ink: Ink, zoom: i32) {
        let width = (text.len() as i32 * 4 - 1) * zoom;
        let x = round(f64::from(CENTRE) - f64::from(width) / 2.0);
        self.text_at(text, x, y, ink, zoom);
    }

    /// [`Frame::text`] starting at column `x`.
    pub(crate) fn text_at(&mut self, text: &str, mut x: i32, y: i32, ink: Ink, zoom: i32) {
        for ch in text.chars() {
            for (row, bits) in (0..).zip(glyph(ch)) {
                for column in 0..3 {
                    if bits & (4 >> column) != 0 {
                        self.rect(x + column * zoom, y + row * zoom, zoom, zoom, ink);
                    }
                }
            }
            x += 4 * zoom;
        }
    }

    /// Fills a rectangle, clipped to the frame.
    pub(crate) fn rect(&mut self, x: i32, y: i32, width: i32, height: i32, ink: Ink) {
        let clip = |v: i32, max: usize| v.clamp(0, max as i32) as usize;
        let columns = clip(x, WIDTH)..clip(x + width, WIDTH);
        let (top, bottom) = self.clip;
        for row in clip(y, HEIGHT).max(top)..clip(y + height, HEIGHT).min(bottom) {
            self.pixels[row * WIDTH..][columns.clone()].fill(ink);
        }
    }
}

#[derive(Clone, Copy)]
enum Direction {
    /// From the laptop to the key.
    Down,
    Up,
}

/// Rounds halves upwards, as the mock does.
fn round(v: f64) -> i32 {
    floor(v + 0.5) as i32
}

/// Five rows of three bits. Characters the screens do not use are blank.
fn glyph(ch: char) -> [u8; 5] {
    let rows: &[u8; 5] = match ch {
        'A' => b"25755",
        'B' => b"65656",
        'C' => b"34443",
        'D' => b"65556",
        'E' => b"74647",
        'F' => b"74644",
        'G' => b"34553",
        'H' => b"55755",
        'I' => b"72227",
        'J' => b"11152",
        'K' => b"55655",
        'L' => b"44447",
        'M' => b"57755",
        'N' => b"65555",
        'O' => b"25552",
        'P' => b"65644",
        'Q' => b"25563",
        'R' => b"65655",
        'S' => b"34216",
        'T' => b"72222",
        'U' => b"55557",
        'V' => b"55522",
        'W' => b"55775",
        'X' => b"55255",
        'Y' => b"55222",
        'Z' => b"71247",
        '0' => b"75557",
        '1' => b"26227",
        '2' => b"71747",
        '3' => b"71717",
        '4' => b"55711",
        '5' => b"74717",
        '6' => b"74757",
        '7' => b"71111",
        '8' => b"75757",
        '9' => b"75717",
        '-' => b"00700",
        '.' => b"00002",
        '<' => b"12421",
        '>' => b"42124",
        '?' => b"71202",
        '_' => b"00007",
        '@' => b"25743",
        ':' => b"02020",
        '/' => b"11244",
        '+' => b"02720",
        '%' => b"51245",
        _ => b"00000",
    };
    rows.map(|digit| digit - b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(scene: Scene, tick: u32) -> Frame {
        let mut frame = Frame::new();
        frame.render(scene, tick);
        frame
    }

    /// The first tick of the mocks' step `step`.
    fn at(step: u32) -> u32 {
        (u64::from(step) * STEP_MS).div_ceil(TICK_MS) as u32
    }

    fn count(frame: &Frame, ink: Ink, rows: core::ops::Range<usize>) -> usize {
        rows.map(|y| frame.row(y).iter().filter(|&&p| p == ink).count())
            .sum()
    }

    #[test]
    fn every_scene_renders_at_any_tick() {
        let mut frame = Frame::new();
        for scene in Scene::ALL {
            for tick in (0..1000).chain([u32::MAX - 1, u32::MAX]) {
                frame.render(scene, tick);
            }
        }
    }

    #[test]
    fn drawing_replaces_the_previous_frame() {
        let mut reused = frame(Scene::Touch, 3);
        reused.render(Scene::Searching, 7);
        assert_eq!(reused.changes(&frame(Scene::Searching, 7)).count(), 0);
    }

    #[test]
    fn requests_go_down_then_replies_go_up() {
        // Below the heading and clear of the laptop's own details.
        let gap = 47..90;
        let request = frame(Scene::Relaying, at(4));
        assert!(count(&request, Ink::Request, gap.clone()) > 0);
        assert_eq!(count(&request, Ink::Reply, gap.clone()), 0);
        let reply = frame(Scene::Relaying, at(40));
        assert!(count(&reply, Ink::Reply, gap.clone()) > 0);
        assert_eq!(count(&reply, Ink::Request, gap), 0);
    }

    /// The panel line the idle dot starts on.
    fn dot(tick: u32) -> Option<usize> {
        let frame = frame(Scene::Idle, tick);
        (47 * SCALE..90 * SCALE).find(|&line| frame.line(line, 36..39).any(|ink| ink == Ink::Ok))
    }

    #[test]
    fn the_idle_dot_moves_every_frame_by_a_pixel_or_two() {
        let mut old = frame(Scene::Idle, 0);
        for tick in 1..300 {
            let moved = dot(tick).unwrap().abs_diff(dot(tick - 1).unwrap());
            // Less only at a turn.
            assert!(moved <= 2, "{tick}: {moved}");
            let new = frame(Scene::Idle, tick);
            assert!(moved == 0 || new.changes(&old).any(|s| s.start <= 36 && s.end >= 39));
            old = new;
        }
        let still = (1..300).filter(|&t| dot(t) == dot(t - 1)).count();
        assert!(still <= 6, "{still}");
    }

    #[test]
    fn the_idle_dot_goes_down_and_back() {
        let top = |step| dot(at(step)).unwrap() / SCALE;
        assert_eq!(top(0), 47);
        assert_eq!(top(40), 87);
        assert_eq!(top(80), 47);
    }

    #[test]
    fn only_a_failed_pairing_breaks_the_cable() {
        let cable = |scene| frame(scene, 0).row(83)[36];
        assert_eq!(cable(Scene::Confirm), Ink::Metal);
        assert_ne!(cable(Scene::PairingFailed), Ink::Metal);
    }

    #[test]
    fn search_rings_fade_out_before_the_laptop() {
        for tick in 0..100 {
            // They start at row 90 and reach 0.55 * 46 rows.
            assert_eq!(count(&frame(Scene::Searching, tick), Ink::Reply, 47..64), 0);
        }
    }

    /// Rows at the bottom that text has to stay out of.
    const MARGIN: usize = 2;

    #[test]
    fn the_caption_that_says_how_to_switch_5v_on_fits() {
        let mut alone = Frame::new();
        alone.text("SIDE BUTTON", 0, Ink::Text, 1);
        alone.text("FOR 5V ON", 6, Ink::Text, 1);
        let whole = count(&alone, Ink::Text, 0..HEIGHT);
        for scene in [Scene::Idle, Scene::Searching] {
            let mut frame = Frame::new();
            frame.render_live(scene, 0, None, false);
            assert_eq!(count(&frame, Ink::Text, 146..HEIGHT - MARGIN), whole);
            assert_eq!(count(&frame, Ink::Text, HEIGHT - MARGIN..HEIGHT), 0);
        }
    }

    #[test]
    fn no_scene_draws_up_to_the_bottom_edge() {
        let mut frame = Frame::new();
        for scene in Scene::ALL {
            for tick in 0..200 {
                for powered in [false, true] {
                    frame.render_live(scene, tick, None, powered);
                    for y in HEIGHT - MARGIN..HEIGHT {
                        let behind = [Ink::Bg, Ink::Ground, Ink::Star];
                        assert!(frame.row(y).iter().all(|ink| behind.contains(ink)));
                    }
                }
                frame.render(scene, tick);
                assert_eq!(count(&frame, Ink::Text, HEIGHT - MARGIN..HEIGHT), 0);
            }
        }
    }

    #[test]
    fn text_is_centred() {
        let mut frame = Frame::new();
        frame.text("T", 0, Ink::Text, 1);
        assert_eq!(
            frame.changes(&Frame::new()).next(),
            Some(Span {
                y: 0,
                start: 36,
                end: 39
            })
        );
    }

    #[test]
    fn rectangles_are_clipped() {
        let mut frame = Frame::new();
        frame.rect(-5, -5, 500, 500, Ink::Ok);
        assert_eq!(count(&frame, Ink::Ok, 0..HEIGHT), WIDTH * HEIGHT);
        frame.rect(100, 200, 3, 3, Ink::Bg);
        assert_eq!(count(&frame, Ink::Ok, 0..HEIGHT), WIDTH * HEIGHT);
    }

    #[test]
    fn speeds_are_the_mocks_at_any_frame_rate() {
        // The idle dot: a row every 80 ms, down 40 and back.
        let row = |ms: u64| dot((ms / TICK_MS) as u32).unwrap().div_ceil(SCALE);
        assert_eq!(row(0), 47);
        assert_eq!(row(20 * STEP_MS + TICK_MS), 67);
        assert_eq!(row(40 * STEP_MS), 87);
    }

    #[test]
    fn a_ring_moves_less_than_a_mock_step_each_frame() {
        let rings = |tick| {
            let frame = frame(Scene::Searching, tick);
            (64..90)
                .flat_map(|y| frame.row(y).to_vec())
                .map(|ink| ink == Ink::Reply)
                .collect::<Vec<_>>()
        };
        let moved = (0..200)
            .filter(|&tick| rings(tick) != rings(tick + 1))
            .count();
        // A step of 80 ms would change them 83 times at most.
        assert!(moved > 120, "{moved}");
    }

    #[test]
    fn a_whole_new_frame_is_one_area() {
        let mut new = Frame::new();
        new.fill(Ink::Ok);
        let areas: Vec<Area> = new.areas(&Frame::new()).collect();
        assert_eq!(
            areas,
            [Area {
                rows: 0..HEIGHT,
                columns: 0..WIDTH
            }]
        );
    }

    #[test]
    fn areas_cover_every_change_without_much_else() {
        let mut old = Frame::new();
        old.render(Scene::Relaying, 0);
        for tick in 1..100 {
            let new = frame(Scene::Relaying, tick);
            let areas: Vec<Area> = new.areas(&old).collect();
            for span in new.changes(&old) {
                assert!(areas.iter().any(|a| a.rows.contains(&span.y)
                    && a.columns.start <= span.start
                    && a.columns.end >= span.end));
            }
            let sent: usize = areas.iter().map(|a| a.rows.len() * a.columns.len()).sum();
            let changed: usize = new.changes(&old).map(|s| s.end - s.start).sum();
            let rows = new.changes(&old).count();
            assert!(sent <= changed + MERGE_WASTE * rows);
            old = new;
        }
    }

    #[test]
    fn rows_far_apart_in_columns_stay_separate() {
        let mut new = Frame::new();
        new.rect(0, 5, 2, 1, Ink::Ok);
        new.rect(60, 6, 2, 1, Ink::Ok);
        assert_eq!(new.areas(&Frame::new()).count(), 2);
    }

    #[test]
    fn changes_cover_exactly_the_differing_columns() {
        let old = Frame::new();
        let mut new = Frame::new();
        new.rect(2, 5, 1, 1, Ink::Ok);
        new.rect(9, 5, 1, 1, Ink::Ok);
        new.rect(73, 159, 1, 1, Ink::Ok);
        let spans: Vec<Span> = new.changes(&old).collect();
        assert_eq!(
            spans,
            [
                Span {
                    y: 5,
                    start: 2,
                    end: 10
                },
                Span {
                    y: 159,
                    start: 73,
                    end: 74
                }
            ]
        );
    }
}
