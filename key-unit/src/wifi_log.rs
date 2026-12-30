//! Logs over UDP, for lack of a USB-UART adapter. Lines are also printed to the
//! console, which works until the USB host takes over the port.
//!
//! Credentials come from the build environment (`WIFI_SSID`, `WIFI_PASS`, and
//! optionally `LOG_ADDR`) and are never committed. Only boot state and USB
//! descriptors are logged; this must not carry report payloads.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::EspError;
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi};
use log::{LevelFilter, Log, Metadata, Record};

const SSID: Option<&str> = option_env!("WIFI_SSID");
const PASSWORD: Option<&str> = option_env!("WIFI_PASS");
const LOG_ADDR: Option<&str> = option_env!("LOG_ADDR");
const DEFAULT_LOG_ADDR: &str = "255.255.255.255:5555";

/// Lines kept while WiFi is not up; the oldest are dropped.
const QUEUE_LINES: usize = 64;
const RETRY: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum WifiError {
    Esp(EspError),
    Credentials,
    Thread,
}

impl From<EspError> for WifiError {
    fn from(e: EspError) -> Self {
        WifiError::Esp(e)
    }
}

impl std::fmt::Display for WifiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WifiError::Esp(e) => e.fmt(f),
            WifiError::Credentials => f.write_str("SSID or password too long"),
            WifiError::Thread => f.write_str("no memory for thread"),
        }
    }
}

static QUEUE: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

static CONNECTED: AtomicBool = AtomicBool::new(false);

struct Logger;

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("{} {}: {}", record.level(), record.target(), record.args());
        println!("{line}");
        if SSID.is_some() {
            if let Ok(mut queue) = QUEUE.lock() {
                if queue.len() == QUEUE_LINES {
                    queue.pop_front();
                }
                queue.push_back(line);
            }
        }
    }

    fn flush(&self) {}
}

pub fn init_logger() {
    static LOGGER: Logger = Logger;
    // Only fails if a logger is already set, and this is the first call.
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}

/// Screen line, or `None` to leave a start-up error showing.
pub fn status() -> Option<&'static str> {
    match SSID {
        None => Some("WiFi log off (built without WIFI_SSID)"),
        Some(_) if CONNECTED.load(Ordering::Relaxed) => Some("WiFi up: logging over UDP"),
        Some(_) => None,
    }
}

/// Starts the thread that connects and sends.
pub fn start(
    modem: Modem<'static>,
    events: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
) -> Result<(), WifiError> {
    let Some(ssid) = SSID else {
        return Ok(());
    };
    let (Ok(ssid), Ok(password)) = (ssid.try_into(), PASSWORD.unwrap_or("").try_into()) else {
        return Err(WifiError::Credentials);
    };
    let config = Configuration::Client(ClientConfiguration {
        ssid,
        password,
        ..Default::default()
    });
    let mut wifi = BlockingWifi::wrap(EspWifi::new(modem, events.clone(), Some(nvs))?, events)?;
    wifi.set_configuration(&config)?;
    wifi.start()?;

    std::thread::Builder::new()
        .stack_size(6144)
        .spawn(move || send_loop(wifi))
        .map_err(|_| WifiError::Thread)?;
    Ok(())
}

fn send_loop(mut wifi: BlockingWifi<EspWifi<'static>>) {
    let address = LOG_ADDR.unwrap_or(DEFAULT_LOG_ADDR);
    let mut socket = None;
    loop {
        let up = wifi.is_up().unwrap_or(false);
        CONNECTED.store(up, Ordering::Relaxed);
        if !up {
            socket = None;
            // Both calls time out inside `BlockingWifi`.
            if let Err(e) = wifi.connect().and_then(|()| wifi.wait_netif_up()) {
                println!("WiFi connect: {e}");
                let _ = wifi.disconnect();
                std::thread::sleep(RETRY);
                continue;
            }
        }
        if socket.is_none() {
            socket = UdpSocket::bind("0.0.0.0:0")
                .and_then(|s| {
                    s.set_broadcast(true)?;
                    Ok(s)
                })
                .ok();
        }
        if let Some(socket) = &socket {
            while let Some(line) = QUEUE.lock().ok().and_then(|mut q| q.pop_front()) {
                // Logging is best effort; a lost line is not retried.
                let _ = socket.send_to(format!("{line}\n").as_bytes(), address);
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
