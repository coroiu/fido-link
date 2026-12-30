//! ST7796 status screen: fixed text lines, redrawn only when they change.

use std::error::Error;

use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyleBuilder;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Baseline, Text};
use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver};
use esp_idf_svc::hal::spi::config::{Config, DriverConfig};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver, SPI2};
use esp_idf_svc::hal::units::Hertz;
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};
use mipidsi::Builder;

const COLUMNS: usize = 47;
const LINE_HEIGHT: i32 = 20;
/// 222 pixel high screen.
const ROWS: usize = 11;
const DEVICE_FIRST_ROW: usize = 5;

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
    lines: [String; ROWS],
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
            // Landscape; matches TFT_eSPI rotation 1 (MADCTL: MV only).
            .orientation(Orientation::new().rotate(Rotation::Deg90).flip_vertical())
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

    fn row(&mut self, row: usize, text: &str) {
        // Padded, so that drawing overwrites the previous text.
        let text = format!("{text:<COLUMNS$.COLUMNS$}");
        if self.lines[row] == text {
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
