//! CTAPHID, the USB HID transport of CTAP.
//!
//! Behaviour follows section 11.2 of the FIDO "Client to Authenticator
//! Protocol (CTAP)" specification, version 2.2, Proposed Standard 2025-07-14.
//!
//! - [`Packet`] and [`Fragmenter`]: 64-byte reports, and a message split into
//!   them.
//! - [`Reassembler`]: reports back into a message.
//! - [`Exchange`]: the host side of one request and its response (the key unit
//!   talking to the YubiKey).
//! - [`InitResponse`] and [`init_request`]: channel allocation and resync.
//! - [`Responder`]: a minimal authenticator, for when there is none.
//!
//! Nothing here reads a clock. The caller owns the timeouts, using
//! [`FRAME_TIMEOUT_MS`] and [`TRANSACTION_TIMEOUT_MS`], and calls `reset` when
//! one expires.

mod exchange;
mod init;
mod packet;
mod reassembly;
mod responder;

pub use exchange::{Event, Exchange, ExchangeError};
pub use init::{init_request, Capabilities, InitResponse, INIT_NONCE_LEN, INIT_RESPONSE_LEN};
pub use packet::{
    error_packet, keepalive_packet, Command, ErrorCode, Fragmenter, KeepaliveStatus,
    MessageTooLong, Packet,
};
pub use reassembly::{Message, Reassembler, ReassemblyError};
pub use responder::{Reply, Responder};

/// Size of every HID report, on a full-speed device.
pub const REPORT_LEN: usize = 64;
/// One report, without a HID report ID byte.
pub type Report = [u8; REPORT_LEN];

/// Payload bytes in an initialization packet.
pub const INIT_DATA_LEN: usize = REPORT_LEN - 7;
/// Payload bytes in a continuation packet.
pub const CONT_DATA_LEN: usize = REPORT_LEN - 5;
/// Highest continuation sequence number.
pub const MAX_SEQ: u8 = 0x7f;
/// Longest message the framing can carry: 7609 bytes.
pub const MAX_MESSAGE_LEN: usize = INIT_DATA_LEN + (MAX_SEQ as usize + 1) * CONT_DATA_LEN;

/// Channel used to ask for a new channel.
pub const BROADCAST_CID: u32 = 0xffff_ffff;
/// Channel that is never valid.
pub const RESERVED_CID: u32 = 0;

/// Longest wait between two packets of one message. The specification leaves
/// timeouts to the implementation; this is `U2FHID_FRAME_TIMEOUT` from the
/// U2F HID reference header.
pub const FRAME_TIMEOUT_MS: u32 = 500;
/// Longest wait for a silent peer, `U2FHID_TRANS_TIMEOUT` from the same header.
/// A keepalive restarts it.
pub const TRANSACTION_TIMEOUT_MS: u32 = 3000;
