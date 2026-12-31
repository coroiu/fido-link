//! Encrypted link between the key unit and the dongle.
//!
//! The handshake is `Noise_KKpsk0_25519_ChaChaPoly_SHA256`:
//!
//! * **KK**: both sides already hold the other's static public key from USB
//!   pairing, so both are authenticated and no identity is sent over the air.
//! * **psk0**: the rotating pairing secret is mixed in before the first message,
//!   so a stolen static key alone cannot even start a handshake, and the
//!   responder learns from the first message which of its two secrets applies.
//! * The ephemeral keys give every session fresh keys with forward secrecy.
//!
//! The initiator is meant to be the key unit (it wakes and connects), the
//! responder the dongle. Messages, in order:
//!
//! | # | Direction | Type    | Meaning                                  | Length |
//! |---|-----------|---------|------------------------------------------|--------|
//! | 1 | I to R    | hello   | Noise message 1                          | [`HELLO_LEN`] |
//! | 2 | R to I    | reply   | Noise message 2, rotation contribution   | [`REPLY_LEN`] |
//! | 3 | I to R    | confirm | proves the initiator is live             | [`CONFIRM_LEN`] |
//! | 4 | R to I    | ack     | the responder has stored the new secret  | [`ACK_LEN`] |
//! | - | both      | data    | counter, ciphertext, tag                 | n + [`DATA_OVERHEAD`] |
//!
//! # Secret rotation
//!
//! Each handshake derives the next pairing secret. The responder stores it on a
//! valid confirm, keeping the secret just used as `previous`; the initiator
//! stores it on a valid ack. So the initiator's secret is always the
//! responder's `current` or `previous`, wherever the exchange is cut off.
//! The first data message from the initiator shows that it has the new secret,
//! and the responder drops `previous`. Nothing replayed changes stored state.
//!
//! This relies on [`PairingStore::save`] being durable when it returns: a
//! record lost to a power cut after the other board has moved on means pairing
//! again. It also relies on there being one [`Initiator`] per stored record.
//!
//! # Caller's part
//!
//! * Time out an unfinished handshake and start a new one.
//! * Keep an established session until a new handshake has produced the next
//!   one: a replayed hello gets a reply but never a confirm.
//! * For the same reason a new hello must not displace a pending [`Responder`],
//!   or replaying old hellos would keep the real confirm from ever fitting.
//!   Hold more than one and try the confirm on each, or ignore hellos until the
//!   pending one times out.
//! * Data messages need [`DATA_OVERHEAD`] extra bytes: negotiate an MTU that
//!   fits a report plus that.
//! * The link must deliver in order; a message older than one already accepted
//!   is rejected as a replay.

mod handshake;
mod record;
mod session;
mod suite;

pub use handshake::{Initiator, Responder, ResponderSession};
pub use record::{Identity, PairingRecord, PairingStore, RECORD_LEN};
pub use session::Session;

/// Length of a key or pairing secret.
pub const KEY_LEN: usize = 32;
/// Authentication tag length.
const TAG_LEN: usize = 16;
const COUNTER_LEN: usize = 8;
/// Message type byte, first byte of every message.
const TYPE_LEN: usize = 1;

pub const HELLO_LEN: usize = TYPE_LEN + KEY_LEN + TAG_LEN;
pub const REPLY_LEN: usize = TYPE_LEN + KEY_LEN + KEY_LEN + TAG_LEN;
pub const CONFIRM_LEN: usize = DATA_OVERHEAD;
pub const ACK_LEN: usize = DATA_OVERHEAD;
/// Bytes a data message adds to its plaintext.
pub const DATA_OVERHEAD: usize = TYPE_LEN + COUNTER_LEN + TAG_LEN;

/// First byte of a message, for the caller to dispatch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    Hello = 1,
    Reply = 2,
    Confirm = 3,
    Ack = 4,
    Data = 5,
}

impl MessageType {
    /// The type of a received message, if it has a known one.
    pub fn of(message: &[u8]) -> Option<Self> {
        match message.first()? {
            1 => Some(Self::Hello),
            2 => Some(Self::Reply),
            3 => Some(Self::Confirm),
            4 => Some(Self::Ack),
            5 => Some(Self::Data),
            _ => None,
        }
    }
}

/// Source of cryptographically secure random bytes, supplied by the caller.
///
/// The ESP32-S3 hardware RNG is only good while the radio (or another entropy
/// source) is active: implementations must return [`EntropyUnavailable`]
/// otherwise.
pub trait Entropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntropyUnavailable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError<S = core::convert::Infallible> {
    /// Wrong length or message type.
    Malformed,
    /// Authentication failed: tampered, wrong pairing, or another session.
    Rejected,
    /// Data counter not newer than the last accepted one.
    Replay,
    /// The message does not fit the current step.
    OutOfOrder,
    /// The pairing record changed since this handshake began; start again.
    Stale,
    /// The output buffer is too small.
    BufferTooSmall,
    /// The data counter is used up; start a new session.
    Exhausted,
    Entropy(EntropyUnavailable),
    Store(S),
}

impl<S> From<EntropyUnavailable> for LinkError<S> {
    fn from(e: EntropyUnavailable) -> Self {
        Self::Entropy(e)
    }
}

impl LinkError {
    /// Widens an error that cannot be a store error.
    fn widen<S>(self) -> LinkError<S> {
        match self {
            Self::Malformed => LinkError::Malformed,
            Self::Rejected => LinkError::Rejected,
            Self::Replay => LinkError::Replay,
            Self::OutOfOrder => LinkError::OutOfOrder,
            Self::Stale => LinkError::Stale,
            Self::BufferTooSmall => LinkError::BufferTooSmall,
            Self::Exhausted => LinkError::Exhausted,
            Self::Entropy(e) => LinkError::Entropy(e),
            Self::Store(never) => match never {},
        }
    }
}
