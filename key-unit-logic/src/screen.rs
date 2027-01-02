//! What is on the panel, portrait: either the status screen (text) or the pixel
//! grid (art and menus). Both redraw only what has changed.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use core::fmt::Debug;
use core::time::Duration;

use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyleBuilder;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use embedded_graphics::text::{Baseline, Text};

use crate::bar::Bar;
use crate::live::Shot;
use crate::scene::{Area, Frame, Ink, Scene, HEIGHT, SCALE, WIDTH};
use crate::status::{Status, COLUMNS, ROWS};

/// The panel's size in pixels, portrait.
pub const PANEL_WIDTH: u32 = 222;
pub const PANEL_HEIGHT: u32 = 480;

const LINE_HEIGHT: i32 = 20;
/// Where [`Status::rows`] puts the battery line.
const BATTERY_ROWS: core::ops::Range<usize> = 6..8;

#[derive(Clone, Copy)]
pub enum Line {
    Title,
    Boot,
    Wifi,
    Battery,
    Power,
    Fido,
    Detail,
}

/// What drawing the animations has cost since [`Screen::take_stats`]. Only
/// [`Screen::show_scene`] and [`Screen::show_live`] are counted: menus and
/// prompts redraw on key presses, and this is logged, so their frames would
/// give away such things as the length of a PIN.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames that sent something to the panel.
    pub frames: u32,
    /// Of those, the slowest that sent at least half of the panel, from the
    /// start of rendering to the last pixel sent.
    pub slowest_large: Duration,
    /// And the slowest of the others.
    pub slowest_small: Duration,
}

pub struct Screen<D> {
    panel: D,
    status: Status,
    /// The status rows on the panel, unless the pixel art is showing.
    shown: [String; ROWS],
    /// `shown` may be behind `status`.
    stale: bool,
    /// The battery rows are drawn in red.
    low_battery: bool,
    art: bool,
    /// The pixel art on the panel, if `art` and `drawn_valid`.
    drawn: Frame,
    drawn_valid: bool,
    next: Frame,
    /// Drawn over the top of the pixel art.
    bar: Option<Bar>,
    /// For timing the drawing; none measures nothing.
    clock: Option<fn() -> Duration>,
    stats: Stats,
}

impl<D> Screen<D>
where
    D: DrawTarget<Color = Rgb565>,
    D::Error: Debug,
{
    /// Takes over an initialised panel and clears it.
    pub fn new(mut panel: D) -> Result<Self, D::Error> {
        panel.clear(Rgb565::BLACK)?;
        Ok(Self {
            panel,
            status: Status::default(),
            shown: Default::default(),
            stale: false,
            low_battery: false,
            art: false,
            drawn: Frame::new(),
            drawn_valid: false,
            next: Frame::new(),
            bar: None,
            clock: None,
            stats: Stats::default(),
        })
    }

    /// Times frames with `clock` from now on.
    pub fn set_clock(&mut self, clock: fn() -> Duration) {
        self.clock = Some(clock);
    }

    /// The counts since the last call.
    pub fn take_stats(&mut self) -> Stats {
        core::mem::take(&mut self.stats)
    }

    /// For shutting the panel down before sleep. Nothing is drawn after that:
    /// what is on it is no longer tracked.
    pub fn panel_mut(&mut self) -> &mut D {
        &mut self.panel
    }

    /// The status texts, whether or not they are on the panel right now.
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// True while the pixel art is showing instead of the status screen.
    pub fn showing_art(&self) -> bool {
        self.art
    }

    pub fn set(&mut self, line: Line, text: &str) {
        let field = match line {
            Line::Title => &mut self.status.title,
            Line::Boot => &mut self.status.boot,
            Line::Wifi => &mut self.status.wifi,
            Line::Battery => &mut self.status.battery,
            Line::Power => &mut self.status.power,
            Line::Fido => &mut self.status.fido,
            Line::Detail => &mut self.status.detail,
        };
        if field != text {
            text.clone_into(field);
            self.stale = true;
            self.draw_status();
        }
    }

    /// Draws the battery line as a warning.
    pub fn set_low_battery(&mut self, low: bool) {
        if self.low_battery != low {
            self.low_battery = low;
            // Redrawn even where the text stays.
            for shown in &mut self.shown[BATTERY_ROWS] {
                *shown = String::from("\0");
            }
            self.stale = true;
            self.draw_status();
        }
    }

    pub fn set_device(&mut self, lines: &[String]) {
        if self.status.device != lines {
            self.status.device = lines.to_vec();
            self.stale = true;
            self.draw_status();
        }
    }

    /// Forgets the device and what it answered.
    pub fn clear_device(&mut self) {
        self.set(Line::Fido, "");
        self.set_device(&[]);
    }

    /// The status bar over the pixel art from the next frame on. The status
    /// screen has no room for it.
    pub fn set_bar(&mut self, bar: Bar) {
        self.bar = Some(bar);
    }

    /// What [`Screen::set_bar`] was last given.
    pub fn bar(&self) -> Option<Bar> {
        self.bar
    }

    /// Draws a frame of pixel art in place of the status screen. Text set
    /// meanwhile is kept for [`Screen::show_status`].
    pub fn show_scene(&mut self, scene: Scene, tick: u32) {
        self.paint(true, |frame| frame.render(scene, tick));
    }

    /// [`Screen::show_scene`] for what is really going on.
    pub fn show_live(&mut self, shot: Shot) {
        self.paint(true, |frame| {
            frame.render_live(shot.scene, shot.tick, shot.done, shot.powered);
        });
    }

    /// [`Screen::show_scene`] for anything drawn on the pixel grid. `draw` must
    /// cover the whole frame, and leave
    /// the top [`bar::ROWS`](crate::bar::ROWS) rows to the status bar. Not
    /// counted in [`Stats`].
    pub fn show_frame(&mut self, draw: impl FnOnce(&mut Frame)) {
        self.paint(false, draw);
    }

    /// Draws one frame of pixel art, counting it in [`Stats`] if `animation`.
    fn paint(&mut self, animation: bool, draw: impl FnOnce(&mut Frame)) {
        if !self.art {
            self.art = true;
            self.drawn_valid = false;
        }
        let clock = self.clock;
        let started = clock.map(|now| now());
        draw(&mut self.next);
        if let Some(bar) = self.bar {
            bar.draw(&mut self.next);
        }
        match self.draw_frame() {
            Ok(0) => {}
            Ok(_) if !animation => {}
            Ok(sent) => {
                self.stats.frames += 1;
                let took = clock
                    .zip(started)
                    .map_or(Duration::ZERO, |(now, at)| now().saturating_sub(at));
                let slowest = if sent >= WIDTH * HEIGHT / 2 {
                    &mut self.stats.slowest_large
                } else {
                    &mut self.stats.slowest_small
                };
                *slowest = (*slowest).max(took);
            }
            Err(e) => {
                log::warn!("display: {e:?}");
                // The panel is in an unknown state: redraw it all next time.
                self.drawn_valid = false;
            }
        }
    }

    /// Puts the status screen back and finishes any row that failed to draw,
    /// so call it on every pass to retry after an error.
    pub fn show_status(&mut self) {
        if self.art {
            if let Err(e) = self.panel.clear(Rgb565::BLACK) {
                log::warn!("display: {e:?}");
                return;
            }
            self.art = false;
            self.shown = Default::default();
            self.stale = true;
        }
        self.draw_status();
    }

    /// Sends the changes between `drawn` and `next` to the panel. Returns how
    /// many grid pixels that was.
    fn draw_frame(&mut self) -> Result<usize, D::Error> {
        let mut sent = 0;
        if self.drawn_valid {
            for area in self.next.areas(&self.drawn) {
                sent += area.rows.len() * area.columns.len();
                blit(&mut self.panel, &self.next, area)?;
            }
        } else {
            let all = Area {
                rows: 0..HEIGHT,
                columns: 0..WIDTH,
            };
            sent = WIDTH * HEIGHT;
            blit(&mut self.panel, &self.next, all)?;
        }
        core::mem::swap(&mut self.drawn, &mut self.next);
        self.drawn_valid = true;
        Ok(sent)
    }

    /// Draws the status rows that differ from those on the panel. Does nothing
    /// while the pixel art is showing.
    fn draw_status(&mut self) {
        if self.art || !self.stale {
            return;
        }
        let style = MonoTextStyleBuilder::new()
            .font(&FONT_10X20)
            .text_color(Rgb565::WHITE)
            .background_color(Rgb565::BLACK)
            .build();
        self.stale = false;
        for (row, (text, shown)) in (0..).zip(self.status.rows().into_iter().zip(&mut self.shown)) {
            if *shown == text {
                continue;
            }
            let mut style = style;
            if self.low_battery && BATTERY_ROWS.contains(&(row as usize)) {
                style.text_color = Some(Rgb565::RED);
            }
            // Padded, so that drawing overwrites the previous text.
            let padded = format!("{text:<COLUMNS$}");
            let origin = Point::new(4, row * LINE_HEIGHT);
            match Text::with_baseline(&padded, origin, style, Baseline::Top).draw(&mut self.panel) {
                Ok(_) => *shown = text,
                Err(e) => {
                    log::warn!("display: {e:?}");
                    self.stale = true;
                }
            }
        }
    }
}

/// Draws part of the grid, each grid pixel as a square on the panel, in one
/// transfer.
fn blit<D: DrawTarget<Color = Rgb565>>(
    panel: &mut D,
    frame: &Frame,
    area: Area,
) -> Result<(), D::Error> {
    let Area { rows, columns } = area;
    let rectangle = Rectangle::new(
        Point::new((columns.start * SCALE) as i32, (rows.start * SCALE) as i32),
        Size::new((columns.len() * SCALE) as u32, (rows.len() * SCALE) as u32),
    );
    let colors = rows.flat_map(|y| {
        let line = frame.row(y)[columns.clone()].iter().flat_map(|ink: &Ink| {
            let (r, g, b) = ink.rgb();
            core::iter::repeat_n(Rgb565::new(r >> 3, g >> 2, b >> 3), SCALE)
        });
        core::iter::repeat_n(line, SCALE).flatten()
    });
    panel.fill_contiguous(&rectangle, colors)
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use core::convert::Infallible;

    use super::*;

    /// A panel that keeps its pixels.
    struct Panel(Vec<Rgb565>);

    impl OriginDimensions for Panel {
        fn size(&self) -> Size {
            Size::new(PANEL_WIDTH, PANEL_HEIGHT)
        }
    }

    impl DrawTarget for Panel {
        type Color = Rgb565;
        type Error = Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Infallible>
        where
            I: IntoIterator<Item = Pixel<Rgb565>>,
        {
            for Pixel(at, color) in pixels {
                if self.bounding_box().contains(at) {
                    self.0[at.y as usize * PANEL_WIDTH as usize + at.x as usize] = color;
                }
            }
            Ok(())
        }
    }

    fn screen() -> Screen<Panel> {
        let pixels = vec![Rgb565::BLACK; (PANEL_WIDTH * PANEL_HEIGHT) as usize];
        Screen::new(Panel(pixels)).unwrap()
    }

    #[test]
    fn sending_only_the_changes_gives_the_same_picture() {
        let mut moving = screen();
        for scene in Scene::ALL {
            for tick in 0..24 {
                moving.show_scene(scene, tick);
                let mut fresh = screen();
                fresh.show_scene(scene, tick);
                assert!(moving.panel.0 == fresh.panel.0, "{scene:?} {tick}");
            }
        }
    }

    #[test]
    fn frames_are_counted_only_when_something_is_sent() {
        let mut screen = screen();
        screen.show_scene(Scene::Idle, 0);
        screen.show_scene(Scene::Idle, 0);
        assert_eq!(screen.take_stats().frames, 1);
        assert_eq!(screen.take_stats(), Stats::default());
    }

    #[test]
    fn menu_and_prompt_frames_are_not_counted() {
        let mut screen = screen();
        // As a PIN pad does on each digit.
        for ink in [Ink::Ok, Ink::Bad, Ink::Gold] {
            screen.show_frame(|frame| frame.fill(ink));
        }
        assert_eq!(screen.take_stats(), Stats::default());
        // The animation that follows is.
        screen.show_scene(Scene::Idle, 0);
        assert_eq!(screen.take_stats().frames, 1);
    }
}
