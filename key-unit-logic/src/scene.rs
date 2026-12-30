//! The pixel art screens, drawn on a 74x160 grid that the panel shows at 3x.
//!
//! A port of `.planning/design/project/Portrait.dc.html` (rings style). The
//! numbers are the mock's; keep the two in step.

use alloc::vec;
use alloc::vec::Vec;

use libm::{cos, floor, sin};

pub const WIDTH: usize = 74;
pub const HEIGHT: usize = 160;
pub const SCALE: usize = 3;
/// One animation tick.
pub const TICK_MS: u64 = 80;

/// The site in the mock. Nothing supplies a real one yet.
const SITE: &str = "WEBAUTHN.IO";

/// Centre column of text and rings.
const CENTRE: i32 = 37;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    Searching,
    /// Alternates between a request and its reply.
    Relaying,
    Touch,
    Done,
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
}

impl Ink {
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
        }
    }
}

/// A run of changed pixels in one row: columns `start..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub y: usize,
    pub start: usize,
    pub end: usize,
}

pub struct Frame {
    pixels: Vec<Ink>,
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
        }
    }

    pub fn row(&self, y: usize) -> &[Ink] {
        &self.pixels[y * WIDTH..(y + 1) * WIDTH]
    }

    /// For each row that differs from `old`, the span covering the changes.
    pub fn changes<'a>(&'a self, old: &'a Frame) -> impl Iterator<Item = Span> + 'a {
        (0..HEIGHT).filter_map(move |y| {
            let (new, old) = (self.row(y), old.row(y));
            let start = new.iter().zip(old).position(|(a, b)| a != b)?;
            let end = new.iter().zip(old).rposition(|(a, b)| a != b)? + 1;
            Some(Span { y, start, end })
        })
    }

    /// Draws `scene` as it looks `tick` ticks after it appeared.
    pub fn render(&mut self, scene: Scene, tick: u32) {
        self.scenery(tick);
        match scene {
            Scene::Searching => {
                self.rings(Direction::Up, Ink::Reply, tick, 0.55);
                self.text("LOOKING FOR", 4, Ink::Text, 1);
                self.text("HOST", 11, Ink::Text, 1);
                let dots = 1 + (tick / 6) as usize % 3;
                self.text(&"..."[..dots], 151, Ink::Reply, 1);
            }
            Scene::Relaying => {
                let (direction, ink, word) = if tick % 72 < 36 {
                    (Direction::Down, Ink::Request, "REQUEST")
                } else {
                    (Direction::Up, Ink::Reply, "REPLY")
                };
                self.rings(direction, ink, tick % 36, 1.0);
                self.text(word, 5, ink, 2);
                self.text(SITE, 151, Ink::Text, 1);
            }
            Scene::Touch => {
                let on = tick % 10 < 5;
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
                self.text(SITE, 151, Ink::Text, 1);
            }
            Scene::Done => {
                for i in 0..6 {
                    self.rect(27 + i, 66 + i, 3, 3, Ink::Ok);
                }
                for i in 0..12 {
                    self.rect(32 + i, 71 - i, 3, 3, Ink::Ok);
                }
                let radius = f64::from(14 + tick % 14);
                for i in 0..8 {
                    let angle = f64::from(i) * core::f64::consts::PI / 4.0;
                    let x = round(f64::from(CENTRE) + cos(angle) * radius);
                    let y = round(66.0 + sin(angle) * radius);
                    self.rect(x, y, 1, 1, Ink::Ok);
                }
                self.text("SIGNED IN", 6, Ink::Ok, 1);
                self.text("SLEEPING SOON", 151, Ink::Text, 1);
            }
        }
    }

    /// Background, stars, the laptop with the dongle and the key unit.
    fn scenery(&mut self, tick: u32) {
        self.pixels.fill(Ink::Bg);
        for i in 0..40 {
            if (tick % 40 + i as u32 * 7) % 40 > 4 {
                self.rect((i * 29) % 74, (i * 47) % 140 + 2, 1, 1, Ink::Star);
            }
        }
        self.rect(0, 148, 74, 12, Ink::Ground);

        // Laptop with dongle.
        self.rect(23, 20, 28, 19, Ink::Metal);
        self.rect(25, 22, 24, 15, Ink::Screen);
        self.rect(28, 25, 10, 1, Ink::Request);
        self.rect(28, 28, 16, 1, Ink::Metal);
        self.rect(28, 31, 7, 1, Ink::Reply);
        self.rect(19, 39, 36, 3, Ink::Metal);
        self.rect(32, 39, 10, 1, Ink::Dark);
        self.rect(55, 39, 3, 2, Ink::Gold);
        self.rect(58, 37, 6, 8, Ink::Dark);
        let led = if tick % 12 < 6 {
            Ink::Request
        } else {
            Ink::Screen
        };
        self.rect(60, 39, 2, 2, led);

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

    /// Three arcs travelling from one device to the other. `strength` is the
    /// part of the way they reach.
    fn rings(&mut self, direction: Direction, ink: Ink, tick: u32, strength: f64) {
        let (from, sign) = match direction {
            Direction::Down => (46.0, 1.0),
            Direction::Up => (90.0, -1.0),
        };
        for k in 0..3 {
            let r = (f64::from(tick) * 1.5 + f64::from(k) * 16.0) % 48.0;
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
        let mut x = round(f64::from(CENTRE) - f64::from(width) / 2.0);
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
    fn rect(&mut self, x: i32, y: i32, width: i32, height: i32, ink: Ink) {
        let clip = |v: i32, max: usize| v.clamp(0, max as i32) as usize;
        let columns = clip(x, WIDTH)..clip(x + width, WIDTH);
        for row in clip(y, HEIGHT)..clip(y + height, HEIGHT) {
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
        'V' => b"55552",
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
        _ => b"00000",
    };
    rows.map(|digit| digit - b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENES: [Scene; 4] = [Scene::Searching, Scene::Relaying, Scene::Touch, Scene::Done];

    fn frame(scene: Scene, tick: u32) -> Frame {
        let mut frame = Frame::new();
        frame.render(scene, tick);
        frame
    }

    fn count(frame: &Frame, ink: Ink, rows: core::ops::Range<usize>) -> usize {
        rows.map(|y| frame.row(y).iter().filter(|&&p| p == ink).count())
            .sum()
    }

    #[test]
    fn every_scene_renders_at_any_tick() {
        let mut frame = Frame::new();
        for scene in SCENES {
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
        let request = frame(Scene::Relaying, 4);
        assert!(count(&request, Ink::Request, gap.clone()) > 0);
        assert_eq!(count(&request, Ink::Reply, gap.clone()), 0);
        let reply = frame(Scene::Relaying, 40);
        assert!(count(&reply, Ink::Reply, gap.clone()) > 0);
        assert_eq!(count(&reply, Ink::Request, gap), 0);
    }

    #[test]
    fn search_rings_fade_out_before_the_laptop() {
        for tick in 0..100 {
            // They start at row 90 and reach 0.55 * 46 rows.
            assert_eq!(count(&frame(Scene::Searching, tick), Ink::Reply, 47..64), 0);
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
