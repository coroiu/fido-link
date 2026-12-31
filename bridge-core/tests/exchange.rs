use bridge_core::ctaphid::*;

const CID: u32 = 0x1122_3344;
const NONCE: [u8; INIT_NONCE_LEN] = [1, 2, 3, 4, 5, 6, 7, 8];

fn reply() -> InitResponse {
    InitResponse {
        nonce: NONCE,
        channel: CID,
        protocol_version: 2,
        device_version: [5, 7, 1],
        capabilities: Capabilities(Capabilities::WINK | Capabilities::CBOR),
    }
}

fn single(cid: u32, command: Command, data: &[u8]) -> Report {
    Fragmenter::new(cid, command, data).unwrap().next().unwrap()
}

#[test]
fn init_response_encodes_and_parses() {
    let data = reply().encode();
    assert_eq!(
        data,
        [1, 2, 3, 4, 5, 6, 7, 8, 0x11, 0x22, 0x33, 0x44, 2, 5, 7, 1, 0x05]
    );
    let parsed = InitResponse::parse(&data).unwrap();
    assert_eq!(parsed, reply());
    assert!(parsed.capabilities.wink() && parsed.capabilities.cbor() && parsed.capabilities.msg());
    assert!(!Capabilities(Capabilities::NMSG).msg());
}

#[test]
fn init_response_length_rules() {
    let mut longer = [0; 20];
    longer[..17].copy_from_slice(&reply().encode());
    assert_eq!(InitResponse::parse(&longer), Some(reply()));
    for len in 0..INIT_RESPONSE_LEN {
        assert_eq!(InitResponse::parse(&longer[..len]), None, "length {len}");
    }
}

#[test]
fn channel_allocation_skips_other_clients_replies() {
    let mut exchange: Exchange<64> = Exchange::new(BROADCAST_CID, Command::INIT);
    let mut other = reply();
    other.nonce = [0xff; 8];
    for (response, ours) in [(other, false), (reply(), true)] {
        let report = single(BROADCAST_CID, Command::INIT, &response.encode());
        let Ok(Event::Response(data)) = exchange.on_report(&report) else {
            panic!("no response");
        };
        assert_eq!(InitResponse::parse(data).unwrap().nonce == NONCE, ours);
    }
}

#[test]
fn keepalives_then_a_long_response() {
    let data: [u8; 500] = core::array::from_fn(|i| i as u8);
    let mut exchange: Exchange<1024> = Exchange::new(CID, Command::CBOR);
    for status in [KeepaliveStatus::PROCESSING, KeepaliveStatus::UP_NEEDED] {
        assert_eq!(
            exchange.on_report(&keepalive_packet(CID, status)),
            Ok(Event::Keepalive(status))
        );
    }
    let mut reports = Fragmenter::new(CID, Command::CBOR, &data)
        .unwrap()
        .peekable();
    while let Some(report) = reports.next() {
        // Traffic on another channel changes nothing.
        assert_eq!(
            exchange.on_report(&error_packet(CID + 1, ErrorCode::OTHER)),
            Ok(Event::Pending)
        );
        let event = exchange.on_report(&report).unwrap();
        if reports.peek().is_some() {
            assert_eq!(event, Event::Pending);
        } else {
            assert_eq!(event, Event::Response(&data[..]));
        }
    }
    assert!(!exchange.receiving());
}

#[test]
fn device_error_ends_the_exchange_even_mid_response() {
    let data = [0; 200];
    let mut exchange: Exchange<256> = Exchange::new(CID, Command::CBOR);
    exchange
        .on_report(&single(CID, Command::CBOR, &data))
        .unwrap();
    assert!(exchange.receiving());
    assert_eq!(
        exchange.on_report(&error_packet(CID, ErrorCode::MSG_TIMEOUT)),
        Err(ExchangeError::Device(ErrorCode::MSG_TIMEOUT))
    );
    assert!(!exchange.receiving());
}

#[test]
fn bad_responses_are_errors() {
    let mut exchange: Exchange<64> = Exchange::new(CID, Command::CBOR);
    assert_eq!(
        exchange.on_report(&single(CID, Command::PING, &[1])),
        Err(ExchangeError::UnexpectedCommand(Command::PING))
    );
    for command in [Command::ERROR, Command::KEEPALIVE] {
        assert_eq!(
            exchange.on_report(&single(CID, command, &[])),
            Err(ExchangeError::Malformed)
        );
    }
    assert_eq!(
        exchange.on_report(&single(CID, Command::CBOR, &[0; 65])),
        Err(ExchangeError::Framing(ReassemblyError {
            cid: CID,
            code: ErrorCode::INVALID_LEN
        }))
    );
    exchange
        .on_report(&single(CID, Command::CBOR, &[0; 64]))
        .unwrap();
    assert_eq!(
        exchange.on_report(&keepalive_packet(CID, KeepaliveStatus::PROCESSING)),
        Err(ExchangeError::Framing(ReassemblyError {
            cid: CID,
            code: ErrorCode::INVALID_SEQ
        }))
    );
}

#[test]
fn restart_drops_a_partial_response() {
    let mut exchange: Exchange<256> = Exchange::new(CID, Command::CBOR);
    exchange
        .on_report(&single(CID, Command::CBOR, &[0; 100]))
        .unwrap();
    exchange.restart(CID, Command::PING);
    assert!(!exchange.receiving());
    assert_eq!(
        exchange.on_report(&single(CID, Command::PING, &[5])),
        Ok(Event::Response(&[5]))
    );
}
