//! **Development only:** the link to the key unit over BLE with no pairing and
//! no encryption. Anyone in range can be the key unit, or read what passes.
//!
//! The dongle is the peripheral; see [`bridge_core::wire`] for the service.

use bridge_core::wire::{self, Frame, MAX_FRAME_LEN};
use embassy_futures::join::join;
use embassy_futures::select::{select, Either};
use embassy_time::{Duration, Timer};
use esp_hal::peripherals::BT;
use esp_radio::ble::controller::BleConnector;
use trouble_host::prelude::*;

use crate::relay;

const NAME: &str = "fido-link dongle";
/// One key unit.
const CONNECTIONS: usize = 1;
/// Signalling and attribute protocol.
const CHANNELS: usize = 2;
const RETRY: Duration = Duration::from_secs(1);
/// How often a notification is retried while the packet pool is empty.
const SEND_ATTEMPTS: u8 = 100;

type Bytes = heapless::Vec<u8, MAX_FRAME_LEN>;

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

pub async fn run(bt: BT<'static>) {
    let connector = match BleConnector::new(bt, Default::default()) {
        Ok(connector) => connector,
        Err(e) => {
            log::error!("BLE controller: {:?}", e);
            return;
        }
    };
    let controller: ExternalController<_, 1> = ExternalController::new(connector);

    // A static random address made from the chip's own, so it stays the same.
    let mut address = [0; 6];
    address.copy_from_slice(esp_hal::efuse::base_mac_address().as_bytes());
    address.reverse();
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
                    serve(&server, &connection).await;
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
async fn serve(server: &Server<'_>, connection: &GattConnection<'_, '_, DefaultPacketPool>) {
    let to_dongle = &server.link.to_dongle;
    let to_key = &server.link.to_key;
    let mut up = false;
    log_params(connection.raw().params().conn_interval.as_micros());
    loop {
        // Nothing is taken off the queue before the key unit listens.
        let next = async {
            if up {
                relay::TO_KEY.receive().await
            } else {
                core::future::pending().await
            }
        };
        match select(connection.next(), next).await {
            Either::First(GattConnectionEvent::Disconnected { reason }) => {
                log::info!("disconnected: {:?}", reason);
                return;
            }
            Either::First(GattConnectionEvent::Gatt { event }) => {
                let mut received = None;
                if let GattEvent::Write(write) = &event {
                    if write.handle() == to_dongle.handle {
                        match write.with_data(|_, data| Frame::decode(data)) {
                            Ok(Frame::Report(report)) => received = Some(report),
                            Err(e) => log::warn!("bad frame: {:?}", e),
                        }
                    }
                }
                // Queued before the reply, so a slow computer slows the sender.
                if let Some(report) = received {
                    relay::from_key(report).await;
                }
                match event.accept() {
                    Ok(reply) => reply.send().await,
                    Err(e) => log::warn!("GATT reply: {:?}", e),
                }
            }
            Either::First(GattConnectionEvent::ConnectionParamsUpdated {
                conn_interval, ..
            }) => log_params(conn_interval.as_micros()),
            Either::First(GattConnectionEvent::DataLengthUpdated {
                max_tx_octets,
                max_rx_octets,
                ..
            }) => log::info!("data length: tx {}, rx {}", max_tx_octets, max_rx_octets),
            Either::First(_) => {}
            Either::Second(report) => {
                if !notify(server, connection, &Frame::Report(report)).await {
                    connection.raw().disconnect();
                    return;
                }
            }
        }
        // Ready once it listens and a whole packet fits.
        let ready =
            to_key.should_notify(connection) && connection.raw().att_mtu() >= wire::MIN_ATT_MTU;
        if ready && !up {
            relay::link_up();
        } else if up && !ready {
            relay::link_down().await;
        }
        up = ready;
    }
}

/// The connection interval decides the latency.
fn log_params(interval_us: u64) {
    log::info!("connection interval {} us", interval_us);
}

async fn notify(
    server: &Server<'_>,
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
    frame: &Frame,
) -> bool {
    let mut out = [0; MAX_FRAME_LEN];
    let Ok(bytes) = Bytes::from_slice(frame.encode(&mut out)) else {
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
