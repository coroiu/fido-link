use bridge_core::ctaphid::*;

const CID: u32 = 0x0102_0304;

#[test]
fn init_request_is_laid_out_as_specified() {
    let report = init_request(BROADCAST_CID, &[1, 2, 3, 4, 5, 6, 7, 8]);
    let mut expected = [0; REPORT_LEN];
    expected[..15].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x86, 0, 8, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(report, expected);
}

#[test]
fn error_and_keepalive_packets() {
    let error = error_packet(CID, ErrorCode::CHANNEL_BUSY);
    assert_eq!(&error[..9], &[1, 2, 3, 4, 0xbf, 0, 1, 0x06, 0]);
    let keepalive = keepalive_packet(CID, KeepaliveStatus::UP_NEEDED);
    assert_eq!(&keepalive[..9], &[1, 2, 3, 4, 0xbb, 0, 1, 2, 0]);
}

#[test]
fn packet_counts_at_the_boundaries() {
    let data = [0xaa; MAX_MESSAGE_LEN];
    for (len, packets) in [
        (0, 1),
        (57, 1),
        (58, 2),
        (57 + 59, 2),
        (57 + 59 + 1, 3),
        (MAX_MESSAGE_LEN, 129),
    ] {
        let fragmenter = Fragmenter::new(CID, Command::PING, &data[..len]).unwrap();
        assert_eq!(fragmenter.count(), packets, "length {len}");
    }
}

#[test]
fn longest_message_uses_every_sequence_number() {
    assert_eq!(MAX_MESSAGE_LEN, 7609);
    let data = [0; MAX_MESSAGE_LEN];
    let last = Fragmenter::new(CID, Command::CBOR, &data).unwrap().last();
    assert_eq!(last.unwrap()[4], MAX_SEQ);
    let too_long = [0; MAX_MESSAGE_LEN + 1];
    assert_eq!(
        Fragmenter::new(CID, Command::CBOR, &too_long).err(),
        Some(MessageTooLong)
    );
}

#[test]
fn parse_reads_back_both_layouts() {
    let data: [u8; 100] = core::array::from_fn(|i| i as u8);
    let mut reports = Fragmenter::new(CID, Command::CBOR, &data).unwrap();
    let first = reports.next().unwrap();
    let Packet::Init {
        cid,
        command,
        len,
        data: head,
    } = Packet::parse(&first)
    else {
        panic!("not an initialization packet");
    };
    assert_eq!((cid, command, len), (CID, Command::CBOR, 100));
    assert_eq!(head[..], data[..57]);
    let second = reports.next().unwrap();
    let Packet::Continuation {
        cid,
        seq,
        data: tail,
    } = Packet::parse(&second)
    else {
        panic!("not a continuation packet");
    };
    assert_eq!((cid, seq), (CID, 0));
    assert_eq!(tail[..43], data[57..]);
    assert_eq!(tail[43..], [0; 16], "padding is zero");
    assert_eq!(reports.next(), None);
}
