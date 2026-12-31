//! `CTAPHID_INIT` (CTAP 2.2 section 11.2.9.1.3).

use super::{Command, Fragmenter, Report, REPORT_LEN};

pub const INIT_NONCE_LEN: usize = 8;
/// Length of the response defined today. Later versions may append fields.
pub const INIT_RESPONSE_LEN: usize = 17;

/// The request: on [`BROADCAST_CID`](super::BROADCAST_CID) to allocate a
/// channel, on an allocated channel to resynchronize it. The nonce should be
/// random, to tell this response from another client's.
pub fn init_request(cid: u32, nonce: &[u8; INIT_NONCE_LEN]) -> Report {
    // Eight bytes are far below the limit and fit the first packet.
    Fragmenter::new(cid, Command::INIT, nonce)
        .ok()
        .and_then(|mut packets| packets.next())
        .unwrap_or([0; REPORT_LEN])
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities(pub u8);

impl Capabilities {
    pub const WINK: u8 = 0x01;
    pub const CBOR: u8 = 0x04;
    /// Set when `CTAPHID_MSG` is *not* implemented.
    pub const NMSG: u8 = 0x08;

    pub fn wink(self) -> bool {
        self.0 & Self::WINK != 0
    }

    pub fn cbor(self) -> bool {
        self.0 & Self::CBOR != 0
    }

    pub fn msg(self) -> bool {
        self.0 & Self::NMSG == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitResponse {
    pub nonce: [u8; INIT_NONCE_LEN],
    /// The allocated (or resynchronized) channel.
    pub channel: u32,
    pub protocol_version: u8,
    /// Major, minor, build. Vendor defined.
    pub device_version: [u8; 3],
    pub capabilities: Capabilities,
}

impl InitResponse {
    /// Reads a response message's data. `None` if it is too short; extra bytes
    /// are accepted, as the specification requires of a host.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let (nonce, rest) = data.split_first_chunk::<INIT_NONCE_LEN>()?;
        let (channel, rest) = rest.split_first_chunk::<4>()?;
        let [protocol_version, major, minor, build, capabilities] = *rest.first_chunk::<5>()?;
        Some(Self {
            nonce: *nonce,
            channel: u32::from_be_bytes(*channel),
            protocol_version,
            device_version: [major, minor, build],
            capabilities: Capabilities(capabilities),
        })
    }

    /// The response message's data, for the device side.
    pub fn encode(&self) -> [u8; INIT_RESPONSE_LEN] {
        let mut data = [0; INIT_RESPONSE_LEN];
        data[..8].copy_from_slice(&self.nonce);
        data[8..12].copy_from_slice(&self.channel.to_be_bytes());
        data[12] = self.protocol_version;
        data[13..16].copy_from_slice(&self.device_version);
        data[16] = self.capabilities.0;
        data
    }
}
