//! Talking CTAPHID to the authenticator in the port.
//!
//! The transport is two things on [`Platform`](crate::app::Platform):
//! `fido_send` takes one OUT report, and every IN report arrives as
//! [`UsbEvent::Report`](crate::app::UsbEvent::Report). Both carry raw reports,
//! so the relay can use them as they are. Report payloads are never logged.
//!
//! [`InitProbe`] is the one exchange the key unit makes itself: `CTAPHID_INIT`
//! after enumeration, to show that the authenticator answers.

use alloc::format;
use alloc::string::String;
use core::time::Duration;

pub use bridge_core::ctaphid::Report;
use bridge_core::ctaphid::{
    init_request, Command, Event, Exchange, ExchangeError, InitResponse, BROADCAST_CID,
    INIT_DATA_LEN, INIT_NONCE_LEN, RESERVED_CID, TRANSACTION_TIMEOUT_MS,
};

/// How often `INIT` is sent before giving up.
pub const ATTEMPTS: u8 = 3;
/// Wait for each attempt. Nothing extends it: the reply is a single packet.
pub const TIMEOUT: Duration = Duration::from_millis(TRANSACTION_TIMEOUT_MS as u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Reply(InitResponse),
    NoReply,
    /// The device reported an error or broke the framing rules.
    Bad(ExchangeError),
    /// A reply too short to read, or with a channel that cannot be used.
    Malformed,
}

impl Outcome {
    /// What the screen says.
    pub fn line(&self) -> String {
        match self {
            Outcome::Reply(r) => {
                let [major, minor, build] = r.device_version;
                format!(
                    "INIT ok: ch {:08x} proto {} fw {major}.{minor}.{build} caps {:02x}",
                    r.channel, r.protocol_version, r.capabilities.0
                )
            }
            Outcome::NoReply => "INIT: no reply".into(),
            Outcome::Bad(e) => format!("INIT failed: {e:?}"),
            Outcome::Malformed => "INIT: bad reply".into(),
        }
    }
}

/// What to do when time has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expired {
    /// Send this report again.
    Retry(Report),
    GiveUp,
}

struct Pending {
    /// Long enough for any one-packet reply.
    exchange: Exchange<INIT_DATA_LEN>,
    nonce: [u8; INIT_NONCE_LEN],
    deadline: Duration,
    attempt: u8,
}

/// One `CTAPHID_INIT` on the broadcast channel. It reads no clock and does no
/// I/O: the caller sends what it returns and feeds it every IN report.
#[derive(Default)]
pub struct InitProbe {
    pending: Option<Pending>,
}

impl InitProbe {
    /// Returns the report to send. The nonce tells our reply from others.
    pub fn start(&mut self, nonce: [u8; INIT_NONCE_LEN], now: Duration) -> Report {
        self.pending = Some(Pending {
            exchange: Exchange::new(BROADCAST_CID, Command::INIT),
            nonce,
            deadline: now + TIMEOUT,
            attempt: 1,
        });
        init_request(BROADCAST_CID, &nonce)
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// `Some` ends the probe.
    pub fn on_report(&mut self, report: &Report) -> Option<Outcome> {
        let pending = self.pending.as_mut()?;
        let outcome = match pending.exchange.on_report(report) {
            Ok(Event::Pending | Event::Keepalive(_)) => return None,
            Ok(Event::Response(data)) => match InitResponse::parse(data) {
                // A reply to somebody else's request.
                Some(reply) if reply.nonce != pending.nonce => return None,
                Some(reply) if ![RESERVED_CID, BROADCAST_CID].contains(&reply.channel) => {
                    Outcome::Reply(reply)
                }
                _ => Outcome::Malformed,
            },
            Err(e) => Outcome::Bad(e),
        };
        self.pending = None;
        Some(outcome)
    }

    pub fn poll(&mut self, now: Duration) -> Option<Expired> {
        let pending = self.pending.as_mut()?;
        if now < pending.deadline {
            return None;
        }
        if pending.attempt >= ATTEMPTS {
            self.pending = None;
            return Some(Expired::GiveUp);
        }
        pending.attempt += 1;
        pending.deadline = now + TIMEOUT;
        Some(Expired::Retry(init_request(BROADCAST_CID, &pending.nonce)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::ctaphid::{error_packet, Capabilities, ErrorCode, Fragmenter};

    const NONCE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const T0: Duration = Duration::from_secs(10);

    fn reply(nonce: [u8; 8], channel: u32) -> Report {
        let data = InitResponse {
            nonce,
            channel,
            protocol_version: 2,
            device_version: [5, 4, 3],
            capabilities: Capabilities(5),
        }
        .encode();
        Fragmenter::new(BROADCAST_CID, Command::INIT, &data)
            .unwrap()
            .next()
            .unwrap()
    }

    fn started() -> InitProbe {
        let mut probe = InitProbe::default();
        let request = probe.start(NONCE, T0);
        assert_eq!(request, init_request(BROADCAST_CID, &NONCE));
        probe
    }

    #[test]
    fn reads_the_reply() {
        let mut probe = started();
        let outcome = probe.on_report(&reply(NONCE, 7)).unwrap();
        assert_eq!(
            outcome.line(),
            "INIT ok: ch 00000007 proto 2 fw 5.4.3 caps 05"
        );
        assert_eq!(probe.poll(T0 + TIMEOUT * 9), None);
    }

    #[test]
    fn ignores_other_channels_and_nonces() {
        let mut probe = started();
        assert_eq!(probe.on_report(&error_packet(5, ErrorCode::OTHER)), None);
        assert_eq!(probe.on_report(&reply([0; 8], 7)), None);
        assert!(matches!(
            probe.on_report(&reply(NONCE, 7)),
            Some(Outcome::Reply(_))
        ));
    }

    #[test]
    fn rejects_bad_replies() {
        for channel in [RESERVED_CID, BROADCAST_CID] {
            assert_eq!(
                started().on_report(&reply(NONCE, channel)),
                Some(Outcome::Malformed)
            );
        }
        let short = Fragmenter::new(BROADCAST_CID, Command::INIT, &NONCE)
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(started().on_report(&short), Some(Outcome::Malformed));
        assert_eq!(
            started().on_report(&error_packet(BROADCAST_CID, ErrorCode::INVALID_CMD)),
            Some(Outcome::Bad(ExchangeError::Device(ErrorCode::INVALID_CMD)))
        );
    }

    #[test]
    fn retries_then_gives_up() {
        let mut probe = started();
        let mut now = T0;
        for _ in 1..ATTEMPTS {
            assert_eq!(probe.poll(now + TIMEOUT - Duration::from_millis(1)), None);
            // Traffic for others does not extend the wait.
            probe.on_report(&reply([0; 8], 7));
            now += TIMEOUT;
            assert_eq!(
                probe.poll(now),
                Some(Expired::Retry(init_request(BROADCAST_CID, &NONCE)))
            );
        }
        assert_eq!(probe.poll(now + TIMEOUT), Some(Expired::GiveUp));
        assert_eq!(probe.on_report(&reply(NONCE, 7)), None);
    }

    #[test]
    fn cancel_forgets_the_request() {
        let mut probe = started();
        probe.cancel();
        assert_eq!(probe.on_report(&reply(NONCE, 7)), None);
        assert_eq!(probe.poll(T0 + TIMEOUT), None);
    }
}
