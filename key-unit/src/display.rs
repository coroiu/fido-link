//! ST7796 panel set-up, portrait. What is drawn on it is in
//! `key_unit_logic::screen`.

use std::error::Error;

use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver};
use esp_idf_svc::hal::spi::config::{Config, DriverConfig};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver, SPI2};
use esp_idf_svc::hal::units::Hertz;
use key_unit_logic::screen::{self, PANEL_HEIGHT, PANEL_WIDTH};
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation};
use mipidsi::Builder;

/// Matches TFT_eSPI rotation 0 (MADCTL: MX only).
const PORTRAIT: Orientation = Orientation::new().flip_horizontal();

type Panel = mipidsi::Display<
    SpiInterface<'static, SpiDeviceDriver<'static, SpiDriver<'static>>, PinDriver<'static, Output>>,
    ST7796,
    PinDriver<'static, Output>,
>;

pub type Screen = screen::Screen<Panel>;

/// Keeps the backlight on for as long as it is held.
pub type Backlight = PinDriver<'static, Output>;

pub fn new(
    spi: SPI2<'static>,
    sclk: AnyIOPin<'static>,
    mosi: AnyIOPin<'static>,
    cs: AnyIOPin<'static>,
    dc: AnyIOPin<'static>,
    reset: AnyIOPin<'static>,
    backlight: AnyIOPin<'static>,
) -> Result<(Screen, Backlight), Box<dyn Error>> {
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
    let panel = Builder::new(ST7796, interface)
        .reset_pin(PinDriver::output(reset)?)
        .display_size(PANEL_WIDTH as u16, PANEL_HEIGHT as u16)
        .display_offset(49, 0)
        .color_order(ColorOrder::Bgr)
        .invert_colors(ColorInversion::Inverted)
        .orientation(PORTRAIT)
        .init(&mut Ets)
        .map_err(|e| format!("display init: {e:?}"))?;
    let screen = Screen::new(panel).map_err(|e| format!("display clear: {e:?}"))?;

    // High is full brightness on both board revisions.
    let mut backlight = PinDriver::output(backlight)?;
    backlight.set_high()?;

    Ok((screen, backlight))
}
