//! The fake key unit's behaviour, apart from the radio: CTAPHID in front of the
//! software [`Authenticator`].

pub mod authenticator;
pub mod companion;

pub use authenticator::{Authenticator, Verification};
use bridge_core::ctaphid::{
    error_packet, Capabilities, Command, ErrorCode, Fragmenter, InitResponse, Packet, Reassembler,
    Report, BROADCAST_CID, FRAME_TIMEOUT_MS, INIT_NONCE_LEN, MAX_MESSAGE_LEN, RESERVED_CID,
};

/// The version the fake key answers `INIT` with, so that its replies cannot be
/// taken for those of a dongle answering on its own.
pub const FAKE_VERSION: [u8; 3] = [0xfa, 0x4e, 0x01];

/// How the fake key behaves, to reach the dongle's error paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    /// Takes requests and never answers.
    Silent,
    /// Disconnects at the first request that is not `INIT`.
    Drop,
    /// Disconnects once at such a request, and answers it after reconnecting.
    Late,
}

/// What to do with a message from the dongle.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Reports to send back, in order. May be empty.
    Send(Vec<Report>),
    Disconnect,
}

pub struct FakeKey {
    device: Device,
    fault: Fault,
    /// Replies held back by [`Fault::Late`].
    late: Vec<Report>,
    dropped_once: bool,
}

impl FakeKey {
    pub fn new(fault: Fault, authenticator: Authenticator) -> Self {
        Self {
            device: Device {
                authenticator,
                reassembler: Reassembler::new(),
                last_channel: RESERVED_CID,
                deadline: 0,
            },
            fault,
            late: Vec::new(),
            dropped_once: false,
        }
    }

    pub fn on_report(&mut self, report: &Report, now_ms: u64) -> Action {
        let request = matches!(Packet::parse(report), Packet::Init { command, .. }
            if command != Command::INIT);
        match self.fault {
            Fault::Silent => Action::Send(Vec::new()),
            Fault::Drop if request => Action::Disconnect,
            Fault::Late if request && !self.dropped_once => {
                self.dropped_once = true;
                self.late = self.device.handle(report, now_ms);
                Action::Disconnect
            }
            _ => Action::Send(self.device.handle(report, now_ms)),
        }
    }

    /// Replies to send as soon as the link is back.
    pub fn take_late(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.late)
    }

    /// When to call [`timeout`](Self::timeout).
    pub fn deadline(&self) -> Option<u64> {
        self.device
            .reassembler
            .pending_cid()
            .map(|_| self.device.deadline)
    }

    /// The rest of a message did not arrive: the report to send back.
    pub fn timeout(&mut self) -> Option<Report> {
        let cid = self.device.reassembler.pending_cid()?;
        self.device.reassembler.reset();
        Some(error_packet(cid, ErrorCode::MSG_TIMEOUT))
    }
}

/// The CTAPHID side. `bridge-core`'s `Responder` has no `CBOR`.
struct Device {
    authenticator: Authenticator,
    reassembler: Reassembler<MAX_MESSAGE_LEN>,
    last_channel: u32,
    /// When the partly received message is given up, in milliseconds.
    deadline: u64,
}

fn message(cid: u32, command: Command, data: &[u8]) -> Vec<Report> {
    match Fragmenter::new(cid, command, data) {
        Ok(fragments) => fragments.collect(),
        Err(_) => vec![error_packet(cid, ErrorCode::OTHER)],
    }
}

impl Device {
    fn handle(&mut self, report: &Report, now_ms: u64) -> Vec<Report> {
        let cid = Packet::parse(report).cid();
        // Only the pending message's own packets, or the one that starts it,
        // move the deadline.
        if self.reassembler.pending_cid().is_none_or(|p| p == cid) {
            self.deadline = now_ms.saturating_add(FRAME_TIMEOUT_MS.into());
        }
        let request = match self.reassembler.push(report) {
            Ok(Some(request)) => request,
            Ok(None) => return Vec::new(),
            Err(e) => return vec![error_packet(e.cid, e.code)],
        };
        let cid = request.cid;
        match request.command {
            Command::INIT => {
                let Ok(nonce) = <[u8; INIT_NONCE_LEN]>::try_from(request.data) else {
                    return vec![error_packet(cid, ErrorCode::INVALID_LEN)];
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
                let response = InitResponse {
                    nonce,
                    channel,
                    protocol_version: 2,
                    device_version: FAKE_VERSION,
                    capabilities: Capabilities(Capabilities::CBOR | Capabilities::NMSG),
                };
                message(cid, Command::INIT, &response.encode())
            }
            Command::PING => message(cid, Command::PING, request.data),
            Command::CBOR => {
                let handled = self.authenticator.handle(request.data);
                // The name, the status and whether it said `uv:true`: nothing
                // else from the request.
                let uv = if handled.asked_uv { " (uv:true)" } else { "" };
                match handled.response.first() {
                    Some(0) => println!("CTAP {}{uv}: ok (test key)", handled.name),
                    Some(code) => println!("CTAP {}{uv}: refused {code:#04x}", handled.name),
                    None => {}
                }
                message(cid, Command::CBOR, &handled.response)
            }
            // Never answered; there is nothing to cancel here.
            Command::CANCEL | Command::ERROR => Vec::new(),
            _ => vec![error_packet(cid, ErrorCode::INVALID_CMD)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::ctaphid::{init_request, Event, Exchange};
    use bridge_core::link::{Entropy, EntropyUnavailable};

    struct Counter(u8);

    impl Entropy for Counter {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
            self.0 += 1;
            out.fill(self.0);
            Ok(())
        }
    }

    fn key(fault: Fault) -> FakeKey {
        let authenticator = Authenticator::new(Box::new(Counter(0)), Verification::None);
        FakeKey::new(fault, authenticator)
    }

    fn request(command: Command, len: usize) -> Vec<Report> {
        Fragmenter::new(5, command, &vec![9; len])
            .unwrap()
            .collect()
    }

    fn sent(action: Action) -> Vec<Report> {
        match action {
            Action::Send(reports) => reports,
            Action::Disconnect => panic!("disconnected"),
        }
    }

    #[test]
    fn echoes_a_ping_that_spans_reports() {
        let mut key = key(Fault::None);
        let ping = request(Command::PING, 200);
        let mut echoed = Vec::new();
        for message in &ping {
            echoed.extend(sent(key.on_report(message, 0)));
        }
        assert_eq!(echoed, ping);
    }

    #[test]
    fn answers_get_info_over_reports() {
        let mut key = key(Fault::None);
        let get_info = Fragmenter::new(5, Command::CBOR, &[4])
            .unwrap()
            .next()
            .unwrap();
        let mut exchange: Exchange = Exchange::new(5, Command::CBOR);
        let replies = sent(key.on_report(&get_info, 0));
        let (last, rest) = replies.split_last().unwrap();
        for report in rest {
            assert!(matches!(exchange.on_report(report), Ok(Event::Pending)));
        }
        let Ok(Event::Response(response)) = exchange.on_report(last) else {
            panic!("no response");
        };
        assert_eq!(response[0], 0);
    }

    #[test]
    fn init_offers_cbor_only() {
        let init = init_request(BROADCAST_CID, &[1; 8]);
        let reply = sent(key(Fault::None).on_report(&init, 0));
        let response = InitResponse::parse(&reply[0][7..24]).unwrap();
        assert!(response.capabilities.cbor());
        assert!(!response.capabilities.msg());
        assert_eq!(response.device_version, FAKE_VERSION);
    }

    #[test]
    fn times_out_half_a_message() {
        let mut key = key(Fault::None);
        key.on_report(&request(Command::PING, 200)[0], 10);
        assert_eq!(key.deadline(), Some(510));
        assert!(key.timeout().is_some());
        assert_eq!(key.deadline(), None);
    }

    #[test]
    fn faults() {
        let init = init_request(BROADCAST_CID, &[1; 8]);
        let ping = &request(Command::PING, 1)[0];
        let mut silent = key(Fault::Silent);
        assert!(sent(silent.on_report(&init, 0)).is_empty());
        let mut drops = key(Fault::Drop);
        assert_eq!(sent(drops.on_report(&init, 0)).len(), 1);
        assert_eq!(drops.on_report(ping, 0), Action::Disconnect);
    }

    #[test]
    fn late_answers_once_after_the_link_drops() {
        let ping = &request(Command::PING, 1)[0];
        let mut key = key(Fault::Late);
        assert_eq!(key.on_report(ping, 0), Action::Disconnect);
        assert_eq!(key.take_late(), std::slice::from_ref(ping));
        assert!(key.take_late().is_empty());
        assert_eq!(sent(key.on_report(ping, 0)).len(), 1);
    }
}
