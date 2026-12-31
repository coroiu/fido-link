//! The four handshake messages and secret rotation.

use noise_protocol::{patterns::noise_kk_psk0, Hash, U8Array};
use noise_rust_crypto::Sha256;
use zeroize::Zeroizing;

use super::{
    suite::{self, Noise},
    Entropy, LinkError, MessageType, PairingRecord, PairingStore, Session, ACK_LEN, CONFIRM_LEN,
    HELLO_LEN, KEY_LEN, REPLY_LEN, TYPE_LEN,
};

const PROLOGUE: &[u8] = b"fido-link link v1";
const ROTATE_LABEL: &[u8] = b"fido-link next pairing secret";

type Secret = Zeroizing<[u8; KEY_LEN]>;

/// The key unit's side of the handshake.
///
/// Owns the pairing store and holds at most one handshake: two alive at once
/// could store their secrets out of order and lock the boards out. Keep exactly
/// one `Initiator` for a stored record.
pub struct Initiator<S> {
    store: S,
    state: InitiatorState,
}

// There is no allocator to box the larger variants with.
#[allow(clippy::large_enum_variant)]
enum InitiatorState {
    Idle,
    AwaitReply {
        noise: Noise,
        /// The record this handshake started from.
        record: PairingRecord,
    },
    AwaitAck {
        session: Session,
        record: PairingRecord,
        next: Secret,
    },
}

impl<S: PairingStore> Initiator<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            state: InitiatorState::Idle,
        }
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    /// For pairing anew. A handshake in progress then ends with
    /// [`LinkError::Stale`].
    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    /// Writes a hello into `out` and returns its length. Any earlier handshake
    /// is abandoned, so its reply and ack are no longer accepted.
    pub fn start(
        &mut self,
        entropy: &mut impl Entropy,
        out: &mut [u8],
    ) -> Result<usize, LinkError<S::Error>> {
        self.state = InitiatorState::Idle;
        let out = out.get_mut(..HELLO_LEN).ok_or(LinkError::BufferTooSmall)?;
        let record = self.store.load().map_err(LinkError::Store)?;
        let mut noise =
            noise_state(&record, &record.current, true, entropy).map_err(LinkError::widen)?;
        out[0] = MessageType::Hello as u8;
        noise
            .write_message(&[], &mut out[TYPE_LEN..])
            .map_err(|_| LinkError::Rejected)?;
        self.state = InitiatorState::AwaitReply { noise, record };
        Ok(HELLO_LEN)
    }

    /// Takes the reply and writes the confirm into `out`. A rejected reply
    /// leaves the handshake waiting for the real one.
    pub fn read_reply(&mut self, message: &[u8], out: &mut [u8]) -> Result<usize, LinkError> {
        let InitiatorState::AwaitReply { noise, record } = &self.state else {
            return Err(LinkError::OutOfOrder);
        };
        check(message, MessageType::Reply, REPLY_LEN)?;
        if out.len() < CONFIRM_LEN {
            return Err(LinkError::BufferTooSmall);
        }
        // A failed read spoils the Noise state, so work on a copy.
        let mut noise = noise.clone();
        let mut contribution = Zeroizing::new([0; KEY_LEN]);
        noise
            .read_message(&message[TYPE_LEN..], &mut *contribution)
            .map_err(|_| LinkError::Rejected)?;
        let next = next_secret(&noise, &contribution);
        let mut session = Session::from_handshake(&noise, true);
        let len = session.seal_as(MessageType::Confirm, &[], out)?;
        let record = record.clone();
        self.state = InitiatorState::AwaitAck {
            session,
            record,
            next,
        };
        Ok(len)
    }

    /// Takes the ack, stores the new secret and returns the session.
    ///
    /// On a store error the old secret stays, which the responder still
    /// accepts; start again.
    pub fn read_ack(&mut self, message: &[u8]) -> Result<Session, LinkError<S::Error>> {
        let InitiatorState::AwaitAck {
            session,
            record: started_from,
            next,
        } = &mut self.state
        else {
            return Err(LinkError::OutOfOrder);
        };
        check(message, MessageType::Ack, ACK_LEN).map_err(LinkError::widen)?;
        session
            .open_as(MessageType::Ack, message, &mut [])
            .map_err(LinkError::widen)?;
        // Never write over a pairing made since this handshake began.
        let mut record = self.store.load().map_err(LinkError::Store)?;
        if record != *started_from {
            return Err(LinkError::Stale);
        }
        record.current = **next;
        record.previous = None;
        self.store.save(&record).map_err(LinkError::Store)?;
        match core::mem::replace(&mut self.state, InitiatorState::Idle) {
            InitiatorState::AwaitAck { session, .. } => Ok(session),
            _ => Err(LinkError::OutOfOrder),
        }
    }
}

/// The dongle's side of a handshake.
pub struct Responder {
    /// `None` once the confirm has been accepted.
    pending: Option<Pending>,
}

struct Pending {
    session: Session,
    /// The record this handshake started from.
    record: PairingRecord,
    /// The secret the initiator used.
    used: Secret,
    next: Secret,
}

impl Responder {
    /// Takes a hello, writes the reply into `out` and returns the handshake and
    /// the reply's length. Stores nothing.
    pub fn accept(
        record: &PairingRecord,
        hello: &[u8],
        entropy: &mut impl Entropy,
        out: &mut [u8],
    ) -> Result<(Self, usize), LinkError> {
        check(hello, MessageType::Hello, HELLO_LEN)?;
        let out = out.get_mut(..REPLY_LEN).ok_or(LinkError::BufferTooSmall)?;
        let (mut noise, used) = read_hello(record, hello, entropy)?;

        let mut contribution = Zeroizing::new([0; KEY_LEN]);
        entropy.fill(&mut *contribution)?;
        out[0] = MessageType::Reply as u8;
        noise
            .write_message(&*contribution, &mut out[TYPE_LEN..])
            .map_err(|_| LinkError::Rejected)?;

        let pending = Pending {
            session: Session::from_handshake(&noise, false),
            record: record.clone(),
            used,
            next: next_secret(&noise, &contribution),
        };
        Ok((
            Self {
                pending: Some(pending),
            },
            REPLY_LEN,
        ))
    }

    /// Takes the confirm, stores the new secret, writes the ack into `out` and
    /// returns the session and the ack's length.
    pub fn read_confirm<S: PairingStore>(
        &mut self,
        message: &[u8],
        store: &mut S,
        out: &mut [u8],
    ) -> Result<(ResponderSession, usize), LinkError<S::Error>> {
        let pending = self.pending.as_mut().ok_or(LinkError::OutOfOrder)?;
        check(message, MessageType::Confirm, CONFIRM_LEN).map_err(LinkError::widen)?;
        if out.len() < ACK_LEN {
            return Err(LinkError::BufferTooSmall);
        }
        pending
            .session
            .open_as(MessageType::Confirm, message, &mut [])
            .map_err(LinkError::widen)?;

        // Another handshake or a new pairing may have moved the record on;
        // writing over it could leave the initiator with neither secret.
        let mut record = store.load().map_err(LinkError::Store)?;
        let pending = self.pending.take().ok_or(LinkError::OutOfOrder)?;
        if record != pending.record {
            return Err(LinkError::Stale);
        }
        record.current = *pending.next;
        record.previous = Some(*pending.used);
        store.save(&record).map_err(LinkError::Store)?;

        let mut session = pending.session;
        let len = session
            .seal_as(MessageType::Ack, &[], out)
            .map_err(LinkError::widen)?;
        let session = ResponderSession {
            session,
            secret: pending.next,
            retiring: true,
        };
        Ok((session, len))
    }
}

/// The dongle's established session.
pub struct ResponderSession {
    session: Session,
    /// The secret this handshake stored as `current`.
    secret: Secret,
    /// Whether the previous secret may still need to be dropped.
    retiring: bool,
}

impl ResponderSession {
    /// As [`Session::seal`].
    pub fn seal(&mut self, plaintext: &[u8], out: &mut [u8]) -> Result<usize, LinkError> {
        self.session.seal(plaintext, out)
    }

    /// As [`Session::open`]. The first valid message shows that the initiator
    /// has stored the new secret, so the previous one is dropped from `store`.
    /// If the store fails, the message is still returned and the next one tries
    /// again.
    pub fn open<S: PairingStore>(
        &mut self,
        message: &[u8],
        out: &mut [u8],
        store: &mut S,
    ) -> Result<usize, LinkError> {
        let len = self.session.open(message, out)?;
        if self.retiring {
            self.retiring = !retire_previous(&self.secret, store);
        }
        Ok(len)
    }
}

/// Returns whether nothing is left to do.
fn retire_previous(secret: &Secret, store: &mut impl PairingStore) -> bool {
    let Ok(mut record) = store.load() else {
        return false;
    };
    // A newer handshake or pairing has its own previous secret.
    if record.current != **secret || record.previous.is_none() {
        return true;
    }
    record.previous = None;
    store.save(&record).is_ok()
}

fn check(message: &[u8], kind: MessageType, len: usize) -> Result<(), LinkError> {
    // Exact lengths: `noise-protocol` panics on a short message.
    if message.len() == len && MessageType::of(message) == Some(kind) {
        Ok(())
    } else {
        Err(LinkError::Malformed)
    }
}

/// Reads a hello with whichever of the two secrets it was made with.
fn read_hello(
    record: &PairingRecord,
    hello: &[u8],
    entropy: &mut impl Entropy,
) -> Result<(Noise, Secret), LinkError> {
    for secret in [Some(&record.current), record.previous.as_ref()]
        .into_iter()
        .flatten()
    {
        let mut noise = noise_state(record, secret, false, entropy)?;
        if noise.read_message(&hello[TYPE_LEN..], &mut []).is_ok() {
            return Ok((noise, Zeroizing::new(*secret)));
        }
    }
    Err(LinkError::Rejected)
}

fn noise_state(
    record: &PairingRecord,
    psk: &[u8; KEY_LEN],
    initiator: bool,
    entropy: &mut impl Entropy,
) -> Result<Noise, LinkError> {
    let mut ephemeral = Zeroizing::new([0; KEY_LEN]);
    entropy.fill(&mut *ephemeral)?;
    let mut noise = Noise::new(
        noise_kk_psk0(),
        initiator,
        PROLOGUE,
        Some(suite::secret(&record.local_private)),
        Some(suite::secret(&ephemeral)),
        Some(record.peer_public),
        None,
    );
    noise.push_psk(psk);
    Ok(noise)
}

/// The secret for the next session.
///
/// `contribution` travels under this session's ephemeral keys, so someone who
/// has learnt the current secret but only listens cannot follow the rotation.
/// The handshake hash ties it to this session and, through it, to the current
/// secret.
fn next_secret(noise: &Noise, contribution: &[u8; KEY_LEN]) -> Secret {
    let mut hash = Sha256::default();
    hash.input(ROTATE_LABEL);
    hash.input(noise.get_hash());
    hash.input(contribution);
    let mut next = Zeroizing::new([0; KEY_LEN]);
    next.copy_from_slice(hash.result().as_slice());
    next
}
