//! A software authenticator that knows `INIT` and `PING` and refuses the rest.
//!
//! The dongle is one while it has no link to a key unit, and the desktop test
//! peer plays the key unit with one.

use super::{
    error_packet, Capabilities, Command, ErrorCode, Fragmenter, InitResponse, Packet, Reassembler,
    Report, BROADCAST_CID, FRAME_TIMEOUT_MS, INIT_NONCE_LEN, INIT_RESPONSE_LEN, RESERVED_CID,
};

/// Longest message accepted.
const MAX_LOCAL_MESSAGE: usize = 1024;

/// The reports to send back, in order.
pub enum Reply<'a> {
    None,
    One(Option<Report>),
    Message(Fragmenter<'a>),
}

impl Iterator for Reply<'_> {
    type Item = Report;

    fn next(&mut self) -> Option<Report> {
        match self {
            Reply::None => None,
            Reply::One(report) => report.take(),
            Reply::Message(fragments) => fragments.next(),
        }
    }
}

fn message(cid: u32, command: Command, data: &[u8]) -> Reply<'_> {
    match Fragmenter::new(cid, command, data) {
        Ok(fragments) => Reply::Message(fragments),
        Err(_) => Reply::One(Some(error_packet(cid, ErrorCode::OTHER))),
    }
}

pub struct Responder {
    reassembler: Reassembler<MAX_LOCAL_MESSAGE>,
    init_response: [u8; INIT_RESPONSE_LEN],
    last_channel: u32,
    device_version: [u8; 3],
    /// When the partly received message is given up, in milliseconds.
    deadline: u64,
}

impl Responder {
    pub const fn new() -> Self {
        Self::with_version([0, 1, 0])
    }

    /// `device_version` in the `INIT` response tells responders apart.
    pub const fn with_version(device_version: [u8; 3]) -> Self {
        Self {
            device_version,
            reassembler: Reassembler::new(),
            init_response: [0; INIT_RESPONSE_LEN],
            last_channel: RESERVED_CID,
            deadline: 0,
        }
    }

    /// When to call [`timeout`](Self::timeout): set while a message is partly
    /// received. Only that message's own packets move it.
    pub fn deadline(&self) -> Option<u64> {
        self.reassembler.pending_cid().map(|_| self.deadline)
    }

    /// The frame timeout expired: drop the partial message and say so.
    pub fn timeout(&mut self) -> Option<Report> {
        let cid = self.reassembler.pending_cid()?;
        self.reassembler.reset();
        Some(error_packet(cid, ErrorCode::MSG_TIMEOUT))
    }

    pub fn handle(&mut self, report: &Report, now_ms: u64) -> Reply<'_> {
        let cid = Packet::parse(report).cid();
        // Only the pending message's own packets, or the one that starts it,
        // move the deadline: traffic of other channels must not.
        if self.reassembler.pending_cid().is_none_or(|p| p == cid) {
            self.deadline = now_ms.saturating_add(FRAME_TIMEOUT_MS.into());
        }
        let request = match self.reassembler.push(report) {
            Ok(Some(request)) => request,
            Ok(None) => return Reply::None,
            Err(e) => return Reply::One(Some(error_packet(e.cid, e.code))),
        };
        let cid = request.cid;
        let error = |code| Reply::One(Some(error_packet(cid, code)));
        match request.command {
            Command::INIT => {
                let Ok(nonce) = <[u8; INIT_NONCE_LEN]>::try_from(request.data) else {
                    return error(ErrorCode::INVALID_LEN);
                };
                // On the broadcast channel, allocate; otherwise resynchronize.
                let channel = if cid == BROADCAST_CID {
                    self.last_channel = match self.last_channel.wrapping_add(1) {
                        BROADCAST_CID | RESERVED_CID => 1,
                        next => next,
                    };
                    self.last_channel
                } else {
                    cid
                };
                self.init_response = InitResponse {
                    nonce,
                    channel,
                    protocol_version: 2,
                    device_version: self.device_version,
                    capabilities: Capabilities(Capabilities::NMSG),
                }
                .encode();
                message(cid, Command::INIT, &self.init_response)
            }
            Command::PING => message(cid, Command::PING, request.data),
            // Never answered; there is nothing to cancel here.
            Command::CANCEL | Command::ERROR => Reply::None,
            _ => error(ErrorCode::INVALID_CMD),
        }
    }
}

impl Default for Responder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctaphid::{init_request, Packet};

    const NONCE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn only(mut reply: Reply<'_>) -> Report {
        let report = reply.next().expect("a reply");
        assert!(reply.next().is_none());
        report
    }

    fn error_code(report: &Report) -> u8 {
        match Packet::parse(report) {
            Packet::Init { command, data, .. } if command == Command::ERROR => data[0],
            other => panic!("not an error: {other:?}"),
        }
    }

    fn init(responder: &mut Responder, cid: u32) -> InitResponse {
        let report = only(responder.handle(&init_request(cid, &NONCE), 0));
        match Packet::parse(&report) {
            Packet::Init {
                cid: reply_cid,
                command,
                data,
                len,
            } => {
                assert_eq!(reply_cid, cid);
                assert_eq!(command, Command::INIT);
                InitResponse::parse(&data[..usize::from(len)]).expect("init response")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn broadcast_init_allocates_distinct_channels() {
        let mut responder = Responder::new();
        let first = init(&mut responder, BROADCAST_CID);
        let second = init(&mut responder, BROADCAST_CID);
        assert_eq!(first.nonce, NONCE);
        assert_ne!(first.channel, second.channel);
        assert!(!first.capabilities.cbor());
        assert!(!first.capabilities.msg());
    }

    #[test]
    fn init_on_a_channel_resynchronizes_it() {
        assert_eq!(init(&mut Responder::new(), 7).channel, 7);
    }

    #[test]
    fn channel_allocation_skips_reserved_values() {
        let mut responder = Responder::new();
        responder.last_channel = BROADCAST_CID - 1;
        assert_eq!(init(&mut responder, BROADCAST_CID).channel, 1);
    }

    #[test]
    fn ping_is_echoed_across_packets() {
        let data = [0xAB; 200];
        let mut responder = Responder::new();
        let mut echoed = Reassembler::<256>::new();
        let mut result = None;
        for report in Fragmenter::new(5, Command::PING, &data).unwrap() {
            for reply in responder.handle(&report, 0) {
                if let Some(m) = echoed.push(&reply).unwrap() {
                    result = Some(m.data.to_vec());
                }
            }
        }
        assert_eq!(result.as_deref(), Some(&data[..]));
    }

    #[test]
    fn other_commands_are_refused() {
        let report = Fragmenter::new(5, Command::CBOR, &[4])
            .unwrap()
            .next()
            .unwrap();
        let reply = only(Responder::new().handle(&report, 0));
        assert_eq!(error_code(&reply), ErrorCode::INVALID_CMD.0);
    }

    #[test]
    fn a_stalled_message_times_out_once() {
        let mut responder = Responder::new();
        let first = Fragmenter::new(5, Command::PING, &[0; 100])
            .unwrap()
            .next()
            .unwrap();
        assert!(responder.handle(&first, 0).next().is_none());
        assert!(responder.deadline().is_some());
        let reply = responder.timeout().expect("an error");
        assert_eq!(error_code(&reply), ErrorCode::MSG_TIMEOUT.0);
        assert!(responder.timeout().is_none());
    }

    #[test]
    fn only_the_pending_channel_moves_the_deadline() {
        let data = [0; 200];
        let mut responder = Responder::new();
        let mut reports = Fragmenter::new(5, Command::PING, &data).unwrap();
        let mut next = || reports.next().unwrap();
        assert_eq!(responder.deadline(), None);
        responder.handle(&next(), 1000);
        assert_eq!(responder.deadline(), Some(1500));
        // Another channel: refused as busy, or a stray continuation.
        let other = Fragmenter::new(6, Command::PING, &[0; 100]).unwrap();
        for report in other {
            responder.handle(&report, 1400);
            assert_eq!(responder.deadline(), Some(1500));
        }
        responder.handle(&next(), 1400);
        assert_eq!(responder.deadline(), Some(1900));
    }
}
