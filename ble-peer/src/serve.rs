//! The radio side of the fake key unit: a BLE central that finds the dongle.
//! Report payloads are not printed.

use std::error::Error;
use std::time::{Duration, Instant};

use ble_peer::{Action, FakeKey, Fault};
use bridge_core::wire::{self, WritePacer};
use btleplug::api::{
    Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

/// Longest wait for any one radio operation.
const STEP: Duration = Duration::from_secs(10);
/// How often the connection is checked while nothing arrives.
const LIVENESS: Duration = Duration::from_millis(500);

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub async fn run(fault: Fault) -> Result<()> {
    let adapter = Manager::new()
        .await?
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or("no Bluetooth adapter")?;
    // Kept across connections, for `--late`.
    let mut key = FakeKey::new(fault);
    loop {
        let dongle = find(&adapter).await?;
        if let Err(e) = session(&dongle, &mut key).await {
            println!("session ended: {e}");
        }
        let _ = timeout(STEP, dongle.disconnect()).await;
        // After a dropped link, leave the computer side time to see the link gone.
        sleep(Duration::from_secs(2)).await;
    }
}

async fn find(adapter: &Adapter) -> Result<Peripheral> {
    let service = Uuid::from_u128(wire::SERVICE_UUID);
    println!("scanning for the dongle...");
    adapter
        .start_scan(ScanFilter {
            services: vec![service],
        })
        .await?;
    let found = loop {
        let mut found = None;
        for peripheral in adapter.peripherals().await? {
            let properties = peripheral.properties().await?;
            if properties.is_some_and(|p| p.services.contains(&service)) {
                found = Some(peripheral);
                break;
            }
        }
        if let Some(found) = found {
            break found;
        }
        sleep(Duration::from_millis(200)).await;
    };
    adapter.stop_scan().await?;
    Ok(found)
}

fn characteristic(dongle: &Peripheral, uuid: u128) -> Result<Characteristic> {
    let uuid = Uuid::from_u128(uuid);
    dongle
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| format!("the dongle has no characteristic {uuid}").into())
}

/// Writes frames to the dongle, paced as the key unit does it.
struct Writer<'a> {
    dongle: &'a Peripheral,
    to_dongle: Characteristic,
    pacer: WritePacer,
    clock: Clock,
}

/// Times printed from the first report of a burst.
#[derive(Default)]
struct Clock {
    start: Option<Instant>,
    last: Option<Instant>,
}

impl Clock {
    /// Milliseconds into the burst; a second of quiet starts a new one.
    fn tick(&mut self) -> u128 {
        let now = Instant::now();
        let quiet = self
            .last
            .is_none_or(|last| now - last > Duration::from_secs(1));
        self.last = Some(now);
        let start = match self.start {
            Some(start) if !quiet => start,
            _ => *self.start.insert(now),
        };
        (now - start).as_millis()
    }
}

impl Writer<'_> {
    async fn send(&mut self, frame: &[u8]) -> Result<()> {
        let unconfirmed = self
            .to_dongle
            .properties
            .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE);
        let (kind, name) = if self.pacer.confirm_next() || !unconfirmed {
            (WriteType::WithResponse, "with")
        } else {
            (WriteType::WithoutResponse, "without")
        };
        let started = Instant::now();
        timeout(STEP, self.dongle.write(&self.to_dongle, frame, kind)).await??;
        println!(
            "{:>6} ms: out, {} bytes {name} response, took {} ms",
            self.clock.tick(),
            frame.len(),
            started.elapsed().as_millis()
        );
        Ok(())
    }
}

async fn session(dongle: &Peripheral, key: &mut FakeKey) -> Result<()> {
    timeout(STEP, dongle.connect()).await??;
    timeout(STEP, dongle.discover_services()).await??;
    let to_dongle = characteristic(dongle, wire::TO_DONGLE_UUID)?;
    let to_key = characteristic(dongle, wire::TO_KEY_UUID)?;
    let mut notifications = dongle.notifications().await?;
    timeout(STEP, dongle.subscribe(&to_key)).await??;
    println!(
        "connected; write without response offered: {}",
        to_dongle
            .properties
            .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
    );
    let mut writer = Writer {
        dongle,
        to_dongle,
        pacer: WritePacer::new(),
        clock: Clock::default(),
    };
    let late = key.take_late();
    if !late.is_empty() {
        for reply in late {
            writer.send(&reply).await?;
        }
        println!("late reply sent");
    }

    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    loop {
        let wait = key
            .deadline()
            .map_or(LIVENESS, |at| {
                Duration::from_millis(at.saturating_sub(now()))
            })
            .min(LIVENESS);
        let replies = match timeout(wait, notifications.next()).await {
            Ok(Some(notification)) if notification.uuid == to_key.uuid => {
                println!(
                    "{:>6} ms: in, {} bytes",
                    writer.clock.tick(),
                    notification.value.len()
                );
                match key.on_message(&notification.value, now()) {
                    Ok(Action::Send(replies)) => replies,
                    Ok(Action::Disconnect) => return Err("dropping the link".into()),
                    Err(e) => {
                        println!("bad frame: {e:?}");
                        Vec::new()
                    }
                }
            }
            Ok(Some(_)) => Vec::new(),
            Ok(None) => return Err("notifications ended".into()),
            Err(_) => {
                if !timeout(STEP, dongle.is_connected()).await?? {
                    return Err("disconnected".into());
                }
                if key.deadline().is_some_and(|at| now() >= at) {
                    println!("frame timeout");
                    key.timeout().into_iter().collect()
                } else {
                    Vec::new()
                }
            }
        };
        for reply in replies {
            writer.send(&reply).await?;
        }
    }
}
