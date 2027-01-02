//! ST7796 panel set-up, portrait. What is drawn on it is in
//! `key_unit_logic::screen`.

use std::error::Error;

use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver};
use esp_idf_svc::hal::interrupt;
use esp_idf_svc::hal::spi::config::{Config, DriverConfig};
use esp_idf_svc::hal::spi::{Dma, SpiDeviceDriver, SpiDriver, SPI2};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::sys::EspError;
use key_unit_logic::screen::{self, PANEL_HEIGHT, PANEL_WIDTH};
use key_unit_logic::settings::{backlight_level, BACKLIGHT_LEVELS};
use log::{info, warn};
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation};
use mipidsi::Builder;

use crate::sleep;

/// The panel's SPI clock: what LilyGO's own set-up for this board uses
/// (`SPI_FREQUENCY 40000000` in
/// `lib/TFT_eSPI/User_Setups/Setup214_LilyGo_T_Display_S3_Pro.h` of
/// github.com/Xinyuan-LilyGO/T-Display-S3-Pro). The ST7796 datasheet promises
/// less, so nothing here supports going higher.
const SPI_HZ: u32 = 40_000_000;
/// Pixels gathered for one DMA transfer, from internal memory. A full redraw is
/// 52 of these. Without DMA the driver sends 64 bytes at a time.
const SPI_BUFFER: usize = 4096;

/// Matches TFT_eSPI rotation 0 (MADCTL: MX only).
const PORTRAIT: Orientation = Orientation::new().flip_horizontal();

type Panel = mipidsi::Display<
    SpiInterface<'static, SpiDeviceDriver<'static, SpiDriver<'static>>, PinDriver<'static, Output>>,
    ST7796,
    PinDriver<'static, Output>,
>;

pub type Screen = screen::Screen<Panel>;

/// The backlight, on for as long as it is held.
///
/// The V1.1 board drives it with a constant current chip that counts pulses on
/// this pin, as LilyGO's `AdjustBacklight` example does: a rising edge from off
/// is full brightness, each further pulse steps down one of 16 levels, and 3 ms
/// low is off. On a V1.0 board the pin is the LED's own, where the same signal
/// gives only on and off. **Not verified on either.**
pub struct Backlight {
    pin: PinDriver<'static, Output>,
}

impl Backlight {
    /// In percent; 0 is off.
    pub fn set(&mut self, percent: u8) -> Result<(), EspError> {
        let level = backlight_level(percent);
        // Always from off, so that the chip's count cannot drift from ours.
        self.pin.set_low()?;
        Ets::delay_ms(3);
        if level == 0 {
            return Ok(());
        }
        self.pin.set_high()?;
        Ets::delay_us(30);
        // Uninterrupted: a low stretched to 3 ms would switch it off.
        interrupt::free(|| {
            for _ in level..BACKLIGHT_LEVELS {
                self.pin.set_low()?;
                Ets::delay_us(1);
                self.pin.set_high()?;
                Ets::delay_us(1);
            }
            Ok(())
        })
    }
}

/// For deep sleep: the panel in sleep-in and the backlight low.
pub fn sleep(screen: &mut Screen, backlight: &mut Backlight) {
    if let Err(e) = screen.panel_mut().sleep(&mut Ets) {
        warn!("display sleep: {e:?}");
    }
    if let Err(e) = backlight.set(0) {
        warn!("backlight: {e}");
    }
}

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
        &DriverConfig::new().dma(Dma::Auto(SPI_BUFFER)),
        &Config::new().baudrate(Hertz(SPI_HZ)),
    )?;
    // Allocated once and kept for the life of the program.
    let buffer = Box::leak(vec![0u8; SPI_BUFFER].into_boxed_slice());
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
    let mut screen = Screen::new(panel).map_err(|e| format!("display clear: {e:?}"))?;
    screen.set_clock(crate::uptime);
    info!("display: SPI {SPI_HZ} Hz, DMA buffer {SPI_BUFFER} bytes");

    // Full brightness until the stored setting is applied.
    let mut backlight = Backlight {
        pin: PinDriver::output(backlight)?,
    };
    // Held low if the board slept.
    backlight.pin.set_low()?;
    sleep::release_output(sleep::BACKLIGHT_PIN);
    backlight.set(100)?;

    Ok((screen, backlight))
}
