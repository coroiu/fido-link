//! Packet layout (CTAP 2.2 section 11.2.4) and the codes carried in packets.

use super::{Report, CONT_DATA_LEN, INIT_DATA_LEN, MAX_MESSAGE_LEN, MAX_SEQ, REPORT_LEN};

/// Bit 7 of byte 4: set in an initialization packet.
const INIT_FLAG: u8 = 0x80;

/// A CTAPHID command, without the initialization packet's bit 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command(u8);

impl Command {
    pub const PING: Self = Self(0x01);
    pub const MSG: Self = Self(0x03);
    pub const LOCK: Self = Self(0x04);
    pub const INIT: Self = Self(0x06);
    pub const WINK: Self = Self(0x08);
    pub const CBOR: Self = Self(0x10);
    pub const CANCEL: Self = Self(0x11);
    pub const KEEPALIVE: Self = Self(0x3b);
    pub const ERROR: Self = Self(0x3f);

    /// Bit 7 of `code` is ignored. Vendor commands are 0x40 to 0x7f.
    pub const fn new(code: u8) -> Self {
        Self(code & !INIT_FLAG)
    }

    pub const fn code(self) -> u8 {
        self.0
    }
}

/// Data byte of a `CTAPHID_ERROR` response. Unknown codes are kept as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorCode(pub u8);

impl ErrorCode {
    pub const INVALID_CMD: Self = Self(0x01);
    pub const INVALID_PAR: Self = Self(0x02);
    pub const INVALID_LEN: Self = Self(0x03);
    pub const INVALID_SEQ: Self = Self(0x04);
    pub const MSG_TIMEOUT: Self = Self(0x05);
    pub const CHANNEL_BUSY: Self = Self(0x06);
    pub const LOCK_REQUIRED: Self = Self(0x0a);
    pub const INVALID_CHANNEL: Self = Self(0x0b);
    pub const OTHER: Self = Self(0x7f);
}

/// Data byte of a `CTAPHID_KEEPALIVE`. Unknown codes are kept as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepaliveStatus(pub u8);

impl KeepaliveStatus {
    pub const PROCESSING: Self = Self(1);
    /// Waiting for the user to touch the authenticator.
    pub const UP_NEEDED: Self = Self(2);
}

/// One parsed report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    Init {
        cid: u32,
        command: Command,
        /// Length of the whole message, not of this packet's data.
        len: u16,
        /// The whole data area, padding included.
        data: &'a [u8; INIT_DATA_LEN],
    },
    Continuation {
        cid: u32,
        seq: u8,
        /// The whole data area, padding included.
        data: &'a [u8; CONT_DATA_LEN],
    },
}

impl<'a> Packet<'a> {
    /// Every 64-byte report has one of the two layouts, so this cannot fail.
    /// Whether the fields make sense is for the reassembler to decide.
    pub fn parse(report: &'a Report) -> Self {
        let [c0, c1, c2, c3, kind, rest @ ..] = report;
        let cid = u32::from_be_bytes([*c0, *c1, *c2, *c3]);
        if kind & INIT_FLAG == 0 {
            Packet::Continuation {
                cid,
                seq: *kind,
                data: rest,
            }
        } else {
            let [hi, lo, data @ ..] = rest;
            Packet::Init {
                cid,
                command: Command::new(*kind),
                len: u16::from_be_bytes([*hi, *lo]),
                data,
            }
        }
    }

    pub fn cid(&self) -> u32 {
        match *self {
            Packet::Init { cid, .. } | Packet::Continuation { cid, .. } => cid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageTooLong;

/// The reports that carry one message, in order, padded with zeros.
#[derive(Clone, Debug)]
pub struct Fragmenter<'a> {
    cid: u32,
    command: Command,
    data: &'a [u8],
    sent: usize,
    /// `None` until the initialization packet has been produced.
    seq: Option<u8>,
}

impl<'a> Fragmenter<'a> {
    pub fn new(cid: u32, command: Command, data: &'a [u8]) -> Result<Self, MessageTooLong> {
        if data.len() > MAX_MESSAGE_LEN {
            return Err(MessageTooLong);
        }
        Ok(Self {
            cid,
            command,
            data,
            sent: 0,
            seq: None,
        })
    }
}

impl Iterator for Fragmenter<'_> {
    type Item = Report;

    fn next(&mut self) -> Option<Report> {
        let mut report = [0; REPORT_LEN];
        report[..4].copy_from_slice(&self.cid.to_be_bytes());
        let start = match self.seq {
            None => {
                report[4] = self.command.code() | INIT_FLAG;
                // `new` bounds the length well below `u16::MAX`.
                report[5..7].copy_from_slice(&(self.data.len() as u16).to_be_bytes());
                self.seq = Some(0);
                7
            }
            Some(seq) => {
                if self.sent >= self.data.len() {
                    return None;
                }
                debug_assert!(seq <= MAX_SEQ);
                report[4] = seq;
                self.seq = Some(seq + 1);
                5
            }
        };
        let rest = &self.data[self.sent..];
        let n = rest.len().min(REPORT_LEN - start);
        report[start..start + n].copy_from_slice(&rest[..n]);
        self.sent += n;
        Some(report)
    }
}

fn single_byte_packet(cid: u32, command: Command, byte: u8) -> Report {
    let mut report = [0; REPORT_LEN];
    report[..4].copy_from_slice(&cid.to_be_bytes());
    report[4] = command.code() | INIT_FLAG;
    report[6] = 1;
    report[7] = byte;
    report
}

/// A `CTAPHID_ERROR` response.
pub fn error_packet(cid: u32, code: ErrorCode) -> Report {
    single_byte_packet(cid, Command::ERROR, code.0)
}

/// A `CTAPHID_KEEPALIVE`.
pub fn keepalive_packet(cid: u32, status: KeepaliveStatus) -> Report {
    single_byte_packet(cid, Command::KEEPALIVE, status.0)
}
