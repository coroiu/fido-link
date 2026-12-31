//! Development builds: logs and commands on a USB serial port, and handing USB
//! back to the flasher.
//!
//! Once USB OTG runs, the built-in serial/JTAG controller (which `espflash`
//! uses) is off the pins. `bootloader` restarts the dongle without starting OTG
//! and reconnects that controller, so `espflash` can reset the chip into
//! download mode itself. Setting the ROM's force-download bit instead would
//! survive `espflash`'s reset and need the RESET button.

use core::fmt::Write;
use core::sync::atomic::Ordering;

use dongle::console::{ConsoleCommand, Cut, LineReader, OUTPUT_PREFIX};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Instant, Timer};
use embassy_usb::class::cdc_acm::device::{CdcAcmClass, Config as CdcConfig, State};
use embassy_usb::Builder;
use esp_hal::delay::Delay;
use esp_hal::peripherals::{LPWR, USB_DEVICE};
use esp_hal::system::software_reset;
use esp_hal::time::Duration;
use esp_hal::usb::otg::embassy_usb_device::Driver;
use portable_atomic::{AtomicU32, AtomicU8};
use static_cell::StaticCell;

const PACKET: usize = 64;
/// How long the flasher has before the dongle starts normally again.
const FLASH_WINDOW_SECS: u64 = 120;
/// This many panics without a healthy run in between opens the flash window.
const PANIC_LIMIT: u32 = 3;
const HEALTHY_AFTER_SECS: u64 = 10;
const FLASH_REQUESTED: u32 = 0xF1A5_4B00;
const PANIC_RECORDED: u32 = 0x9A11_C000;

// Kept across software resets, cleared on power-up.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static BOOT_REQUEST: AtomicU32 = AtomicU32::new(0);
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static PANIC_MARK: AtomicU32 = AtomicU32::new(0);
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static PANIC_COUNT: AtomicU32 = AtomicU32::new(0);
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static PANIC_TEXT: [AtomicU8; 96] = [const { AtomicU8::new(0) }; 96];

type Line = heapless::String<128>;
/// Lines waiting for the computer. When full, new lines are dropped.
static LINES: Channel<CriticalSectionRawMutex, Line, 32> = Channel::new();

struct SerialLogger;

impl log::Log for SerialLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let mut line = Line::new();
        // A line that does not fit is cut short.
        let _ = write!(
            Cut(&mut line),
            "{} {} {}",
            char::from(OUTPUT_PREFIX),
            record.level(),
            record.args()
        );
        let _ = LINES.try_send(line);
    }

    fn flush(&self) {}
}

/// Call first thing after `esp_hal::init`.
pub fn on_boot() {
    let asked = BOOT_REQUEST.swap(0, Ordering::SeqCst) == FLASH_REQUESTED;
    let crash_loop = PANIC_MARK.load(Ordering::SeqCst) == PANIC_RECORDED
        && PANIC_COUNT.load(Ordering::SeqCst) >= PANIC_LIMIT;
    if asked || crash_loop {
        PANIC_COUNT.store(0, Ordering::SeqCst);
        flash_window();
    }

    // Fails only if a logger is already set.
    if log::set_logger(&SerialLogger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    log::info!("dongle {} started", env!("CARGO_PKG_VERSION"));
    log_last_panic();
}

/// Puts the serial/JTAG controller back on the USB pins and waits for `espflash`
/// to reset the chip. Restarts normally if nothing does.
fn flash_window() -> ! {
    let delay = Delay::new();
    // Undo the OTG PHY selection, which survives a software reset.
    LPWR::regs().usb_conf().modify(|_, w| {
        w.sw_hw_usb_phy_sel().clear_bit();
        w.sw_usb_phy_sel().clear_bit()
    });
    // `esp_hal::init` detached the controller. Stay detached long enough for
    // the computer to notice, then attach.
    delay.delay(Duration::from_millis(200));
    USB_DEVICE::regs().conf0().modify(|_, w| {
        w.phy_sel().clear_bit();
        w.pad_pull_override().clear_bit();
        w.dp_pullup().set_bit();
        w.usb_pad_enable().set_bit()
    });
    delay.delay(Duration::from_secs(FLASH_WINDOW_SECS));
    software_reset()
}

/// Running this long means the build is not crash-looping.
pub async fn mark_healthy() {
    Timer::after_secs(HEALTHY_AFTER_SECS).await;
    PANIC_COUNT.store(0, Ordering::SeqCst);
}

fn log_last_panic() {
    if PANIC_MARK.swap(0, Ordering::SeqCst) != PANIC_RECORDED {
        return;
    }
    let mut text = [0; PANIC_TEXT.len()];
    for (out, byte) in text.iter_mut().zip(&PANIC_TEXT) {
        *out = byte.load(Ordering::Relaxed);
    }
    let len = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    let text = match core::str::from_utf8(&text[..len]) {
        Ok(text) => text,
        Err(e) => core::str::from_utf8(&text[..e.valid_up_to()]).unwrap_or(""),
    };
    log::error!("restarted after a panic: {}", text);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut text = heapless::String::<96>::new();
    if let Some(at) = info.location() {
        // The file name alone, so that the message still fits.
        let file = at.file().rsplit('/').next().unwrap_or("");
        let _ = write!(Cut(&mut text), "{}:{} ", file, at.line());
    }
    let _ = write!(Cut(&mut text), "{}", info.message());
    for (i, slot) in PANIC_TEXT.iter().enumerate() {
        slot.store(*text.as_bytes().get(i).unwrap_or(&0), Ordering::Relaxed);
    }
    let count = PANIC_COUNT.load(Ordering::SeqCst);
    PANIC_COUNT.store(count.saturating_add(1), Ordering::SeqCst);
    PANIC_MARK.store(PANIC_RECORDED, Ordering::SeqCst);
    software_reset()
}

/// The CDC serial interface.
pub struct Console<'d> {
    class: CdcAcmClass<'d, Driver<'d>>,
}

impl Console<'static> {
    pub fn new(builder: &mut Builder<'static, Driver<'static>>) -> Self {
        static STATE: StaticCell<State> = StaticCell::new();
        let class = CdcAcmClass::new(builder, STATE.init(State::new()), CdcConfig::new());
        Self { class }
    }
}

impl<'d> Console<'d> {
    pub async fn run(self) {
        let (mut sender, mut receiver) = self.class.split();
        let output = async {
            loop {
                sender.wait_connection().await;
                let line = LINES.receive().await;
                for chunk in line.as_bytes().chunks(PACKET - 1).chain([&b"\r\n"[..]]) {
                    // A disconnect loses the line; the loop waits again.
                    if sender.write_packet(chunk).await.is_err() {
                        break;
                    }
                }
            }
        };
        let input = async {
            let mut reader = LineReader::new();
            let mut packet = [0; PACKET];
            loop {
                receiver.wait_connection().await;
                let Ok(len) = receiver.read_packet(&mut packet).await else {
                    continue;
                };
                for command in packet.iter().take(len).filter_map(|&b| reader.push(b)) {
                    run_command(command).await;
                }
            }
        };
        embassy_futures::join::join(output, input).await;
    }
}

async fn run_command(command: ConsoleCommand) {
    match command {
        ConsoleCommand::Help => log::info!("commands: help, info, reset, bootloader"),
        ConsoleCommand::Info => {
            log::info!(
                "dongle {}, up {} s",
                env!("CARGO_PKG_VERSION"),
                Instant::now().as_secs()
            );
            #[cfg(feature = "plaintext-link")]
            crate::ble::log_link();
        }
        ConsoleCommand::Reset => software_reset(),
        ConsoleCommand::Bootloader => {
            BOOT_REQUEST.store(FLASH_REQUESTED, Ordering::SeqCst);
            log::info!("handing USB to the flasher for {} s", FLASH_WINDOW_SECS);
            Timer::after_millis(100).await;
            software_reset()
        }
        ConsoleCommand::Unknown => log::warn!("unknown command; try help"),
    }
}
