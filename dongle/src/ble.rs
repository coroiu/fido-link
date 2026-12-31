//! The link to the key unit over BLE: an encrypted tunnel keyed from the cable
//! pairing ([`bridge_core::tunnel`]). There is no BLE bonding.
//!
//! The dongle is the peripheral; see [`bridge_core::wire`] for the service.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};

use bridge_core::ctaphid::Report;
use bridge_core::link::PairingStore;
use bridge_core::pairing::SlotError;
use bridge_core::tunnel::{Fault, Step};
use bridge_core::wire::{self, MAX_PACKET_LEN};
use bt_hci::cmd::le::{LeConnUpdate, LeReadLocalSupportedFeatures};
use bt_hci::controller::{ControllerCmdAsync, ControllerCmdSync};
use dongle::timing::Point;
use embassy_futures::join::join;
use embassy_futures::select::{select, select3, Either, Either3};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::peripherals::BT;
use esp_radio::ble::controller::BleConnector;
use trouble_host::att::AttClient;
use trouble_host::connection::RequestedConnParams;
use trouble_host::prelude::*;

use crate::companion;
use crate::pairing::REPAIRED;
use crate::relay;
use crate::session::Session;
use crate::store::Store;

const NAME: &str = "fido-link dongle";
/// One key unit.
const CONNECTIONS: usize = 1;
/// Signalling and attribute protocol.
const CHANNELS: usize = 2;
const RETRY: Duration = Duration::from_secs(1);
/// Part of the address. Change it with the attribute table: macOS keeps the
/// table it has seen for an address.
const GATT_REVISION: u8 = 1;
/// How often a notification is retried while the packet pool is empty.
const SEND_ATTEMPTS: u8 = 100;
/// A central that has not proved itself by then is dropped, so that a stranger
/// cannot keep the only connection.
const AUTH_LIMIT: Duration = Duration::from_secs(10);
/// How long a closed connection is waited for.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// The shortest interval Apple's accessory guidelines allow.
const INTERVAL: Duration = Duration::from_millis(15);

// What the link was last seen to use, for `info`. 0: not connected, or not told.
static INTERVAL_US: AtomicU32 = AtomicU32::new(0);
static MTU: AtomicU32 = AtomicU32::new(0);
static TX_OCTETS: AtomicU32 = AtomicU32::new(0);
static RX_OCTETS: AtomicU32 = AtomicU32::new(0);

/// Logs what the link is using.
pub fn log_link() {
    log::info!(
        "link: interval {} us, MTU {}, data length tx {} rx {}",
        INTERVAL_US.load(Ordering::Relaxed),
        MTU.load(Ordering::Relaxed),
        TX_OCTETS.load(Ordering::Relaxed),
        RX_OCTETS.load(Ordering::Relaxed)
    );
}

fn set_interval(interval: Duration) {
    let us = u32::try_from(interval.as_micros()).unwrap_or(u32::MAX);
    INTERVAL_US.store(us, Ordering::Relaxed);
}

type Bytes = heapless::Vec<u8, MAX_PACKET_LEN>;

/// What goes to the key unit next.
enum Outgoing {
    Report(Report),
    Companion(Report),
}

// The host drops a write that finds the queue full, so the key unit's window
// must fit in it. The packet pool also holds the 8 outgoing packets.
const _: () = assert!(wire::WRITE_WINDOW as usize <= trouble_host::config::L2CAP_RX_QUEUE_SIZE);

#[gatt_server]
struct Server {
    link: LinkService,
}

#[gatt_service(uuid = wire::SERVICE_UUID)]
struct LinkService {
    #[characteristic(uuid = wire::TO_DONGLE_UUID, write, write_without_response)]
    to_dongle: Bytes,
    #[characteristic(uuid = wire::TO_KEY_UUID, notify)]
    to_key: Bytes,
}

pub async fn run(bt: BT<'static>, store: &RefCell<Store>) {
    let connector = match BleConnector::new(bt, Default::default()) {
        Ok(connector) => connector,
        Err(e) => {
            log::error!("BLE controller: {:?}", e);
            return;
        }
    };
    match store.borrow_mut().load() {
        Ok(_) => log::info!("paired"),
        Err(SlotError::Empty) => log::info!("not paired: plug into the key unit to pair"),
        Err(e) => log::error!("pairing record: {:?}", e),
    }
    let controller: ExternalController<_, 1> = ExternalController::new(connector);

    // A static random address made from the chip's own, so it stays the same
    // for as long as the attribute table does.
    let mut address = [0; 6];
    address.copy_from_slice(esp_hal::efuse::base_mac_address().as_bytes());
    address.reverse();
    address[0] ^= GATT_REVISION;
    address[5] |= 0xc0;

    let mut resources: HostResources<DefaultPacketPool, CONNECTIONS, CHANNELS> =
        HostResources::new();
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(Address::random(address))
        .build();
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server = match Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: NAME,
        appearance: &appearance::UNKNOWN,
    })) {
        Ok(server) => server,
        Err(e) => {
            log::error!("BLE server: {}", e);
            return;
        }
    };

    let host = async {
        loop {
            if let Err(e) = runner.run().await {
                log::error!("BLE host: {:?}", e);
            }
            Timer::after(RETRY).await;
        }
    };
    let connections = async {
        loop {
            match accept(&mut peripheral, &server).await {
                Ok(connection) => {
                    log::info!("key unit connected");
                    serve(&stack, &server, &connection, store).await;
                    for value in [&INTERVAL_US, &MTU, &TX_OCTETS, &RX_OCTETS] {
                        value.store(0, Ordering::Relaxed);
                    }
                    relay::link_down().await;
                }
                Err(e) => {
                    log::warn!("advertising: {:?}", e);
                    Timer::after(RETRY).await;
                }
            }
        }
    };
    join(host, connections).await;
}

/// Advertises until a central connects.
async fn accept<'values, 'server, C: Controller>(
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    // The service UUID fills most of the advertisement: the name goes in the
    // scan response.
    let mut data = [0; 31];
    let data_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteServiceUuids128(&[wire::SERVICE_UUID.to_le_bytes()]),
        ],
        &mut data,
    )?;
    let mut scan = [0; 31];
    let scan_len = AdStructure::encode_slice(
        &[AdStructure::CompleteLocalName(NAME.as_bytes())],
        &mut scan,
    )?;
    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &data[..data_len],
                scan_data: &scan[..scan_len],
            },
        )
        .await?;
    log::info!("advertising");
    Ok(advertiser.accept().await?.with_attribute_server(server)?)
}

/// Moves reports until the connection ends.
async fn serve<C>(
    stack: &Stack<'_, C, DefaultPacketPool>,
    server: &Server<'_>,
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
    store: &RefCell<Store>,
) where
    C: Controller
        + ControllerCmdAsync<LeConnUpdate>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>,
{
    let mut session = Session::new();
    let mut out = [0; MAX_PACKET_LEN];
    let auth_deadline = Instant::now() + AUTH_LIMIT;
    // From before this connection: it starts from the new record.
    REPAIRED.reset();
    let to_dongle = &server.link.to_dongle;
    let to_key = &server.link.to_key;
    let mut up = false;
    set_interval(connection.raw().params().conn_interval);
    log_link();
    loop {
        // Nothing is taken off the queue before the key unit listens.
        let next = async {
            if up {
                // Reports first: the first branch is looked at first.
                match select(relay::TO_KEY.receive(), companion::TO_KEY.receive()).await {
                    Either::First(report) => Outgoing::Report(report),
                    Either::Second(report) => Outgoing::Companion(report),
                }
            } else {
                core::future::pending().await
            }
        };
        // Ends the connection: a new pairing, or a central that proves nothing.
        let unwelcome = async {
            let too_slow = async {
                if session.is_up() {
                    core::future::pending().await
                } else {
                    Timer::at(auth_deadline).await
                }
            };
            select(REPAIRED.wait(), too_slow).await
        };
        // `unwelcome` first: the branches are polled in order, and a central
        // that keeps sending must not keep the others from being looked at.
        let event = match select3(unwelcome, connection.next(), next).await {
            Either3::Second(event) => Either::First(event),
            Either3::Third(report) => Either::Second(report),
            Either3::First(why) => {
                match why {
                    Either::First(()) => log::info!("paired anew: disconnecting"),
                    Either::Second(()) => log::warn!("not authenticated in time: disconnecting"),
                }
                connection.raw().disconnect();
                // The disconnect event ends this.
                REPAIRED.reset();
                drain(connection).await;
                return;
            }
        };
        match event {
            Either::First(GattConnectionEvent::Disconnected { reason }) => {
                log::info!("disconnected: {:?}", reason);
                return;
            }
            Either::First(GattConnectionEvent::Gatt { event }) => {
                let mut received = None;
                if let GattEvent::Write(write) = &event {
                    if write.handle() == to_dongle.handle {
                        received = write.with_data(|_, data| Bytes::from_slice(data).ok());
                    }
                }
                if let Some(message) = received {
                    match session.receive(&message, store, &mut out) {
                        // Queued before the reply, so a slow computer slows the
                        // sender.
                        Ok(Step::Report(report)) => {
                            relay::record(match event.payload().incoming() {
                                AttClient::Command(_) => Point::FromKeyCommand,
                                _ => Point::FromKeyRequest,
                            });
                            relay::from_key(report).await;
                        }
                        Ok(step @ (Step::Send(len) | Step::Up(len))) => {
                            if !notify(server, connection, out.get(..len)).await {
                                connection.raw().disconnect();
                            }
                            if matches!(step, Step::Up(_)) {
                                log::info!("key unit authenticated");
                            }
                        }
                        Ok(Step::Companion(report)) => companion::from_key(report),
                        Ok(Step::Nothing) => {}
                        Err(Fault::Broken) => {
                            log::warn!("bad sealed message: disconnecting");
                            connection.raw().disconnect();
                        }
                        Err(e) => log::warn!("message not taken: {:?}", e),
                    }
                }
                match event.accept() {
                    Ok(reply) => reply.send().await,
                    Err(e) => log::warn!("GATT reply: {:?}", e),
                }
            }
            Either::First(GattConnectionEvent::ConnectionParamsUpdated {
                conn_interval, ..
            }) => {
                set_interval(conn_interval);
                log_link();
            }
            Either::First(GattConnectionEvent::DataLengthUpdated {
                max_tx_octets,
                max_rx_octets,
                ..
            }) => {
                TX_OCTETS.store(max_tx_octets.into(), Ordering::Relaxed);
                RX_OCTETS.store(max_rx_octets.into(), Ordering::Relaxed);
                log_link();
            }
            Either::First(_) => {}
            Either::Second(outgoing) => {
                let sealed = match &outgoing {
                    Outgoing::Report(report) => session.seal(report, &mut out),
                    Outgoing::Companion(report) => session.seal_companion(report, &mut out),
                };
                let bytes = sealed.and_then(|len| out.get(..len));
                if !notify(server, connection, bytes).await {
                    connection.raw().disconnect();
                    return;
                }
                if matches!(outgoing, Outgoing::Report(_)) {
                    relay::record(Point::ToKey);
                }
            }
        }
        // Ready once it listens and a whole packet fits.
        let ready = session.is_up()
            && to_key.should_notify(connection)
            && connection.raw().att_mtu() >= wire::MIN_ATT_MTU;
        if ready && !up {
            MTU.store(connection.raw().att_mtu().into(), Ordering::Relaxed);
            relay::link_up();
            request_interval(stack, connection).await;
            log_link();
        } else if up && !ready {
            relay::link_down().await;
        }
        up = ready;
    }
}

/// Asks the central for a short interval, which decides the latency. It may
/// refuse; an accepted request shows as a parameter update.
async fn request_interval<C>(
    stack: &Stack<'_, C, DefaultPacketPool>,
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
) where
    C: Controller
        + ControllerCmdAsync<LeConnUpdate>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>,
{
    let params = RequestedConnParams {
        min_connection_interval: INTERVAL,
        max_connection_interval: INTERVAL,
        max_latency: 0,
        min_event_length: Duration::from_ticks(0),
        max_event_length: Duration::from_ticks(0),
        supervision_timeout: Duration::from_secs(2),
    };
    if let Err(e) = connection
        .raw()
        .update_connection_params(stack, &params)
        .await
    {
        log::warn!("connection parameters: {:?}", e);
    }
}

/// Waits for the end of a connection that is being closed, but not for ever.
async fn drain(connection: &GattConnection<'_, '_, DefaultPacketPool>) {
    let deadline = Instant::now() + DRAIN_LIMIT;
    // The time first, for a central that keeps sending.
    while let Either::Second(event) = select(Timer::at(deadline), connection.next()).await {
        if matches!(event, GattConnectionEvent::Disconnected { .. }) {
            return;
        }
    }
    log::warn!("no sign of the disconnection");
}

async fn notify(
    server: &Server<'_>,
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
    message: Option<&[u8]>,
) -> bool {
    let Some(Ok(bytes)) = message.map(Bytes::from_slice) else {
        return false;
    };
    for _ in 0..SEND_ATTEMPTS {
        match server.link.to_key.notify(connection, &bytes, false).await {
            Ok(()) => return true,
            // The packet pool empties while the radio catches up.
            Err(Error::OutOfMemory) => Timer::after_millis(10).await,
            Err(e) => {
                log::warn!("notify: {:?}", e);
                return false;
            }
        }
    }
    log::warn!("notify: no buffer");
    false
}
