use bridge_core::ctaphid::*;

const A: u32 = 1;
const B: u32 = 2;

fn payload() -> [u8; MAX_MESSAGE_LEN] {
    core::array::from_fn(|i| (i % 251) as u8)
}

fn packets(cid: u32, command: Command, data: &[u8]) -> impl Iterator<Item = Report> + '_ {
    Fragmenter::new(cid, command, data).unwrap()
}

fn nth(cid: u32, command: Command, data: &[u8], n: usize) -> Report {
    packets(cid, command, data).nth(n).unwrap()
}

fn error(cid: u32, code: ErrorCode) -> ReassemblyError {
    ReassemblyError { cid, code }
}

/// Pushes a whole message and checks it comes out once, at the last packet.
fn round_trip<const N: usize>(r: &mut Reassembler<N>, cid: u32, data: &[u8]) {
    let mut reports = packets(cid, Command::PING, data).peekable();
    while let Some(report) = reports.next() {
        let out = r.push(&report).unwrap();
        if reports.peek().is_some() {
            assert_eq!(out, None);
        } else {
            let message = out.expect("complete at the last packet");
            assert_eq!((message.cid, message.command), (cid, Command::PING));
            assert_eq!(message.data, data);
        }
    }
    assert_eq!(r.pending_cid(), None);
}

#[test]
fn round_trips_every_shape_of_length() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    for len in [0, 1, 56, 57, 58, 115, 116, 117, 1024, MAX_MESSAGE_LEN] {
        round_trip(&mut r, A, &data[..len]);
    }
}

#[test]
fn padding_is_not_part_of_the_message() {
    let mut r: Reassembler = Reassembler::new();
    let mut report = nth(A, Command::PING, &[7, 8], 0);
    report[9..].fill(0xee);
    assert_eq!(r.push(&report).unwrap().unwrap().data, [7, 8]);
}

#[test]
fn length_over_the_buffer_is_refused() {
    let data = payload();
    let mut r: Reassembler<100> = Reassembler::new();
    assert_eq!(
        r.push(&nth(A, Command::CBOR, &data[..101], 0)),
        Err(error(A, ErrorCode::INVALID_LEN))
    );
    assert_eq!(r.pending_cid(), None);
    round_trip(&mut r, A, &data[..100]);
}

#[test]
fn length_over_the_protocol_limit_is_refused() {
    let mut r: Reassembler = Reassembler::new();
    let mut report = nth(A, Command::CBOR, &[], 0);
    report[5..7].copy_from_slice(&u16::MAX.to_be_bytes());
    assert_eq!(r.push(&report), Err(error(A, ErrorCode::INVALID_LEN)));
}

#[test]
fn spurious_continuation_is_ignored() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    assert_eq!(r.push(&nth(A, Command::PING, &data[..200], 1)), Ok(None));
    round_trip(&mut r, A, &data[..200]);
}

#[test]
fn skipped_or_repeated_sequence_aborts() {
    let data = payload();
    let data = &data[..300];
    for second in [2, 1] {
        let mut r: Reassembler = Reassembler::new();
        r.push(&nth(A, Command::PING, data, 0)).unwrap();
        if second == 1 {
            r.push(&nth(A, Command::PING, data, 1)).unwrap();
        }
        assert_eq!(
            r.push(&nth(A, Command::PING, data, second)),
            Err(error(A, ErrorCode::INVALID_SEQ))
        );
        assert_eq!(r.pending_cid(), None);
    }
}

#[test]
fn other_channel_is_busy_and_does_not_disturb() {
    let data = payload();
    let data = &data[..150];
    let mut r: Reassembler = Reassembler::new();
    let mut reports = packets(A, Command::PING, data);
    r.push(&reports.next().unwrap()).unwrap();

    for other in [
        nth(B, Command::PING, &[1], 0),
        init_request(B, &[0; 8]),
        init_request(BROADCAST_CID, &[0; 8]),
    ] {
        let cid = Packet::parse(&other).cid();
        assert_eq!(r.push(&other), Err(error(cid, ErrorCode::CHANNEL_BUSY)));
    }
    // Its continuation packets and its CANCEL are ignored.
    assert_eq!(r.push(&nth(B, Command::PING, data, 1)), Ok(None));
    assert_eq!(r.push(&nth(B, Command::CANCEL, &[], 0)), Ok(None));
    assert_eq!(r.pending_cid(), Some(A));

    r.push(&reports.next().unwrap()).unwrap();
    let message = r.push(&reports.next().unwrap()).unwrap().unwrap();
    assert_eq!(message.data, data);
}

#[test]
fn init_on_the_same_channel_resynchronizes() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    r.push(&nth(A, Command::PING, &data[..200], 0)).unwrap();
    let message = r.push(&init_request(A, &[9; 8])).unwrap().unwrap();
    assert_eq!(
        (message.command, message.data),
        (Command::INIT, &[9; 8][..])
    );
}

#[test]
fn new_message_in_place_of_a_continuation_aborts() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    r.push(&nth(A, Command::PING, &data[..200], 0)).unwrap();
    assert_eq!(
        r.push(&nth(A, Command::PING, &data[..1], 0)),
        Err(error(A, ErrorCode::INVALID_SEQ))
    );
    assert_eq!(r.pending_cid(), None);
}

#[test]
fn cancel_while_assembling_is_ignored() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    r.push(&nth(A, Command::CBOR, &data[..100], 0)).unwrap();
    assert_eq!(r.push(&nth(A, Command::CANCEL, &[], 0)), Ok(None));
    assert!(r
        .push(&nth(A, Command::CBOR, &data[..100], 1))
        .unwrap()
        .is_some());
}

#[test]
fn reserved_and_broadcast_channels_are_checked() {
    let mut r: Reassembler = Reassembler::new();
    assert_eq!(
        r.push(&init_request(RESERVED_CID, &[0; 8])),
        Err(error(RESERVED_CID, ErrorCode::INVALID_CHANNEL))
    );
    assert_eq!(
        r.push(&nth(BROADCAST_CID, Command::PING, &[1], 0)),
        Err(error(BROADCAST_CID, ErrorCode::INVALID_CHANNEL))
    );
    assert!(r
        .push(&init_request(BROADCAST_CID, &[0; 8]))
        .unwrap()
        .is_some());
}

#[test]
fn reset_drops_the_pending_message() {
    let data = payload();
    let mut r: Reassembler = Reassembler::new();
    r.push(&nth(A, Command::PING, &data[..100], 0)).unwrap();
    r.reset();
    assert_eq!(r.pending_cid(), None);
    assert_eq!(r.push(&nth(A, Command::PING, &data[..100], 1)), Ok(None));
    round_trip(&mut r, B, &data[..100]);
}

#[test]
fn arbitrary_reports_do_not_panic() {
    let mut r: Reassembler<200> = Reassembler::new();
    let mut state = 0x2545_f491_u32;
    for _ in 0..200_000 {
        let mut report = [0; REPORT_LEN];
        for byte in &mut report {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = state as u8;
        }
        // Few channels and small lengths and sequences, so packets interact.
        report[..3].fill(0);
        report[3] %= 3;
        if report[4] & 0x80 != 0 {
            report[5] = 0;
        } else {
            report[4] %= 4;
        }
        if let Ok(Some(message)) = r.push(&report) {
            assert!(message.data.len() <= 200);
        }
    }
}
