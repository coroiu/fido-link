//! WiFi developer mode: sends the log over UDP and takes firmware updates over
//! TCP. Nothing here runs, and the radio stays off, unless the mode is on.
//!
//! The network is the one stored from the companion page, else `WIFI_SSID` and
//! `WIFI_PASS`. Those, `DEV_UPDATE_PUBKEY` and optionally `LOG_ADDR` come from
//! the build environment and are never committed.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use bridge_core::companion::Wifi;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::ota::EspOta;
use esp_idf_svc::sys::{self, EspError};
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};
use key_unit_logic::app::Net;
use key_unit_logic::devupdate::{self, parse_key, Hello, Served, Stream, VerifyingKey, PORT};
use key_unit_logic::wifi;
use log::{error, info, warn};

use crate::ota::{Running, Updater};
use crate::stack::{self, Watch};
use crate::{trial_note, uptime, wifi_log};

const SSID: Option<&str> = option_env!("WIFI_SSID");
const PASSWORD: Option<&str> = option_env!("WIFI_PASS");
const LOG_ADDR: Option<&str> = option_env!("LOG_ADDR");
const UPDATE_KEY: Option<&str> = option_env!("DEV_UPDATE_PUBKEY");
const DEFAULT_LOG_ADDR: &str = "255.255.255.255:5555";

const RETRY: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(200);
const ALIVE_PERIOD: Duration = Duration::from_secs(30);
/// One read or write of an update connection.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// A whole update, so that a trickling client cannot hold the listener.
const SESSION_LIMIT: Duration = Duration::from_secs(300);
/// Lets the last reply leave before the reboot.
const FLUSH: Duration = Duration::from_millis(500);
const CHUNK: usize = 4096;
/// Signature verification and hashing run on this thread.
const STACK: usize = 16 * 1024;
static STACK_WATCH: Watch = Watch::new("dev-net", STACK);

/// Zero until there is an address.
static IP: AtomicU32 = AtomicU32::new(0);
static LISTENING: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// Uptime in seconds when the network thread last made progress.
static BEAT: AtomicU32 = AtomicU32::new(0);

#[derive(Debug)]
pub enum Error {
    Esp(EspError),
    /// None stored, and built without `WIFI_SSID`.
    NoNetwork,
    Credentials,
    Thread,
}

impl From<EspError> for Error {
    fn from(e: EspError) -> Self {
        Error::Esp(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Esp(e) => e.fmt(f),
            Error::NoNetwork => f.write_str("no WiFi network set"),
            Error::Credentials => f.write_str("SSID or password too long"),
            Error::Thread => f.write_str("no memory for thread"),
        }
    }
}

/// What the control loop needs to know.
pub fn state() -> Net {
    let ip = IP.load(Ordering::Relaxed);
    Net {
        address: (ip != 0).then(|| Ipv4Addr::from(ip)),
        listening: LISTENING.load(Ordering::Relaxed),
        installed: INSTALLED.load(Ordering::Relaxed),
        last_beat: Duration::from_secs(BEAT.load(Ordering::Relaxed).into()),
    }
}

fn beat() {
    BEAT.store(uptime().as_secs() as u32, Ordering::Relaxed);
}

/// Starts the thread that connects, sends the log and serves updates.
pub fn start(
    modem: Modem<'static>,
    stored: Option<&Wifi>,
    nvs: EspDefaultNvsPartition,
    running: Running,
) -> Result<(), Error> {
    let Some((ssid, password)) = wifi::choose(stored, SSID, PASSWORD) else {
        return Err(Error::NoNetwork);
    };
    // The default, WPA2, is the weakest network joined: an open one has to be
    // asked for.
    let auth_method = if password.is_empty() {
        AuthMethod::None
    } else {
        AuthMethod::default()
    };
    let (Ok(ssid), Ok(password)) = (ssid.try_into(), password.try_into()) else {
        return Err(Error::Credentials);
    };
    let config = Configuration::Client(ClientConfiguration {
        ssid,
        password,
        auth_method,
        ..Default::default()
    });
    let events = EspSystemEventLoop::take()?;
    // Without NVS the driver keeps the SSID and password in RAM only.
    let mut wifi = BlockingWifi::wrap(EspWifi::new(modem, events.clone(), None)?, events)?;
    wifi.set_configuration(&config)?;
    wifi.start()?;
    stack::log_heap("WiFi started");

    let key = UPDATE_KEY
        .and_then(parse_key)
        .and_then(|bytes| VerifyingKey::from_bytes(&bytes).ok());
    if key.is_none() {
        warn!("no valid DEV_UPDATE_PUBKEY in this build: updates are off");
    }

    beat();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            // The radio calibration data is still in NVS: keep it initialised.
            let _nvs = nvs;
            run(wifi, key, running)
        })
        .map_err(|_| Error::Thread)?;
    Ok(())
}

fn run(mut wifi: BlockingWifi<EspWifi<'static>>, key: Option<VerifyingKey>, running: Running) {
    let log_address = LOG_ADDR.unwrap_or(DEFAULT_LOG_ADDR);
    // The radio is on, so this is from the hardware entropy source.
    let boot_id = random();
    let mut socket = None;
    let mut listener = None;
    let mut next_alive = Duration::ZERO;
    let mut been_up = false;
    loop {
        beat();
        if !wifi.is_up().unwrap_or(false) {
            IP.store(0, Ordering::Relaxed);
            LISTENING.store(false, Ordering::Relaxed);
            socket = None;
            // Both calls time out inside `BlockingWifi`.
            if let Err(e) = wifi.connect().and_then(|()| wifi.wait_netif_up()) {
                warn!("WiFi connect: {e}");
                trial_note::failed(&format!("WiFi connect: {e}"));
                let _ = wifi.disconnect();
                std::thread::sleep(RETRY);
                continue;
            }
        }
        match wifi.wifi().sta_netif().get_ip_info() {
            Ok(info) => IP.store(u32::from(info.ip), Ordering::Relaxed),
            Err(e) => warn!("WiFi address: {e}"),
        }
        if !been_up {
            been_up = true;
            stack::log_heap("WiFi up");
        }
        if listener.is_none() && key.is_some() {
            listener = listen().map_err(|e| warn!("update listener: {e}")).ok();
        }
        LISTENING.store(listener.is_some(), Ordering::Relaxed);

        if uptime() >= next_alive {
            next_alive = uptime() + ALIVE_PERIOD;
            let ip = Ipv4Addr::from(IP.load(Ordering::Relaxed));
            let heap = stack::Heap::now();
            info!("alive at {ip}, ota_{}, heap {heap}", running.slot);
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
            while let Some(line) = wifi_log::take_line() {
                // Logging is best effort; a lost line is not retried.
                let _ = socket.send_to(format!("{line}\n").as_bytes(), log_address);
            }
        }

        if let (Some(server), Some(key)) = (&listener, &key) {
            match server.accept() {
                Ok((stream, peer)) => {
                    info!("update connection from {peer}");
                    handle(stream, key, running, boot_id);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    warn!("accept: {e}");
                    listener = None;
                }
            }
        }
        STACK_WATCH.check();
        std::thread::sleep(POLL);
    }
}

fn listen() -> io::Result<TcpListener> {
    let listener = TcpListener::bind(("0.0.0.0", PORT))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // SAFETY: the pointer and length describe `bytes`.
    unsafe { sys::esp_fill_random(bytes.as_mut_ptr().cast(), N) };
    bytes
}

struct Tcp(TcpStream);

impl Stream for Tcp {
    type Error = io::Error;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)
    }
}

fn handle(stream: TcpStream, key: &VerifyingKey, running: Running, boot_id: [u8; 4]) {
    let configured = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_read_timeout(Some(IO_TIMEOUT)))
        .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)));
    if let Err(e) = configured {
        warn!("update connection: {e}");
        return;
    }
    let mut updater = match EspOta::new() {
        Ok(ota) => Updater(ota),
        Err(e) => {
            error!("OTA: {e}");
            return;
        }
    };
    let hello = Hello {
        slot: running.slot,
        trial: running.trial && !crate::confirmed(),
        boot_id,
        nonce: random(),
    };
    let mut stream = Tcp(stream);
    let mut buf = vec![0; CHUNK];
    let start = uptime();
    let result = devupdate::serve(
        &mut stream,
        &mut updater,
        key,
        &hello,
        INSTALLED.load(Ordering::Relaxed),
        &mut buf,
        &mut || {
            beat();
            uptime().saturating_sub(start) < SESSION_LIMIT
        },
    );
    drop(stream);
    match result {
        Ok(Served::Status) => {}
        Ok(Served::Installed) => {
            info!("update installed");
            std::thread::sleep(FLUSH);
            INSTALLED.store(true, Ordering::Relaxed);
        }
        Err(e) => warn!("update failed: {e:?}"),
    }
}
