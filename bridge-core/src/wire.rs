//! What the two boards say to each other over the radio.
//!
//! A [`Frame`] is the plaintext of the link: the encrypted session
//! ([`link`](crate::link)) is meant to seal exactly these bytes, so nothing here
//! authenticates, encrypts or counts. A development link sends them as they are.
//!
//! Over BLE the dongle is the peripheral and the key unit the central. One
//! message is one GATT write or notification, delivered in order:
//!
//! | Characteristic    | Direction | GATT operation      |
//! |-------------------|-----------|---------------------|
//! | [`TO_DONGLE_UUID`] | key unit to dongle | write with response |
//! | [`TO_KEY_UUID`]    | dongle to key unit | notification        |

use crate::ctaphid::{Report, REPORT_LEN};
use crate::link::DATA_OVERHEAD;

pub const SERVICE_UUID: u128 = 0x7d1a_0001_52c4_4d0e_9b3a_6f1d_c2e8_4a10;
/// The key unit writes its frames here.
pub const TO_DONGLE_UUID: u128 = 0x7d1a_0002_52c4_4d0e_9b3a_6f1d_c2e8_4a10;
/// The dongle notifies its frames here.
pub const TO_KEY_UUID: u128 = 0x7d1a_0003_52c4_4d0e_9b3a_6f1d_c2e8_4a10;

/// Type byte of a report. Above the [`MessageType`](crate::link::MessageType)
/// values, so a plaintext frame is never taken for a session message.
const REPORT: u8 = 0x81;

/// Longest encoded frame.
pub const MAX_FRAME_LEN: usize = 1 + REPORT_LEN;
/// Longest message on the radio, once the session has wrapped a frame.
pub const MAX_PACKET_LEN: usize = MAX_FRAME_LEN + DATA_OVERHEAD;
/// Smallest ATT MTU that carries [`MAX_PACKET_LEN`]: 3 bytes go to ATT.
pub const MIN_ATT_MTU: u16 = MAX_PACKET_LEN as u16 + 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// One raw CTAPHID report, in either direction.
    Report(Report),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    UnknownType,
    WrongLength,
}

impl Frame {
    /// The frame's bytes, written into `out`.
    pub fn encode<'a>(&self, out: &'a mut [u8; MAX_FRAME_LEN]) -> &'a [u8] {
        let Frame::Report(report) = self;
        out[0] = REPORT;
        out[1..].copy_from_slice(report);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        match bytes.split_first() {
            Some((&REPORT, payload)) => Report::try_from(payload)
                .map(Frame::Report)
                .map_err(|_| FrameError::WrongLength),
            Some(_) => Err(FrameError::UnknownType),
            None => Err(FrameError::WrongLength),
        }
    }
}
