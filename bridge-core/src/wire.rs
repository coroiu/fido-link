//! What the two boards say to each other over the radio.
//!
//! A [`Frame`] is the plaintext of the link: the encrypted session
//! ([`tunnel`](crate::tunnel)) seals exactly these bytes, so nothing here
//! authenticates, encrypts or counts. Only a development link, behind the
//! firmware's `plaintext-link` feature, sends them as they are.
//!
//! Over BLE the dongle is the peripheral and the key unit the central. One
//! message is one GATT write or notification, delivered in order. The key unit
//! paces its writes with [`WritePacer`]:
//!
//! | Characteristic    | Direction | GATT operation      |
//! |-------------------|-----------|---------------------|
//! | [`TO_DONGLE_UUID`] | key unit to dongle | write, mostly without response |
//! | [`TO_KEY_UUID`]    | dongle to key unit | notification        |

use core::fmt;

use crate::ctaphid::{Report, REPORT_LEN};
use crate::link::DATA_OVERHEAD;

pub const SERVICE_UUID: u128 = 0x7d1a_0001_52c4_4d0e_9b3a_6f1d_c2e8_4a10;
/// The key unit writes its frames here. `0x0002` was this characteristic before
/// it took writes without response: a computer that remembers the old attribute
/// table must not take the one for the other.
pub const TO_DONGLE_UUID: u128 = 0x7d1a_0004_52c4_4d0e_9b3a_6f1d_c2e8_4a10;
/// The dongle notifies its frames here.
pub const TO_KEY_UUID: u128 = 0x7d1a_0003_52c4_4d0e_9b3a_6f1d_c2e8_4a10;

/// Type byte of a report. Above the [`MessageType`](crate::link::MessageType)
/// values, so a plaintext frame is never taken for a session message.
const REPORT: u8 = 0x81;
/// Type byte of a companion frame. Firmware that does not know it ignores it
/// ([`tunnel`](crate::tunnel)), and so must any later type be ignored.
const COMPANION: u8 = 0x82;

/// Longest encoded frame.
pub const MAX_FRAME_LEN: usize = 1 + REPORT_LEN;
/// Longest message on the radio, once the session has wrapped a frame.
pub const MAX_PACKET_LEN: usize = MAX_FRAME_LEN + DATA_OVERHEAD;
/// Smallest ATT MTU that carries [`MAX_PACKET_LEN`]: 3 bytes go to ATT.
pub const MIN_ATT_MTU: u16 = MAX_PACKET_LEN as u16 + 3;

/// Most writes the central may have on the way: the last of them asks for a
/// response. The dongle drops a write it has no room to queue, so this must not
/// exceed its receive queue.
pub const WRITE_WINDOW: u8 = 6;

/// Which writes ask for a response. A write without one costs no round trip,
/// but only a response says that the dongle has taken what was sent before it.
/// One per connection.
#[derive(Debug, Default)]
pub struct WritePacer {
    unconfirmed: u8,
}

impl WritePacer {
    pub const fn new() -> Self {
        Self { unconfirmed: 0 }
    }

    /// Whether the next write must ask for a response, and be waited for
    /// before anything else is sent.
    pub fn confirm_next(&mut self) -> bool {
        self.unconfirmed += 1;
        let confirm = self.unconfirmed >= WRITE_WINDOW;
        if confirm {
            self.unconfirmed = 0;
        }
        confirm
    }
}

/// `Debug` leaves a companion report's bytes out: they may carry a `WiFi`
/// password.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// One raw CTAPHID report, in either direction.
    Report(Report),
    /// One report of a [`companion`](crate::companion) message, in either
    /// direction. Never a CTAPHID report for the authenticator or the
    /// computer's FIDO interface.
    Companion(Report),
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Frame::Report(report) => f.debug_tuple("Report").field(report).finish(),
            Frame::Companion(_) => f.write_str("Companion(..)"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    UnknownType,
    WrongLength,
}

impl Frame {
    /// The frame's bytes, written into `out`.
    pub fn encode<'a>(&self, out: &'a mut [u8; MAX_FRAME_LEN]) -> &'a [u8] {
        let (kind, report) = match self {
            Frame::Report(report) => (REPORT, report),
            Frame::Companion(report) => (COMPANION, report),
        };
        out[0] = kind;
        out[1..].copy_from_slice(report);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        let (&kind, payload) = bytes.split_first().ok_or(FrameError::WrongLength)?;
        let frame = match kind {
            REPORT => Frame::Report,
            COMPANION => Frame::Companion,
            _ => return Err(FrameError::UnknownType),
        };
        Report::try_from(payload)
            .map(frame)
            .map_err(|_| FrameError::WrongLength)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_window_ends_in_a_confirmed_write() {
        let mut pacer = WritePacer::new();
        let mut unconfirmed = 0;
        let mut confirmed = 0;
        for _ in 0..10 * u32::from(WRITE_WINDOW) {
            if pacer.confirm_next() {
                confirmed += 1;
                unconfirmed = 0;
            } else {
                unconfirmed += 1;
                assert!(unconfirmed < WRITE_WINDOW);
            }
        }
        assert_eq!(confirmed, 10);
    }
}
