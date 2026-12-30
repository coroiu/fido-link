//! ST7796 screen. Either the status screen (landscape, fixed text lines) or the
//! pixel art (portrait). Both redraw only what has changed.

use std::error::Error;

use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyleBuilder;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use embedded_graphics::text::{Baseline, Text};
use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver};
use esp_idf_svc::hal::spi::config::{Config, DriverConfig};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver, SPI2};
use esp_idf_svc::hal::units::Hertz;
use key_unit_logic::scene::{Frame, Ink, Scene, HEIGHT, SCALE};
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};
use mipidsi::Builder;

const COLUMNS: usize = 47;
const LINE_HEIGHT: i32 = 20;
/// 222 pixel high screen.
const ROWS: usize = 11;
const DEVICE_FIRST_ROW: usize = 5;

/// Matches TFT_eSPI rotation 1 (MADCTL: MV only).
const LANDSCAPE: Orientation = Orientation::new().rotate(Rotation::Deg90).flip_vertical();
/// Matches TFT_eSPI rotation 0 (MADCTL: MX only).
const PORTRAIT: Orientation = Orientation::new().flip_horizontal();

#[derive(Clone, Copy)]
pub enum Line {
    Title = 0,
    Boot = 1,
    Wifi = 2,
    Battery = 3,
    Power = 4,
    Detail = 10,
}

type Panel = mipidsi::Display<
    SpiInterface<'static, SpiDeviceDriver<'static, SpiDriver<'static>>, PinDriver<'static, Output>>,
    ST7796,
    PinDriver<'static, Output>,
>;

pub struct Screen {
    panel: Panel,
    /// The status text. On the panel unless the pixel art is showing.
    lines: [String; ROWS],
    art: bool,
    /// The pixel art on the panel, if `art` and `drawn_valid`.
    drawn: Frame,
    drawn_valid: bool,
    next: Frame,
    _backlight: PinDriver<'static, Output>,
}

impl Screen {
    pub fn new(
        spi: SPI2<'static>,
        sclk: AnyIOPin<'static>,
        mosi: AnyIOPin<'static>,
        cs: AnyIOPin<'static>,
        dc: AnyIOPin<'static>,
        reset: AnyIOPin<'static>,
        backlight: AnyIOPin<'static>,
    ) -> Result<Self, Box<dyn Error>> {
        let device = SpiDeviceDriver::new_single(
            spi,
            sclk,
            mosi,
            None::<AnyIOPin>,
            Some(cs),
            &DriverConfig::new(),
            &Config::new().baudrate(Hertz(40_000_000)),
        )?;
        // Allocated once and kept for the life of the program.
        let buffer = Box::leak(vec![0u8; 1024].into_boxed_slice());
        let interface = SpiInterface::new(device, PinDriver::output(dc)?, buffer);
        let mut panel = Builder::new(ST7796, interface)
            .reset_pin(PinDriver::output(reset)?)
            .display_size(222, 480)
            .display_offset(49, 0)
            .color_order(ColorOrder::Bgr)
            .invert_colors(ColorInversion::Inverted)
            .orientation(LANDSCAPE)
            .init(&mut Ets)
            .map_err(|e| format!("display init: {e:?}"))?;
        panel
            .clear(Rgb565::BLACK)
            .map_err(|e| format!("display clear: {e:?}"))?;

        // High is full brightness on both board revisions.
        let mut backlight = PinDriver::output(backlight)?;
        backlight.set_high()?;

        Ok(Self {
            panel,
            lines: Default::default(),
            art: false,
            drawn: Frame::new(),
            drawn_valid: false,
            next: Frame::new(),
            _backlight: backlight,
        })
    }

    pub fn set(&mut self, line: Line, text: &str) {
        self.row(line as usize, text);
    }

    pub fn set_device(&mut self, lines: &[String]) {
        let rows = DEVICE_FIRST_ROW..Line::Detail as usize;
        for (i, row) in rows.enumerate() {
            self.row(row, lines.get(i).map_or("", String::as_str));
        }
    }

    pub fn clear_device(&mut self) {
        self.set_device(&[]);
    }

    /// Draws a frame of pixel art in place of the status screen. Text set
    /// meanwhile is kept for [`Screen::show_status`].
    pub fn show_scene(&mut self, scene: Scene, tick: u32) {
        if !self.art {
            if let Err(e) = self.panel.set_orientation(PORTRAIT) {
                log::warn!("display: {e:?}");
                return;
            }
            self.art = true;
            self.drawn_valid = false;
        }
        self.next.render(scene, tick);
        if let Err(e) = self.draw_frame() {
            log::warn!("display: {e:?}");
            // The panel is in an unknown state: redraw it all next time.
            self.drawn_valid = false;
        }
    }

    /// Puts the status screen back. Does nothing if it is already showing, so
    /// it can be called on every pass to retry after an error.
    pub fn show_status(&mut self) {
        if !self.art {
            return;
        }
        let restored = self
            .panel
            .set_orientation(LANDSCAPE)
            .and_then(|()| self.panel.clear(Rgb565::BLACK));
        if let Err(e) = restored {
            log::warn!("display: {e:?}");
            return;
        }
        self.art = false;
        for (row, text) in std::mem::take(&mut self.lines).into_iter().enumerate() {
            self.row(row, &text);
        }
    }

    /// Sends the changes between `drawn` and `next` to the panel.
    fn draw_frame(&mut self) -> Result<(), Box<dyn Error>> {
        if self.drawn_valid {
            for span in self.next.changes(&self.drawn) {
                let pixels = &self.next.row(span.y)[span.start..span.end];
                blit(&mut self.panel, span.start, span.y, pixels)?;
            }
        } else {
            for y in 0..HEIGHT {
                blit(&mut self.panel, 0, y, self.next.row(y))?;
            }
        }
        std::mem::swap(&mut self.drawn, &mut self.next);
        self.drawn_valid = true;
        Ok(())
    }

    fn row(&mut self, row: usize, text: &str) {
        // Padded, so that drawing overwrites the previous text.
        let text = format!("{text:<COLUMNS$.COLUMNS$}");
        if self.lines[row] == text {
            return;
        }
        if self.art {
            self.lines[row] = text;
            return;
        }
        let style = MonoTextStyleBuilder::new()
            .font(&FONT_10X20)
            .text_color(Rgb565::WHITE)
            .background_color(Rgb565::BLACK)
            .build();
        let origin = Point::new(4, row as i32 * LINE_HEIGHT);
        match Text::with_baseline(&text, origin, style, Baseline::Top).draw(&mut self.panel) {
            Ok(_) => self.lines[row] = text,
            Err(e) => log::warn!("display: {e:?}"),
        }
    }
}

/// Draws part of one grid row, each grid pixel as a square on the panel.
fn blit(panel: &mut Panel, x: usize, y: usize, pixels: &[Ink]) -> Result<(), Box<dyn Error>> {
    let area = Rectangle::new(
        Point::new((x * SCALE) as i32, (y * SCALE) as i32),
        Size::new((pixels.len() * SCALE) as u32, SCALE as u32),
    );
    let line = pixels.iter().flat_map(|ink| {
        let (r, g, b) = ink.rgb();
        std::iter::repeat_n(Rgb565::new(r >> 3, g >> 2, b >> 3), SCALE)
    });
    let colors = std::iter::repeat_n(line, SCALE).flatten();
    panel
        .fill_contiguous(&area, colors)
        .map_err(|e| format!("{e:?}").into())
}
