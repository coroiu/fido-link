use bridge_core::ctaphid::{
    error_packet, init_request, keepalive_packet, Command, ErrorCode, Fragmenter, KeepaliveStatus,
    Report,
};
use bridge_core::link::MessageType;
use bridge_core::relay::{refusal, DongleRelay, FromHost, Outstanding, CHANNELS};
use bridge_core::wire::{Frame, FrameError, MAX_FRAME_LEN, MIN_ATT_MTU};

fn packets(cid: u32, command: Command, len: usize) -> Vec<Report> {
    Fragmenter::new(cid, command, &vec![7; len])
        .unwrap()
        .collect()
}

fn other(cid: u32) -> Report {
    error_packet(cid, ErrorCode::OTHER)
}

fn aborted(outstanding: &mut Outstanding) -> Vec<Report> {
    outstanding.abort().collect()
}

#[test]
fn a_frame_round_trips_and_is_not_a_session_message() {
    let report = init_request(5, &[1; 8]);
    let mut out = [0; MAX_FRAME_LEN];
    let bytes = Frame::Report(report).encode(&mut out);
    assert_eq!(bytes.len(), 65);
    assert_eq!(Frame::decode(bytes), Ok(Frame::Report(report)));
    assert_eq!(MessageType::of(bytes), None);
    assert_eq!(MIN_ATT_MTU, 93);
}

#[test]
fn bad_frames_are_rejected() {
    let mut out = [0; MAX_FRAME_LEN];
    let mut bytes = Frame::Report([0; 64]).encode(&mut out).to_vec();
    assert_eq!(Frame::decode(&[]), Err(FrameError::WrongLength));
    assert_eq!(Frame::decode(&bytes[..64]), Err(FrameError::WrongLength));
    bytes.push(0);
    assert_eq!(Frame::decode(&bytes), Err(FrameError::WrongLength));
    bytes[0] = MessageType::Data as u8;
    assert_eq!(Frame::decode(&bytes), Err(FrameError::UnknownType));
}

#[test]
fn only_the_start_of_a_message_is_refused() {
    let message = packets(5, Command::PING, 100);
    assert_eq!(refusal(&message[0]), Some(other(5)));
    assert_eq!(refusal(&message[1]), None);
    assert_eq!(refusal(&packets(5, Command::CANCEL, 0)[0]), None);
    assert_eq!(refusal(&other(5)), None);
}

#[test]
fn a_request_is_owed_until_its_response_is_complete() {
    let mut outstanding = Outstanding::new();
    let request = packets(5, Command::CBOR, 10);
    let response = packets(5, Command::CBOR, 57 + 59 + 1);
    outstanding.request(&request[0]);
    outstanding.response(&keepalive_packet(5, KeepaliveStatus::UP_NEEDED));
    outstanding.response(&response[0]);
    outstanding.response(&response[1]);
    assert_eq!(aborted(&mut outstanding), [other(5)]);

    outstanding.request(&request[0]);
    for report in &response {
        outstanding.response(report);
    }
    assert!(aborted(&mut outstanding).is_empty());
}

#[test]
fn cancel_and_other_channels_do_not_settle_a_request() {
    let mut outstanding = Outstanding::new();
    outstanding.request(&packets(5, Command::CBOR, 1)[0]);
    outstanding.request(&packets(5, Command::CANCEL, 0)[0]);
    outstanding.request(&packets(6, Command::PING, 1)[0]);
    outstanding.response(&error_packet(6, ErrorCode::CHANNEL_BUSY));
    assert_eq!(aborted(&mut outstanding), [other(5)]);
}

#[test]
fn the_oldest_request_is_given_up_when_there_is_no_room() {
    let mut outstanding = Outstanding::new();
    let ping = |cid| packets(cid, Command::PING, 1)[0];
    for cid in 1..=CHANNELS as u32 {
        assert_eq!(outstanding.request(&ping(cid)), None);
    }
    assert_eq!(outstanding.request(&ping(100)), Some(other(1)));
    assert!(!outstanding.response(&ping(1)));
    assert!(outstanding.response(&ping(100)));
}

#[test]
fn the_dongle_drops_replies_nothing_is_owed() {
    let mut relay = DongleRelay::new();
    let ping = packets(5, Command::PING, 1)[0];
    relay.link_up();
    assert!(!relay.from_key(&ping));
    assert_eq!(relay.from_host(&ping), FromHost::Forward(None));
    assert_eq!(relay.link_down().count(), 1);
    relay.link_up();
    assert!(!relay.from_key(&ping));
    assert_eq!(relay.from_host(&ping), FromHost::Forward(None));
    assert!(relay.from_key(&ping));
    assert!(!relay.from_key(&ping));
}

#[test]
fn broadcast_replies_always_pass() {
    let mut relay = DongleRelay::new();
    relay.link_up();
    let reply = init_request(0xffff_ffff, &[1; 8]);
    assert!(relay.from_key(&reply));
}

#[test]
fn the_dongle_refuses_without_a_link_and_reports_a_lost_one() {
    let mut relay = DongleRelay::new();
    let ping = packets(5, Command::PING, 1)[0];
    assert_eq!(relay.from_host(&ping), FromHost::Refuse(Some(other(5))));

    relay.link_up();
    assert_eq!(relay.from_host(&ping), FromHost::Forward(None));
    assert_eq!(relay.link_down().collect::<Vec<_>>(), [other(5)]);
    assert!(!relay.is_up());

    relay.link_up();
    assert_eq!(relay.from_host(&ping), FromHost::Forward(None));
    relay.from_key(&ping);
    assert_eq!(relay.link_down().count(), 0);
}

#[test]
fn a_companion_frame_has_its_own_type_and_the_same_length() {
    let mut out = [0; MAX_FRAME_LEN];
    let bytes = Frame::Companion([5; 64]).encode(&mut out);
    assert_eq!(bytes[0], 0x82);
    assert_eq!(bytes.len(), MAX_FRAME_LEN);
    assert_eq!(Frame::decode(bytes), Ok(Frame::Companion([5; 64])));
    assert_eq!(Frame::decode(&bytes[..64]), Err(FrameError::WrongLength));
}

#[test]
fn a_late_init_reply_passes_and_does_not_settle_the_next_request() {
    let init = init_request(5, &[1; 8]);
    let reply = packets(5, Command::INIT, 17)[0];
    let response = packets(5, Command::CBOR, 1)[0];
    let mut outstanding = Outstanding::new();
    outstanding.request(&init);
    outstanding.request(&packets(5, Command::CBOR, 1)[0]);
    assert!(outstanding.response(&reply));
    assert!(outstanding.response(&response));
    assert!(!outstanding.owes(5));

    // To an `INIT` alone it is the answer.
    outstanding.request(&init);
    assert!(outstanding.response(&reply));
    assert!(!outstanding.owes(5));
}
