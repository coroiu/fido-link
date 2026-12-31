//! Pairing over the cable.
//!
//! The key unit is the USB host, the dongle the device. The two speak
//! `CTAPHID` vendor command [`COMMAND`] on the reserved channel [`CHANNEL`],
//! which the dongle answers itself and never relays. Nothing of this goes over
//! the radio.
//!
//! | # | Direction   | Message |
//! |---|-------------|---------|
//! | 1 | key to dongle | begin: version, key unit's public key |
//! |   | dongle to key | keepalive (user presence needed) until its button is pressed |
//! | 2 | dongle to key | keys: dongle's public key, the pairing secret |
//! | 3 | key to dongle | commit: proof that message 2 arrived |
//! | 4 | dongle to key | committed: the dongle has stored the pairing |
//!
//! The dongle stores nothing without a button press made after message 1. It
//! stores before the key unit does, so a pairing cut off in between leaves the
//! boards disagreeing: pair again.
//!
//! Anything that can reach the dongle's HID interface can send message 1. It
//! gets nowhere without the button, so the user must press it only when pairing.

mod device;
mod host;
mod store;

use sha2::{Digest, Sha256};

use crate::ctaphid::{Command, Fragmenter, Packet, Report};
use crate::link::KEY_LEN;

pub use device::{DeviceReply, PairingDevice, BUTTON_TIMEOUT_MS};
pub use host::{HostStep, PairError, PairingHost};
pub use store::{SlotError, SlotStore, Slots, IMAGE_LEN, SLOTS};

/// The vendor command.
pub const COMMAND: Command = Command::new(0x40);
/// The channel pairing runs on. It is not allocated with `INIT`: an
/// authenticator hands channels out from the bottom, far from here.
pub const CHANNEL: u32 = u32::from_be_bytes(*b"PAIR");

const VERSION: u8 = 1;
const BEGIN: u8 = 1;
const COMMIT: u8 = 2;
const FAILED: u8 = 0xff;
const PROOF_LABEL: &[u8] = b"fido-link pair commit";

/// Longest message: the keys.
const MAX_LEN: usize = 1 + 2 * KEY_LEN;

/// A message's reports: at most two.
pub type Reports = [Option<Report>; 2];

const _: () = assert!(MAX_LEN <= crate::ctaphid::INIT_DATA_LEN + crate::ctaphid::CONT_DATA_LEN);

/// Whether a report belongs to pairing, and so is not to be relayed.
pub fn is_pairing(report: &Report) -> bool {
    Packet::parse(report).cid() == CHANNEL
}

fn reports(data: &[u8]) -> Reports {
    let mut out = [None; 2];
    // Never too long: `MAX_LEN` fits.
    if let Ok(packets) = Fragmenter::new(CHANNEL, COMMAND, data) {
        for (slot, report) in out.iter_mut().zip(packets) {
            *slot = Some(report);
        }
    }
    out
}

fn proof(secret: &[u8], key_public: &[u8], dongle_public: &[u8]) -> [u8; KEY_LEN] {
    Sha256::new()
        .chain_update(PROOF_LABEL)
        .chain_update(secret)
        .chain_update(key_public)
        .chain_update(dongle_public)
        .finalize()
        .into()
}

/// Why the dongle gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Its button was not pressed in time.
    NoButton,
    /// A message it does not understand, or out of turn.
    BadMessage,
    /// It could not store the pairing.
    Store,
    /// It could not make keys.
    Entropy,
    Unknown,
}

impl Refusal {
    fn code(self) -> u8 {
        match self {
            Self::NoButton => 1,
            Self::BadMessage => 2,
            Self::Store => 3,
            Self::Entropy => 4,
            Self::Unknown => 0,
        }
    }

    fn from_code(code: u8) -> Self {
        match code {
            1 => Self::NoButton,
            2 => Self::BadMessage,
            3 => Self::Store,
            4 => Self::Entropy,
            _ => Self::Unknown,
        }
    }
}
