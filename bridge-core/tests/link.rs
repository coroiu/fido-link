use std::convert::Infallible;

use bridge_core::link::{
    Entropy, EntropyUnavailable, Identity, Initiator, LinkError, MessageType, PairingRecord,
    PairingStore, Responder, Session, ACK_LEN, CONFIRM_LEN, DATA_OVERHEAD, HELLO_LEN, KEY_LEN,
    RECORD_LEN, REPLY_LEN,
};

/// Deterministic, never repeating. For tests only.
struct Counter(u64);

impl Entropy for Counter {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        for chunk in out.chunks_mut(8) {
            self.0 += 1;
            let mixed = self.0.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes();
            chunk.copy_from_slice(&mixed[..chunk.len()]);
        }
        Ok(())
    }
}

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&mut self, _: &mut [u8]) -> Result<(), EntropyUnavailable> {
        Err(EntropyUnavailable)
    }
}

#[derive(Debug, PartialEq)]
struct FlashError;

struct Flash {
    record: PairingRecord,
    saves: usize,
    failing: bool,
}

impl PairingStore for Flash {
    type Error = FlashError;

    fn load(&mut self) -> Result<PairingRecord, FlashError> {
        Ok(self.record.clone())
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), FlashError> {
        if self.failing {
            return Err(FlashError);
        }
        self.record = record.clone();
        self.saves += 1;
        Ok(())
    }
}

struct Pair {
    key: Flash,
    dongle: Flash,
    rng: Counter,
}

fn flash(record: PairingRecord) -> Flash {
    Flash {
        record,
        saves: 0,
        failing: false,
    }
}

fn pair_seeded(seed: u64) -> Pair {
    let mut rng = Counter(seed);
    let key = Identity::generate(&mut rng).unwrap();
    let dongle = Identity::generate(&mut rng).unwrap();
    let mut secret = [0; KEY_LEN];
    rng.fill(&mut secret).unwrap();
    Pair {
        key: flash(PairingRecord::new(&key, dongle.public(), secret)),
        dongle: flash(PairingRecord::new(&dongle, key.public(), secret)),
        rng,
    }
}

fn pair() -> Pair {
    pair_seeded(0)
}

/// A handshake driven one message at a time.
struct Flight {
    initiator: Initiator,
    hello: [u8; HELLO_LEN],
}

impl Pair {
    fn hello(&mut self) -> Flight {
        let mut hello = [0; HELLO_LEN];
        let (initiator, len) =
            Initiator::start(&self.key.record, &mut self.rng, &mut hello).unwrap();
        assert_eq!(len, HELLO_LEN);
        Flight { initiator, hello }
    }

    fn accept(&mut self, hello: &[u8]) -> Result<(Responder, [u8; REPLY_LEN]), LinkError> {
        let mut reply = [0; REPLY_LEN];
        let (responder, len) =
            Responder::accept(&self.dongle.record, hello, &mut self.rng, &mut reply)?;
        assert_eq!(len, REPLY_LEN);
        Ok((responder, reply))
    }

    /// Runs up to the confirm, which is not delivered.
    fn until_confirm(&mut self) -> (Initiator, Responder, [u8; CONFIRM_LEN]) {
        let mut flight = self.hello();
        let (responder, reply) = self.accept(&flight.hello).unwrap();
        let mut confirm = [0; CONFIRM_LEN];
        flight.initiator.read_reply(&reply, &mut confirm).unwrap();
        (flight.initiator, responder, confirm)
    }

    fn connect(&mut self) -> (Session, Session) {
        let (mut initiator, mut responder, confirm) = self.until_confirm();
        let mut ack = [0; ACK_LEN];
        let (dongle, len) = responder
            .read_confirm(&confirm, &mut self.dongle, &mut ack)
            .unwrap();
        let key = initiator.read_ack(&ack[..len], &mut self.key).unwrap();
        (key, dongle)
    }
}

fn send(from: &mut Session, text: &[u8]) -> Vec<u8> {
    let mut out = vec![0; text.len() + DATA_OVERHEAD];
    let len = from.seal(text, &mut out).unwrap();
    out.truncate(len);
    out
}

fn receive(to: &mut Session, message: &[u8]) -> Result<Vec<u8>, LinkError> {
    let mut out = [0; 128];
    let len = to.open(message, &mut out)?;
    Ok(out[..len].to_vec())
}

fn assert_talks(a: &mut Session, b: &mut Session) {
    let report = [0x5A; 64];
    let message = send(a, &report);
    assert_eq!(message.len(), 64 + DATA_OVERHEAD);
    assert_eq!(MessageType::of(&message), Some(MessageType::Data));
    assert!(!message.windows(8).any(|w| w == &report[..8]));
    assert_eq!(receive(b, &message).unwrap(), report);
    let back = send(b, b"ok");
    assert_eq!(receive(a, &back).unwrap(), b"ok");
}

/// Every single-bit change, truncation and extension of `message`.
fn mutations(message: &[u8]) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    for i in 0..message.len() {
        for bit in 0..8 {
            let mut m = message.to_vec();
            m[i] ^= 1 << bit;
            all.push(m);
        }
        all.push(message[..i].to_vec());
    }
    let mut longer = message.to_vec();
    longer.push(0);
    all.push(longer);
    all
}

#[test]
fn handshake_connects_and_both_directions_work() {
    let mut p = pair();
    let (mut key, mut dongle) = p.connect();
    assert_talks(&mut key, &mut dongle);
    assert_talks(&mut key, &mut dongle);
}

#[test]
fn each_session_rotates_the_secret_on_both_sides() {
    let mut p = pair();
    let mut seen = vec![p.key.record.to_bytes()[66..98].to_vec()];
    for _ in 0..5 {
        p.connect();
        let current = p.key.record.to_bytes()[66..98].to_vec();
        assert_eq!(current, p.dongle.record.to_bytes()[66..98]);
        assert!(!seen.contains(&current));
        // The dongle remembers the one before, the key unit does not.
        assert_eq!(&p.dongle.record.to_bytes()[98..], seen.last().unwrap());
        assert_eq!(p.key.record.to_bytes()[1], 0);
        seen.push(current);
    }
}

#[test]
fn data_replay_and_reordering_are_rejected() {
    let mut p = pair();
    let (mut key, mut dongle) = p.connect();
    let first = send(&mut key, b"one");
    let second = send(&mut key, b"two");
    let third = send(&mut key, b"three");
    assert_eq!(receive(&mut dongle, &first).unwrap(), b"one");
    assert_eq!(receive(&mut dongle, &first), Err(LinkError::Replay));
    // A lost message is tolerated; it cannot be delivered afterwards.
    assert_eq!(receive(&mut dongle, &third).unwrap(), b"three");
    assert_eq!(receive(&mut dongle, &second), Err(LinkError::Replay));
}

#[test]
fn data_from_another_session_or_reflected_is_rejected() {
    let mut p = pair();
    let (mut key, _) = p.connect();
    let old = send(&mut key, b"old session");
    let (mut key, mut dongle) = p.connect();
    assert_eq!(receive(&mut dongle, &old), Err(LinkError::Rejected));
    let message = send(&mut key, b"mine");
    assert_eq!(receive(&mut key, &message), Err(LinkError::Rejected));
}

#[test]
fn tampered_data_is_rejected_and_the_session_survives() {
    let mut p = pair();
    let (mut key, mut dongle) = p.connect();
    let message = send(&mut key, b"report");
    for bad in mutations(&message) {
        assert!(receive(&mut dongle, &bad).is_err(), "{bad:?}");
    }
    assert_eq!(receive(&mut dongle, &message).unwrap(), b"report");
}

#[test]
fn small_buffers_are_errors_and_cost_nothing() {
    let mut p = pair();
    let (mut key, mut dongle) = p.connect();
    assert_eq!(
        key.seal(b"abc", &mut [0; DATA_OVERHEAD + 2]),
        Err(LinkError::BufferTooSmall)
    );
    let message = send(&mut key, b"abc");
    assert_eq!(
        dongle.open(&message, &mut [0; 2]),
        Err(LinkError::BufferTooSmall)
    );
    assert_eq!(receive(&mut dongle, &message).unwrap(), b"abc");
}

#[test]
fn tampered_handshake_messages_change_nothing() {
    let mut p = pair();
    let before = (p.key.record.to_bytes(), p.dongle.record.to_bytes());
    let mut flight = p.hello();
    for bad in mutations(&flight.hello) {
        assert!(p.accept(&bad).is_err());
    }
    let (mut responder, reply) = p.accept(&flight.hello).unwrap();

    let mut confirm = [0; CONFIRM_LEN];
    for bad in mutations(&reply) {
        assert!(flight.initiator.read_reply(&bad, &mut confirm).is_err());
    }
    flight.initiator.read_reply(&reply, &mut confirm).unwrap();

    let mut ack = [0; ACK_LEN];
    for bad in mutations(&confirm) {
        assert!(responder
            .read_confirm(&bad, &mut p.dongle, &mut ack)
            .is_err());
    }
    assert_eq!(p.dongle.saves, 0);
    let (mut dongle, _) = responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();

    for bad in mutations(&ack) {
        assert!(flight.initiator.read_ack(&bad, &mut p.key).is_err());
    }
    assert_eq!(p.key.saves, 0);
    assert_eq!(p.key.record.to_bytes(), before.0);
    let mut key = flight.initiator.read_ack(&ack, &mut p.key).unwrap();
    assert_talks(&mut key, &mut dongle);
}

#[test]
fn wrong_pairing_is_rejected() {
    let mut mine = pair();
    let mut other = pair_seeded(1000);
    let flight = other.hello();
    assert_eq!(
        mine.accept(&flight.hello).map(|_| ()),
        Err(LinkError::Rejected)
    );
}

#[test]
fn right_keys_with_wrong_secret_or_right_secret_with_wrong_key_are_rejected() {
    let mut p = pair();
    let good = p.key.record.to_bytes();
    // Offsets: own private 2, peer public 34, secret 66.
    for offset in [3, 34, 66] {
        let mut bytes = *good;
        bytes[offset] ^= 0x40;
        p.key.record = PairingRecord::from_bytes(&bytes).unwrap();
        let flight = p.hello();
        assert_eq!(
            p.accept(&flight.hello).map(|_| ()),
            Err(LinkError::Rejected),
            "offset {offset}"
        );
    }
}

#[test]
fn replayed_messages_from_an_earlier_session_change_nothing() {
    let mut p = pair();
    let mut flight = p.hello();
    let (mut responder, reply) = p.accept(&flight.hello).unwrap();
    let mut confirm = [0; CONFIRM_LEN];
    flight.initiator.read_reply(&reply, &mut confirm).unwrap();
    let mut ack = [0; ACK_LEN];
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();
    // The key unit never gets the ack, so it still holds the old secret.
    let dongle_before = p.dongle.record.to_bytes();

    // The old hello still draws a reply, but the old confirm does not fit it.
    let (mut replayed, _) = p.accept(&flight.hello).unwrap();
    assert_eq!(
        replayed
            .read_confirm(&confirm, &mut p.dongle, &mut [0; ACK_LEN])
            .map(|_| ()),
        Err(LinkError::Rejected)
    );
    assert_eq!(p.dongle.record.to_bytes(), dongle_before);

    // Old reply and ack do nothing to a new handshake.
    let mut next = p.hello();
    assert_eq!(
        next.initiator.read_reply(&reply, &mut [0; CONFIRM_LEN]),
        Err(LinkError::Rejected)
    );
    let (mut responder, reply) = p.accept(&next.hello).unwrap();
    let mut confirm = [0; CONFIRM_LEN];
    next.initiator.read_reply(&reply, &mut confirm).unwrap();
    assert_eq!(
        next.initiator.read_ack(&ack, &mut p.key).map(|_| ()),
        Err(LinkError::Rejected)
    );
    let mut ack = [0; ACK_LEN];
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();
    next.initiator.read_ack(&ack, &mut p.key).unwrap();
}

#[test]
fn a_secret_two_rotations_old_is_rejected() {
    let mut p = pair();
    let first = p.hello().hello;
    p.connect();
    p.connect();
    assert_eq!(p.accept(&first).map(|_| ()), Err(LinkError::Rejected));
}

#[derive(Debug, Clone, Copy)]
enum Cut {
    Hello,
    Reply,
    Confirm,
    Ack,
}

/// Runs a handshake that loses the given message.
fn interrupted(p: &mut Pair, cut: Cut) {
    let mut flight = p.hello();
    if matches!(cut, Cut::Hello) {
        return;
    }
    let (mut responder, reply) = p.accept(&flight.hello).unwrap();
    if matches!(cut, Cut::Reply) {
        return;
    }
    let mut confirm = [0; CONFIRM_LEN];
    flight.initiator.read_reply(&reply, &mut confirm).unwrap();
    if matches!(cut, Cut::Confirm) {
        return;
    }
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut [0; ACK_LEN])
        .unwrap();
}

#[test]
fn any_sequence_of_interrupted_rotations_recovers() {
    let cuts = [Cut::Hello, Cut::Reply, Cut::Confirm, Cut::Ack];
    let mut runs = 0;
    for a in cuts {
        for b in cuts {
            for c in cuts {
                let mut p = pair();
                for cut in [a, b, c] {
                    interrupted(&mut p, cut);
                }
                let (mut key, mut dongle) = p.connect();
                assert_talks(&mut key, &mut dongle);
                p.connect();
                runs += 1;
            }
        }
    }
    assert_eq!(runs, 64);
}

#[test]
fn a_failed_save_on_either_side_recovers() {
    let mut p = pair();
    p.connect();

    p.dongle.failing = true;
    let (_, mut responder, confirm) = p.until_confirm();
    let result = responder.read_confirm(&confirm, &mut p.dongle, &mut [0; ACK_LEN]);
    assert_eq!(result.map(|_| ()), Err(LinkError::Store(FlashError)));
    p.dongle.failing = false;
    p.connect();

    p.key.failing = true;
    let (mut initiator, mut responder, confirm) = p.until_confirm();
    let mut ack = [0; ACK_LEN];
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();
    let result = initiator.read_ack(&ack, &mut p.key);
    assert_eq!(result.map(|_| ()), Err(LinkError::Store(FlashError)));
    p.key.failing = false;
    p.connect();
}

#[test]
fn a_late_confirm_cannot_overwrite_a_newer_rotation() {
    let mut p = pair();
    let (_, mut late_responder, late_confirm) = p.until_confirm();
    p.connect();
    let dongle = p.dongle.record.to_bytes();
    let result = late_responder.read_confirm(&late_confirm, &mut p.dongle, &mut [0; ACK_LEN]);
    assert_eq!(result.map(|_| ()), Err(LinkError::Stale));
    assert_eq!(p.dongle.record.to_bytes(), dongle);
    p.connect();
}

#[test]
fn a_new_pairing_is_not_overwritten_by_an_old_handshake() {
    let mut p = pair();
    let (mut initiator, mut responder, confirm) = p.until_confirm();
    let mut ack = [0; ACK_LEN];
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();
    p.key.record = pair_seeded(1000).key.record;
    let fresh = p.key.record.to_bytes();
    let result = initiator.read_ack(&ack, &mut p.key);
    assert_eq!(result.map(|_| ()), Err(LinkError::Stale));
    assert_eq!(p.key.record.to_bytes(), fresh);
}

#[test]
fn steps_out_of_order_are_errors() {
    let mut p = pair();
    let mut flight = p.hello();
    assert_eq!(
        flight
            .initiator
            .read_ack(&[0; ACK_LEN], &mut p.key)
            .map(|_| ()),
        Err(LinkError::OutOfOrder)
    );
    let (mut responder, reply) = p.accept(&flight.hello).unwrap();
    let mut confirm = [0; CONFIRM_LEN];
    flight.initiator.read_reply(&reply, &mut confirm).unwrap();
    assert_eq!(
        flight.initiator.read_reply(&reply, &mut confirm),
        Err(LinkError::OutOfOrder)
    );
    let mut ack = [0; ACK_LEN];
    responder
        .read_confirm(&confirm, &mut p.dongle, &mut ack)
        .unwrap();
    assert_eq!(
        responder
            .read_confirm(&confirm, &mut p.dongle, &mut ack)
            .map(|_| ()),
        Err(LinkError::OutOfOrder)
    );
    flight.initiator.read_ack(&ack, &mut p.key).unwrap();
    assert_eq!(
        flight.initiator.read_ack(&ack, &mut p.key).map(|_| ()),
        Err(LinkError::OutOfOrder)
    );
}

#[test]
fn no_entropy_means_no_handshake() {
    let mut p = pair();
    assert!(Identity::generate(&mut NoEntropy).is_err());
    let unavailable: LinkError<Infallible> = LinkError::Entropy(EntropyUnavailable);
    let started = Initiator::start(&p.key.record, &mut NoEntropy, &mut [0; HELLO_LEN]);
    assert_eq!(started.map(|_| ()), Err(unavailable));
    let hello = p.hello().hello;
    let accepted = Responder::accept(
        &p.dongle.record,
        &hello,
        &mut NoEntropy,
        &mut [0; REPLY_LEN],
    );
    assert_eq!(accepted.map(|_| ()), Err(unavailable));
}

#[test]
fn the_record_round_trips_and_rejects_junk() {
    let mut p = pair();
    p.connect();
    for record in [&p.key.record, &p.dongle.record] {
        let bytes = record.to_bytes();
        assert!(PairingRecord::from_bytes(&*bytes).unwrap() == *record);
        assert!(PairingRecord::from_bytes(&bytes[..RECORD_LEN - 1]).is_none());
        for (offset, value) in [(0, 0), (0, 0xFF), (1, 2)] {
            let mut bad = *bytes;
            bad[offset] = value;
            assert!(PairingRecord::from_bytes(&bad).is_none());
        }
    }
}
