//! The radio side of the fake key unit: a BLE central that finds the dongle and
//! runs the sealed tunnel with the stored pairing. Report payloads are not
//! printed.

use std::error::Error;
use std::time::{Duration, Instant};

use ble_peer::companion::{Confirm, FakeSettings};
use ble_peer::{Action, Authenticator, FakeKey, Fault, Verification};
use bridge_core::ctaphid::Report;
use bridge_core::link::{Entropy, Identity, PairingRecord, PairingStore};
use bridge_core::tunnel::{Fault as LinkFault, KeyTunnel, Step, KEY_HANDSHAKE_TIMEOUT_MS};
use bridge_core::wire::{self, Frame, WritePacer, MAX_FRAME_LEN, MAX_PACKET_LEN};
use btleplug::api::{
    Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::local::{self, Store, Urandom};

/// Longest wait for any one radio operation.
const STEP: Duration = Duration::from_secs(10);
/// How often the connection is checked while nothing arrives.
const LIVENESS: Duration = Duration::from_millis(500);

/// Unanswered hellos after which a stranger counts as refused.
const STRANGER_TRIES: u32 = 3;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What the fake key unit puts on the radio.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Sealed,
    /// Sealed, with a pairing made up on the spot.
    Stranger,
    /// Bare frames, for a dongle built with `plaintext-link`.
    Plaintext,
}

struct Tunnel {
    link: Link,
    sealed: KeyTunnel<Store>,
    /// Hellos the dongle has not answered.
    unanswered: u32,
}

/// A record the dongle cannot know.
fn made_up() -> Result<Store> {
    let none = |_| "no random numbers on this computer";
    let ours = Identity::generate(&mut Urandom).map_err(none)?;
    let theirs = Identity::generate(&mut Urandom).map_err(none)?;
    let mut secret = [0; 32];
    Urandom.fill(&mut secret).map_err(none)?;
    let mut store = local::memory();
    store
        .save(&PairingRecord::new(&ours, theirs.public(), secret))
        .map_err(|e| format!("{e:?}"))?;
    Ok(store)
}

/// What `serve` was asked for.
pub struct Options {
    pub fault: Fault,
    pub link: Link,
    pub verification: Verification,
    /// What becomes of companion questions.
    pub companion: Confirm,
    /// Built-in user verification answers `UV_BLOCKED`.
    pub uv_blocked: bool,
    /// Offer `hmac-secret`, to see PRF requests.
    pub prf: bool,
    /// `uv` without `pinUvAuthToken` and `FIDO_2_1`.
    pub no_token: bool,
    /// Test sites besides `webauthn.io`.
    pub rp_ids: Vec<String>,
}

fn banner(authenticator: &Authenticator, verification: Verification, no_token: bool) {
    println!("************************************************************");
    println!("  TEST KEY: software in this process, NOT a YubiKey.");
    println!("  It approves every request without any touch or PIN, and");
    println!("  forgets every credential when it exits.");
    println!("  THROWAWAY ACCOUNTS ONLY. Never type a real PIN.");
    println!("  Serves only: {}", authenticator.rp_ids().join(", "));
    println!(
        "  getInfo offers: {}",
        match verification {
            Verification::UvAndPin if no_token => {
                "uv and clientPin, no pinUvAuthToken, no FIDO_2_1 (profile B; every PIN is refused)"
            }
            _ if no_token => "uv, no pinUvAuthToken, no FIDO_2_1 (profile A)",
            Verification::None => "user presence only (no uv, no clientPin)",
            Verification::Uv => "built-in user verification (uv)",
            Verification::UvAndPin => "uv and clientPin (every PIN is refused)",
        }
    );
    println!("************************************************************");
}

pub async fn run(options: Options) -> Result<()> {
    let Options {
        fault,
        link,
        verification,
        companion,
        uv_blocked,
        prf,
        no_token,
        rp_ids,
    } = options;
    let mut authenticator = Authenticator::new(Box::new(Urandom), verification);
    if uv_blocked {
        authenticator.block_uv();
    }
    if prf {
        authenticator.offer_prf();
    }
    if no_token {
        authenticator.withdraw_token();
    }
    for rp_id in &rp_ids {
        authenticator.allow_rp(rp_id);
    }
    banner(&authenticator, verification, no_token);
    if uv_blocked {
        println!("built-in verification answers UV_BLOCKED");
    }
    if prf {
        println!("offers hmac-secret; PRF requests are logged and get no output");
    }
    println!("companion settings: fake, questions: {companion:?}");
    let store = match link {
        Link::Stranger => made_up()?,
        Link::Sealed => {
            let mut store = local::open()?;
            store
                .load()
                .map_err(|e| format!("no pairing ({e:?}): run `ble-peer pair` first"))?;
            store
        }
        Link::Plaintext => local::memory(),
    };
    let mut tunnel = Tunnel {
        link,
        sealed: KeyTunnel::new(store),
        unanswered: 0,
    };
    let adapter = Manager::new()
        .await?
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or("no Bluetooth adapter")?;
    // Kept across connections, for `--late`.
    let mut key = FakeKey::new(fault, authenticator);
    let mut settings = FakeSettings::new(companion);
    loop {
        let dongle = find(&adapter).await?;
        if let Err(e) = session(&dongle, &mut key, &mut settings, &mut tunnel).await {
            println!("session ended: {e}");
        }
        tunnel.sealed.reset();
        settings.link_down();
        if tunnel.unanswered >= STRANGER_TRIES && link == Link::Stranger {
            println!("PASS the dongle does not answer a stranger");
            let _ = timeout(STEP, dongle.disconnect()).await;
            return Ok(());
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
    /// Sends one report, sealed unless this is the plaintext link.
    async fn report(&mut self, tunnel: &mut Tunnel, report: &Report) -> Result<()> {
        if tunnel.link == Link::Plaintext {
            let mut frame = [0; MAX_FRAME_LEN];
            return self.send(Frame::Report(*report).encode(&mut frame)).await;
        }
        let mut out = [0; MAX_PACKET_LEN];
        let len = tunnel.sealed.seal(report, &mut out).ok_or("link not up")?;
        self.send(&out[..len]).await
    }

    /// Sends one report of a companion message, only ever sealed.
    async fn companion(&mut self, tunnel: &mut Tunnel, report: &Report) -> Result<()> {
        let mut out = [0; MAX_PACKET_LEN];
        let len = tunnel
            .sealed
            .seal_companion(report, &mut out)
            .ok_or("link not up")?;
        self.send(&out[..len]).await
    }

    async fn hello(&mut self, tunnel: &mut Tunnel) -> Result<()> {
        let mut out = [0; MAX_PACKET_LEN];
        let len = tunnel
            .sealed
            .hello(&mut Urandom, &mut out)
            .map_err(|e| format!("hello: {e:?}"))?;
        tunnel.unanswered += 1;
        self.send(&out[..len]).await
    }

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

async fn session(
    dongle: &Peripheral,
    key: &mut FakeKey,
    settings: &mut FakeSettings,
    tunnel: &mut Tunnel,
) -> Result<()> {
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
    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Whether reports may flow.
    let mut up = false;
    if tunnel.link == Link::Plaintext {
        up = true;
        for reply in key.take_late() {
            writer.report(tunnel, &reply).await?;
        }
    } else {
        writer.hello(tunnel).await?;
    }
    loop {
        for report in settings.tick(now()) {
            writer.companion(tunnel, &report).await?;
        }
        let wait = [key.deadline(), settings.deadline()]
            .into_iter()
            .flatten()
            .min()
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
                let mut out = [0; MAX_PACKET_LEN];
                let step = if tunnel.link == Link::Plaintext {
                    match Frame::decode(&notification.value) {
                        Ok(Frame::Report(report)) => Ok(Step::Report(report)),
                        Ok(Frame::Companion(_)) | Err(_) => Err(LinkFault::Ignored),
                    }
                } else {
                    tunnel.sealed.receive(&notification.value, &mut out)
                };
                match step {
                    Ok(Step::Send(len)) => {
                        writer.send(&out[..len]).await?;
                        Vec::new()
                    }
                    Ok(Step::Up(len)) => {
                        writer.send(&out[..len]).await?;
                        up = true;
                        tunnel.unanswered = 0;
                        println!("link up, encrypted");
                        let late = key.take_late();
                        if !late.is_empty() {
                            println!("sending the late reply");
                        }
                        late
                    }
                    Ok(Step::Report(report)) => match key.on_report(&report, now()) {
                        Action::Send(replies) => replies,
                        Action::Disconnect => return Err("dropping the link".into()),
                    },
                    Ok(Step::Companion(report)) => {
                        for answer in settings.on_report(&report, now()) {
                            writer.companion(tunnel, &answer).await?;
                        }
                        Vec::new()
                    }
                    Ok(Step::Nothing) => Vec::new(),
                    Err(LinkFault::Restart) => return Err("handshake failed".into()),
                    Err(LinkFault::Broken) => return Err("bad sealed message".into()),
                    Err(LinkFault::Ignored) => {
                        println!("message not taken");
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
                // One hello a connection, as the key unit does it.
                if !up && now() >= KEY_HANDSHAKE_TIMEOUT_MS {
                    return Err("handshake unanswered".into());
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
            writer.report(tunnel, &reply).await?;
        }
    }
}
