//! Settings from a browser, through the dongle:
//! `.planning/decisions/2026-12-31-companion-channel.md`.
//!
//! A message travels as one or two 64-byte reports in `CTAPHID` framing, vendor
//! command [`COMMAND`] on the reserved channel [`CHANNEL`]: on the dongle's
//! vendor HID interface, and over the radio one report to a
//! [`Frame::Companion`](crate::wire::Frame::Companion).
//!
//! ```text
//! request: version, ID (2, big endian), operation, body
//! answer:  version, ID, operation, status, body
//! ```
//!
//! | Operation | Code | Request body | Body of its `Ok` answer |
//! |---|---|---|---|
//! | [`Request::GetInfo`] | 0x01 | | [`Info`] |
//! | [`Request::SetBrightness`] | 0x02 | percent, 0 for automatic | |
//! | [`Request::SetScreenOff`] | 0x03 | seconds (2) | |
//! | [`Request::ApprovalOn`] | 0x10 | | |
//! | [`Request::RangeLockOn`] | 0x11 | | |
//! | [`Request::SetWifi`] | 0x12 | name length, name, password length, password | |
//! | [`Request::ClearWifi`] | 0x13 | | |
//! | [`Request::ApprovalOff`] | 0x20 | | |
//! | [`Request::RangeLockOff`] | 0x21 | | |
//!
//! [`Info`] is: flags (1 approval, 2 range lock, 4 `WiFi` set), battery percent
//! (0xff unknown), RSSI in dBm (signed, 127 unknown), brightness, seconds until
//! the screen goes dark (2), version length, version.
//!
//! What each operation is allowed to do is the key unit's to decide. The codec
//! only says what was asked, and the [dongle](DongleCompanion) reads no further
//! than the ID and operation.

mod dongle;
mod message;

pub use dongle::{DongleCompanion, FromPage, ANSWER_TIMEOUT_MS, ASKING_TIMEOUT_MS};
pub use message::{
    decode_answer, decode_request, Answer, Info, Refused, Request, Status, Wifi, MAX_PASSWORD_LEN,
    MAX_SSID_LEN, MAX_VERSION_LEN, MIN_PASSWORD_LEN,
};

use crate::ctaphid::{
    Command, Fragmenter, Packet, Reassembler, Report, CONT_DATA_LEN, INIT_DATA_LEN,
};

/// The vendor command.
pub const COMMAND: Command = Command::new(0x41);
/// The channel the messages run on. It is not allocated with `INIT`.
pub const CHANNEL: u32 = u32::from_be_bytes(*b"CONF");
/// Version of the message format.
pub const VERSION: u8 = 1;
/// Longest message: what two reports carry.
pub const MAX_LEN: usize = INIT_DATA_LEN + CONT_DATA_LEN;

/// A message's reports: at most two.
pub type Reports = [Option<Report>; 2];

/// One encoded message.
#[derive(Clone, Copy)]
pub struct Message {
    bytes: [u8; MAX_LEN],
    len: usize,
}

impl Message {
    /// `None` if two reports cannot carry it.
    pub fn new(data: &[u8]) -> Option<Self> {
        let mut bytes = [0; MAX_LEN];
        bytes.get_mut(..data.len())?.copy_from_slice(data);
        Some(Self {
            bytes,
            len: data.len(),
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn reports(&self) -> Reports {
        let mut out = [None; 2];
        // Never too long: `MAX_LEN` bounds it.
        if let Ok(packets) = Fragmenter::new(CHANNEL, COMMAND, self.as_bytes()) {
            for (slot, report) in out.iter_mut().zip(packets) {
                *slot = Some(report);
            }
        }
        out
    }
}

/// Reports back into messages, from one direction.
///
/// What is not a companion message is ignored: without the start of one there
/// is no ID to answer.
#[derive(Default)]
pub struct Inbox {
    reassembler: Reassembler<MAX_LEN>,
}

impl Inbox {
    pub const fn new() -> Self {
        Self {
            reassembler: Reassembler::new(),
        }
    }

    /// Drops a partly received message.
    pub fn reset(&mut self) {
        self.reassembler.reset();
    }

    pub fn push(&mut self, report: &Report) -> Option<Message> {
        let packet = Packet::parse(report);
        if packet.cid() != CHANNEL {
            return None;
        }
        // Every writer shares the channel, so the newest message wins over one
        // that was left unfinished.
        if matches!(packet, Packet::Init { .. }) {
            self.reassembler.reset();
        }
        let message = self.reassembler.push(report).ok().flatten()?;
        if message.command != COMMAND {
            return None;
        }
        Message::new(message.data)
    }
}
