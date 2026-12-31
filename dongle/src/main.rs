//! Dongle firmware: a FIDO HID device on the ESP32-S3's USB OTG port.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]

#[cfg(feature = "dev")]
mod dev;

use bridge_core::ctaphid::{Report, FRAME_TIMEOUT_MS, REPORT_LEN};
use dongle::fido::{Responder, REPORT_DESCRIPTOR};
use embassy_executor::Spawner;
use embassy_time::{with_timeout, Duration};
use embassy_usb::class::hid::device::{
    Config as HidConfig, HidReader, HidReaderWriter, HidWriter, State as HidState,
};
use embassy_usb::class::hid::{HidBootProtocol, HidSubclass};
use embassy_usb::Builder;
use esp_hal::clock::CpuClock;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::usb::otg::embassy_usb_device::{Config as DriverConfig, Driver};
use esp_hal::usb::otg::Usb;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

/// pid.codes test identifiers: fine for development, not for distribution.
const USB_VID: u16 = 0x1209;
const USB_PID: u16 = 0x0001;
/// macOS names the serial port after this: `/dev/cu.usbmodemFL01*`.
const USB_SERIAL: &str = "FL01";

/// A computer that stops reading must not stall the dongle.
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[cfg(not(feature = "dev"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    esp_hal::system::software_reset()
}

#[esp_rtos::main]
async fn main(_spawner: Spawner) {
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));

    // Does not return when the flasher was asked for.
    #[cfg(feature = "dev")]
    dev::on_boot();

    let timers = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timers.timer0);

    // D+ is GPIO20 and D- is GPIO19.
    let usb = Usb::new_fs(peripherals.USB_FS, peripherals.GPIO20, peripherals.GPIO19);
    static EP_OUT: StaticCell<[u8; 512]> = StaticCell::new();
    let driver = Driver::new(usb, EP_OUT.init([0; 512]), DriverConfig::default());

    let mut config = embassy_usb::Config::new(USB_VID, USB_PID);
    config.manufacturer = Some("fido-link");
    config.product = Some("fido-link dongle");
    config.serial_number = Some(USB_SERIAL);

    static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESCRIPTOR: StaticCell<[u8; 64]> = StaticCell::new();
    static CONTROL_BUF: StaticCell<[u8; 64]> = StaticCell::new();
    static HID_STATE: StaticCell<HidState> = StaticCell::new();
    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESCRIPTOR.init([0; 256]),
        BOS_DESCRIPTOR.init([0; 64]),
        &mut [],
        CONTROL_BUF.init([0; 64]),
    );

    // The FIDO interface comes first, so it keeps its number in both builds.
    let hid = HidReaderWriter::<_, REPORT_LEN, REPORT_LEN>::new(
        &mut builder,
        HID_STATE.init(HidState::new()),
        HidConfig {
            report_descriptor: REPORT_DESCRIPTOR,
            request_handler: None,
            poll_ms: 5,
            max_packet_size: REPORT_LEN as u16,
            hid_subclass: HidSubclass::No,
            hid_boot_protocol: HidBootProtocol::None,
            interface_name: None,
        },
    );
    let (reader, writer) = hid.split();

    #[cfg(feature = "dev")]
    let console = dev::Console::new(&mut builder);

    let mut device = builder.build();

    #[cfg(not(feature = "dev"))]
    embassy_futures::join::join(device.run(), fido(reader, writer)).await;

    #[cfg(feature = "dev")]
    embassy_futures::join::join4(
        device.run(),
        fido(reader, writer),
        console.run(),
        dev::mark_healthy(),
    )
    .await;
}

async fn fido<'d>(
    mut reader: HidReader<'d, Driver<'d>, REPORT_LEN>,
    mut writer: HidWriter<'d, Driver<'d>, REPORT_LEN>,
) -> ! {
    let mut responder = Responder::new();
    let mut report: Report = [0; REPORT_LEN];
    loop {
        reader.ready().await;
        // Dropping a read of one packet loses nothing.
        let read = reader.read(&mut report);
        let read = if responder.receiving() {
            with_timeout(Duration::from_millis(FRAME_TIMEOUT_MS.into()), read).await
        } else {
            Ok(read.await)
        };
        match read {
            Ok(Ok(REPORT_LEN)) => {
                for reply in responder.handle(&report) {
                    if !send(&mut writer, &reply).await {
                        break;
                    }
                }
            }
            // Short reports and disabled endpoints: wait for the next one.
            Ok(_) => {}
            Err(_) => {
                if let Some(reply) = responder.timeout() {
                    send(&mut writer, &reply).await;
                }
            }
        }
    }
}

async fn send<'d>(writer: &mut HidWriter<'d, Driver<'d>, REPORT_LEN>, report: &Report) -> bool {
    matches!(
        with_timeout(WRITE_TIMEOUT, writer.write(report)).await,
        Ok(Ok(()))
    )
}
