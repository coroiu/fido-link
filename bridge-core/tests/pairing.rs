//! Pairing over the cable and the tunnel over the radio, both ends.

use std::cell::RefCell;

use bridge_core::ctaphid::{init_request, Fragmenter, Report};
use bridge_core::link::{Entropy, EntropyUnavailable, MessageType, PairingRecord, PairingStore};
use bridge_core::pairing::{
    self, HostStep, PairError, PairingDevice, PairingHost, Refusal, Reports, SlotError, SlotStore,
    Slots, BUTTON_TIMEOUT_MS, IMAGE_LEN, SLOTS,
};
use bridge_core::tunnel::{DongleTunnel, Fault, KeyTunnel, Step, DONGLE_HANDSHAKE_TIMEOUT_MS};
use bridge_core::wire::{Frame, MAX_FRAME_LEN, MAX_PACKET_LEN};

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

/// Two slots of memory, which can lose power part way through a write.
struct Memory {
    slots: [[u8; IMAGE_LEN]; SLOTS],
    /// Bytes the next write gets through before the power goes.
    cut: Option<usize>,
    writes: usize,
}

impl Memory {
    fn new() -> Self {
        Self {
            slots: [[0xff; IMAGE_LEN]; SLOTS],
            cut: None,
            writes: 0,
        }
    }
}

impl Slots for Memory {
    type Error = ();

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), ()> {
        *out = self.slots[slot];
        Ok(())
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), ()> {
        self.writes += 1;
        // Erased first, as flash is.
        self.slots[slot] = [0xff; IMAGE_LEN];
        if let Some(len) = self.cut.take() {
            self.slots[slot][..len].copy_from_slice(&image[..len]);
            return Err(());
        }
        self.slots[slot] = *image;
        Ok(())
    }
}

type Store = SlotStore<Memory>;

fn store() -> Store {
    SlotStore::new(Memory::new())
}

fn each(reports: Reports) -> impl Iterator<Item = Report> {
    reports.into_iter().flatten()
}

struct Boards {
    rng: Counter,
    device: PairingDevice,
    dongle: Store,
    key: Store,
}

impl Boards {
    fn new() -> Self {
        Self {
            rng: Counter(1),
            device: PairingDevice::new(),
            dongle: store(),
            key: store(),
        }
    }

    fn begin(&mut self, now: u64) -> PairingHost {
        let (host, begin) = PairingHost::start(&mut self.rng).unwrap();
        for report in each(begin) {
            assert!(self
                .device
                .on_report(&report, now, &mut self.dongle)
                .is_none());
        }
        host
    }

    /// The button released and then held, from `now`.
    fn press(&mut self, now: u64) -> Reports {
        self.device.tick(now, false, &mut self.rng);
        self.device.tick(now + 1, true, &mut self.rng);
        self.device
            .tick(now + 50, true, &mut self.rng)
            .unwrap()
            .reports
    }

    /// Carries the pairing on from the keys to the end.
    fn finish(&mut self, host: &mut PairingHost, keys: Reports) -> Result<(), PairError> {
        let mut to_host: Vec<Report> = each(keys).collect();
        while let Some(report) = to_host.first().copied() {
            to_host.remove(0);
            match host.on_report(&report)? {
                HostStep::Commit(commit) => {
                    for report in each(commit) {
                        if let Some(reply) = self.device.on_report(&report, 100, &mut self.dongle) {
                            to_host.extend(each(reply.reports));
                        }
                    }
                }
                HostStep::Paired(record) => {
                    self.key.save(&record).unwrap();
                    return Ok(());
                }
                HostStep::Pending | HostStep::PressButton => {}
            }
        }
        panic!("not finished");
    }

    fn pair(&mut self) {
        let mut host = self.begin(0);
        let keys = self.press(10);
        self.finish(&mut host, keys).unwrap();
    }
}

/// Runs one connection's handshake; the dongle's tunnel once it is up.
fn connect(
    key: &mut KeyTunnel<Store>,
    dongle: &mut Store,
    rng: &mut Counter,
) -> Result<DongleTunnel, Fault> {
    let mut tunnel = DongleTunnel::new();
    let (mut a, mut b) = ([0; MAX_PACKET_LEN], [0; MAX_PACKET_LEN]);
    let len = key.hello(rng, &mut a).unwrap();
    let Step::Send(len) = tunnel.receive(&a[..len], 0, rng, dongle, &mut b)? else {
        panic!("no reply");
    };
    let Step::Send(len) = key.receive(&b[..len], &mut a)? else {
        panic!("no confirm");
    };
    let Step::Up(len) = tunnel.receive(&a[..len], 1, rng, dongle, &mut b)? else {
        panic!("no ack");
    };
    let Step::Up(len) = key.receive(&b[..len], &mut a)? else {
        panic!("not up");
    };
    assert_eq!(
        tunnel.receive(&a[..len], 2, rng, dongle, &mut b),
        Ok(Step::Nothing)
    );
    Ok(tunnel)
}

#[test]
fn pairs_and_then_relays_sealed_reports() {
    let mut boards = Boards::new();
    boards.pair();
    let Boards {
        mut rng,
        mut dongle,
        key,
        ..
    } = boards;
    let mut key = KeyTunnel::new(key);
    // Each connection rotates the secret.
    for round in 0..3 {
        let before = dongle.load().unwrap();
        let mut tunnel = connect(&mut key, &mut dongle, &mut rng).unwrap();
        assert!(dongle.load().unwrap() != before, "{round}");
        let report = init_request(5, &[round; 8]);
        let mut sealed = [0; MAX_PACKET_LEN];
        let len = tunnel.seal(&report, &mut sealed).unwrap();
        assert!(!sealed[..len].windows(8).any(|w| w == [round; 8]));
        let mut out = [0; MAX_PACKET_LEN];
        assert_eq!(
            key.receive(&sealed[..len], &mut out),
            Ok(Step::Report(report))
        );
        // A replay breaks the session.
        assert_eq!(key.receive(&sealed[..len], &mut out), Err(Fault::Broken));
        let len = key.seal(&report, &mut sealed).unwrap();
        assert_eq!(
            tunnel.receive(&sealed[..len], 3, &mut rng, &mut dongle, &mut out),
            Ok(Step::Report(report))
        );
    }
}

#[test]
fn a_plaintext_frame_is_never_a_report() {
    let mut boards = Boards::new();
    boards.pair();
    let mut frame = [0; MAX_FRAME_LEN];
    let frame = Frame::Report(init_request(5, &[1; 8]))
        .encode(&mut frame)
        .to_vec();
    let mut out = [0; MAX_PACKET_LEN];
    let mut tunnel = DongleTunnel::new();
    assert_eq!(
        tunnel.receive(&frame, 0, &mut boards.rng, &mut boards.dongle, &mut out),
        Err(Fault::Ignored)
    );
    let mut key = KeyTunnel::new(boards.key);
    assert_eq!(key.receive(&frame, &mut out), Err(Fault::Ignored));
    let mut tunnel = connect(&mut key, &mut boards.dongle, &mut boards.rng).unwrap();
    assert_eq!(
        tunnel.receive(&frame, 0, &mut boards.rng, &mut boards.dongle, &mut out),
        Err(Fault::Ignored)
    );
    assert_eq!(key.receive(&frame, &mut out), Err(Fault::Ignored));
}

#[test]
fn a_stranger_gets_no_reply() {
    let mut boards = Boards::new();
    boards.pair();
    let mut stranger = Boards::new();
    stranger.rng = Counter(1000);
    stranger.pair();
    let mut key = KeyTunnel::new(stranger.key);
    let got = connect(&mut key, &mut boards.dongle, &mut boards.rng);
    assert_eq!(got.err(), Some(Fault::Ignored));
}

#[test]
fn a_replayed_hello_does_not_displace_a_pending_handshake() {
    let mut boards = Boards::new();
    boards.pair();
    let mut key = KeyTunnel::new(boards.key);
    let (rng, dongle) = (&mut boards.rng, &mut boards.dongle);
    let mut tunnel = DongleTunnel::new();
    let (mut hello, mut out) = ([0; MAX_PACKET_LEN], [0; MAX_PACKET_LEN]);
    let hello_len = key.hello(rng, &mut hello).unwrap();
    let hello = &hello[..hello_len];
    let Ok(Step::Send(len)) = tunnel.receive(hello, 0, rng, dongle, &mut out) else {
        panic!("no reply");
    };
    assert_eq!(MessageType::of(&out[..len]), Some(MessageType::Reply));
    let mut other = [0; MAX_PACKET_LEN];
    assert_eq!(
        tunnel.receive(hello, 1, rng, dongle, &mut other),
        Err(Fault::Ignored)
    );
    let Ok(Step::Send(len)) = key.receive(&out[..len], &mut other) else {
        panic!("no confirm");
    };
    assert!(matches!(
        tunnel.receive(&other[..len], 2, rng, dongle, &mut out),
        Ok(Step::Up(_))
    ));
    // After the timeout a new hello is taken.
    let mut tunnel = DongleTunnel::new();
    let len = key.hello(rng, &mut other).unwrap();
    assert!(tunnel
        .receive(&other[..len], 0, rng, dongle, &mut out)
        .is_ok());
    assert!(tunnel
        .receive(
            &other[..len],
            DONGLE_HANDSHAKE_TIMEOUT_MS,
            rng,
            dongle,
            &mut out
        )
        .is_ok());
}

#[test]
fn nothing_is_stored_without_a_fresh_button_press() {
    let mut boards = Boards::new();
    let mut host = boards.begin(0);
    // Held since before the request: it does not count.
    for now in (0..BUTTON_TIMEOUT_MS).step_by(20) {
        if let Some(reply) = boards.device.tick(now, true, &mut boards.rng) {
            for report in each(reply.reports) {
                assert!(matches!(host.on_report(&report), Ok(HostStep::PressButton)));
            }
        }
    }
    let reply = boards
        .device
        .tick(BUTTON_TIMEOUT_MS, true, &mut boards.rng)
        .unwrap();
    let got = each(reply.reports)
        .map(|r| host.on_report(&r))
        .find_map(Result::err);
    assert_eq!(got, Some(PairError::Refused(Refusal::NoButton)));
    assert!(!boards.device.waiting());
    assert_eq!(boards.dongle.load().err(), Some(SlotError::Empty));
    // A press with nothing asked does nothing either.
    boards.device.tick(0, false, &mut boards.rng);
    assert!(boards.device.tick(100, true, &mut boards.rng).is_none());
}

#[test]
fn a_bounce_is_not_a_press() {
    let mut boards = Boards::new();
    boards.begin(0);
    boards.device.tick(1, false, &mut boards.rng);
    boards.device.tick(2, true, &mut boards.rng);
    boards.device.tick(3, false, &mut boards.rng);
    boards.device.tick(40, true, &mut boards.rng);
    assert!(boards.device.wants_button());
}

#[test]
fn a_commit_needs_the_keys_and_the_button() {
    let mut boards = Boards::new();
    let commit = |proof: u8| -> Report {
        let mut data = [proof; 33];
        data[0] = 2;
        Fragmenter::new(pairing::CHANNEL, pairing::COMMAND, &data)
            .unwrap()
            .next()
            .unwrap()
    };
    // Unasked, before the button, and with a wrong proof.
    for stage in 0..3 {
        if stage > 0 {
            boards.begin(0);
        }
        if stage == 2 {
            boards.press(10);
        }
        let reply = boards
            .device
            .on_report(&commit(7), 100, &mut boards.dongle)
            .unwrap();
        assert!(!reply.paired);
        assert_eq!(boards.dongle.load().err(), Some(SlotError::Empty));
    }
}

#[test]
fn no_entropy_no_pairing() {
    let mut boards = Boards::new();
    assert!(PairingHost::start(&mut NoEntropy).is_err());
    let mut host = boards.begin(0);
    boards.device.tick(1, false, &mut NoEntropy);
    boards.device.tick(2, true, &mut NoEntropy);
    let reply = boards.device.tick(100, true, &mut NoEntropy).unwrap();
    let got = each(reply.reports)
        .map(|r| host.on_report(&r))
        .find_map(Result::err);
    assert_eq!(got, Some(PairError::Refused(Refusal::Entropy)));
}

#[test]
fn a_dongle_that_cannot_store_says_so() {
    let mut boards = Boards::new();
    let mut memory = Memory::new();
    memory.cut = Some(20);
    boards.dongle = SlotStore::new(memory);
    let mut host = boards.begin(0);
    let keys = boards.press(10);
    assert_eq!(
        boards.finish(&mut host, keys),
        Err(PairError::Refused(Refusal::Store))
    );
    assert_eq!(boards.key.load().err(), Some(SlotError::Empty));
}

fn record(seed: u64) -> PairingRecord {
    let mut boards = Boards::new();
    boards.rng = Counter(seed);
    boards.pair();
    boards.key.load().unwrap()
}

#[test]
fn a_power_cut_during_a_save_keeps_the_record_before() {
    let [first, second, third] = [record(1), record(100), record(200)];
    for cut in [0, 1, 8, 40, IMAGE_LEN - 5] {
        let mut memory = Memory::new();
        {
            let mut store = SlotStore::new(&mut memory);
            store.save(&first).unwrap();
            store.save(&second).unwrap();
        }
        memory.cut = Some(cut);
        let mut store = SlotStore::new(&mut memory);
        assert!(store.save(&third).is_err());
        assert!(store.load().unwrap() == second, "cut at {cut}");
        store.save(&third).unwrap();
        assert!(store.load().unwrap() == third);
    }
}

/// Two slots, of which erasing one can fail.
struct Stubborn {
    memory: Memory,
    stuck: Option<usize>,
    erased: Vec<usize>,
}

impl Slots for Stubborn {
    type Error = ();

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), ()> {
        self.memory.read(slot, out)
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), ()> {
        self.memory.write(slot, image)
    }

    fn erase(&mut self, slot: usize) -> Result<(), ()> {
        self.erased.push(slot);
        if self.stuck == Some(slot) {
            return Err(());
        }
        self.memory.slots[slot] = [0xff; IMAGE_LEN];
        Ok(())
    }
}

#[test]
fn forgetting_erases_both_slots_and_nothing_brings_the_pairing_back() {
    let [first, second] = [record(1), record(100)];
    let mut memory = Memory::new();
    let mut store = SlotStore::new(&mut memory);
    store.save(&first).unwrap();
    store.save(&second).unwrap();
    store.forget().unwrap();
    assert!(matches!(store.load(), Err(SlotError::Empty)));
    // A handshake that read the record before must not write it back.
    assert!(store.save(&second).is_err());
    // Nothing of either record is left, also to a new store.
    assert_eq!(memory.slots, [[0; IMAGE_LEN]; SLOTS]);
    let mut store = SlotStore::new(&mut memory);
    assert!(matches!(store.load(), Err(SlotError::Empty)));
    store.save(&first).unwrap();
}

#[test]
fn forgetting_erases_the_newest_last_and_says_when_it_could_not() {
    // Slot 1 holds the newest.
    let [first, second] = [record(1), record(100)];
    let mut slots = Stubborn {
        memory: Memory::new(),
        stuck: Some(1),
        erased: Vec::new(),
    };
    let mut store = SlotStore::new(&mut slots);
    store.save(&first).unwrap();
    store.save(&second).unwrap();
    assert!(matches!(store.forget(), Err(SlotError::Slots(()))));
    assert!(matches!(store.load(), Err(SlotError::Empty)));
    assert_eq!(slots.erased, [0, 1]);
    // What is left is the newest, not one from before it.
    assert!(SlotStore::new(&mut slots).load().unwrap() == second);
}

#[test]
fn a_forgotten_key_unit_cannot_finish_or_start_a_handshake() {
    let mut boards = Boards::new();
    boards.pair();
    let Boards {
        mut rng,
        mut dongle,
        key,
        ..
    } = boards;
    let shared = RefCell::new(key);
    let mut tunnel_key = KeyTunnel::new(Shared(&shared));
    let mut tunnel = DongleTunnel::new();
    let (mut a, mut b) = ([0; MAX_PACKET_LEN], [0; MAX_PACKET_LEN]);
    let len = tunnel_key.hello(&mut rng, &mut a).unwrap();
    let Ok(Step::Send(len)) = tunnel.receive(&a[..len], 0, &mut rng, &mut dongle, &mut b) else {
        panic!("no reply");
    };
    let Ok(Step::Send(len)) = tunnel_key.receive(&b[..len], &mut a) else {
        panic!("no confirm");
    };
    let Ok(Step::Up(len)) = tunnel.receive(&a[..len], 1, &mut rng, &mut dongle, &mut b) else {
        panic!("no ack");
    };
    // Forgotten with the ack on its way.
    shared.borrow_mut().forget().unwrap();
    assert!(tunnel_key.receive(&b[..len], &mut a).is_err());
    assert!(!tunnel_key.is_up());
    assert!(tunnel_key.hello(&mut rng, &mut a).is_err());
    assert!(matches!(shared.borrow_mut().load(), Err(SlotError::Empty)));
    // The dongle keeps its record until it is paired again.
    assert!(dongle.load().is_ok());
}

struct Shared<'a>(&'a RefCell<Store>);

impl PairingStore for Shared<'_> {
    type Error = SlotError<()>;

    fn load(&mut self) -> Result<PairingRecord, Self::Error> {
        self.0.borrow_mut().load()
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Self::Error> {
        self.0.borrow_mut().save(record)
    }
}
