//! ST7796 panel set-up, portrait. What is drawn on it is in
//! `key_unit_logic::screen`.

use std::error::Error;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use embedded_hal::spi::{ErrorType, Operation, SpiDevice};
use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver};
use esp_idf_svc::hal::interrupt;
use esp_idf_svc::hal::spi::config::{Config, DriverConfig};
use esp_idf_svc::hal::spi::{Dma, SpiDeviceDriver, SpiDriver, SPI2};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::sys::EspError;
use key_unit_logic::scene::{Area, Frame, SCALE};
use key_unit_logic::screen::{self, PANEL_HEIGHT, PANEL_WIDTH};
use key_unit_logic::settings::{backlight_level, BACKLIGHT_LEVELS};
use log::{info, warn};
use mipidsi::interface::{Interface, SpiError, SpiInterface};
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

/// Microseconds spent in SPI writes, wrapping. Only for timing.
static BUS_US: AtomicU32 = AtomicU32::new(0);

fn bus_time() -> Duration {
    Duration::from_micros(BUS_US.load(Ordering::Relaxed).into())
}

/// The panel's SPI device, timing what it does.
pub struct Timed(SpiDeviceDriver<'static, SpiDriver<'static>>);

impl Timed {
    fn time<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let started = crate::uptime();
        let result = run(self);
        let took = crate::uptime().saturating_sub(started);
        BUS_US.fetch_add(took.as_micros() as u32, Ordering::Relaxed);
        result
    }
}

impl ErrorType for Timed {
    type Error = <SpiDeviceDriver<'static, SpiDriver<'static>> as ErrorType>::Error;
}

impl SpiDevice for Timed {
    fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), Self::Error> {
        self.time(|spi| SpiDevice::transaction(&mut spi.0, operations))
    }

    fn write(&mut self, buffer: &[u8]) -> Result<(), Self::Error> {
        self.time(|spi| SpiDevice::write(&mut spi.0, buffer))
    }
}

type Bus = SpiInterface<'static, Timed, PinDriver<'static, Output>>;
type Panel = mipidsi::Display<Bus, ST7796, PinDriver<'static, Output>>;

type PanelError = SpiError<
    <Timed as ErrorType>::Error,
    <PinDriver<'static, Output> as embedded_hal::digital::ErrorType>::Error,
>;

/// Sends part of a frame as the panel's own bytes: going through a colour per
/// pixel took more than twice as long as the bus.
fn blit(panel: &mut Panel, frame: &Frame, area: Area) -> Result<(), PanelError> {
    let (x, y) = (area.columns.start * SCALE, area.rows.start * SCALE);
    let (right, bottom) = (area.columns.end * SCALE - 1, area.rows.end * SCALE - 1);
    // Sets the window and starts the memory write, with no pixels yet.
    panel.set_pixels(
        x as u16,
        y as u16,
        right as u16,
        bottom as u16,
        core::iter::empty(),
    )?;
    // SAFETY: only pixel data, which the write just started takes. The
    // controller's state is not changed behind mipidsi's back.
    let bus = unsafe { panel.dcs() };
    bus.send_pixels(frame.wire(area))
}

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
    let interface = SpiInterface::new(Timed(device), PinDriver::output(dc)?, buffer);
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
    screen.set_bus_time(bus_time);
    screen.set_blit(blit);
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
