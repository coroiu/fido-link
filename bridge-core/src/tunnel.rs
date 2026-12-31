//! The [`link`](crate::link) as the two boards run it over the radio: which
//! message is answered how, and when reports may flow. One message here is one
//! GATT write or notification.
//!
//! [`wire::Frame`](crate::wire::Frame) is the plaintext. Nothing is taken or
//! given before the handshake is done, and a frame that is not sealed is never
//! a report.

use core::fmt;

use crate::ctaphid::Report;
use crate::link::{
    Entropy, Initiator, LinkError, MessageType, PairingStore, Responder, ResponderSession, Session,
};
use crate::wire::{Frame, MAX_FRAME_LEN, MAX_PACKET_LEN};

/// The key unit drops the connection and starts again on a new one if a
/// handshake is not done in this long: the dongle may already hold a session,
/// and it takes one handshake a connection.
pub const KEY_HANDSHAKE_TIMEOUT_MS: u64 = 3000;
/// The dongle gives a pending handshake up after this long. Shorter than the
/// key unit's, whose next hello must not be ignored.
pub const DONGLE_HANDSHAKE_TIMEOUT_MS: u64 = 2000;

/// What a received message asks for.
///
/// `Debug` leaves a companion report's bytes out: they may carry a `WiFi`
/// password.
#[derive(PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Send this many bytes of the output buffer.
    Send(usize),
    /// As `Send`, and reports may flow from now on.
    Up(usize),
    Report(Report),
    /// One report of a [`companion`](crate::companion) message. Not a
    /// [`Step::Report`]: the relay, the approval gate and the idle count must
    /// never see it.
    Companion(Report),
}

impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Nothing => f.write_str("Nothing"),
            Step::Send(len) => f.debug_tuple("Send").field(len).finish(),
            Step::Up(len) => f.debug_tuple("Up").field(len).finish(),
            Step::Report(report) => f.debug_tuple("Report").field(report).finish(),
            Step::Companion(_) => f.write_str("Companion(..)"),
        }
    }
}

/// What to do about an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The message was ignored.
    Ignored,
    /// Start again, on a new connection.
    Restart,
    /// The session is no good: drop the connection.
    Broken,
}

fn plaintext(bytes: &[u8]) -> Step {
    match Frame::decode(bytes) {
        Ok(Frame::Report(report)) => Step::Report(report),
        Ok(Frame::Companion(report)) => Step::Companion(report),
        // Empty: the key unit showing that it has the new secret. Or a type
        // from a newer firmware, which is ignored.
        Err(_) => Step::Nothing,
    }
}

fn seal(
    frame: Frame,
    out: &mut [u8; MAX_PACKET_LEN],
    seal: impl FnOnce(&[u8], &mut [u8]) -> Result<usize, LinkError>,
) -> Option<usize> {
    let mut plain = [0; MAX_FRAME_LEN];
    seal(frame.encode(&mut plain), out).ok()
}

/// The key unit's end. Keep exactly one for the stored pairing.
pub struct KeyTunnel<S> {
    initiator: Initiator<S>,
    session: Option<Session>,
}

impl<S: PairingStore> KeyTunnel<S> {
    pub fn new(store: S) -> Self {
        Self {
            initiator: Initiator::new(store),
            session: None,
        }
    }

    pub fn is_up(&self) -> bool {
        self.session.is_some()
    }

    /// Once for each new connection: writes a hello and returns its length.
    pub fn hello(
        &mut self,
        entropy: &mut impl Entropy,
        out: &mut [u8; MAX_PACKET_LEN],
    ) -> Result<usize, LinkError<S::Error>> {
        self.session = None;
        self.initiator.start(entropy, out)
    }

    /// The connection is gone.
    pub fn reset(&mut self) {
        self.session = None;
    }

    pub fn receive(
        &mut self,
        message: &[u8],
        out: &mut [u8; MAX_PACKET_LEN],
    ) -> Result<Step, Fault> {
        match MessageType::of(message) {
            Some(MessageType::Reply) if self.session.is_none() => self
                .initiator
                .read_reply(message, out)
                .map(Step::Send)
                .map_err(|_| Fault::Ignored),
            Some(MessageType::Ack) if self.session.is_none() => {
                match self.initiator.read_ack(message) {
                    Ok(mut session) => {
                        // At once, so that the dongle drops the old secret.
                        let len = session.seal(&[], out).map_err(|_| Fault::Restart)?;
                        self.session = Some(session);
                        Ok(Step::Up(len))
                    }
                    Err(LinkError::Stale | LinkError::Store(_)) => Err(Fault::Restart),
                    Err(_) => Err(Fault::Ignored),
                }
            }
            Some(MessageType::Data) => {
                let session = self.session.as_mut().ok_or(Fault::Ignored)?;
                let mut frame = [0; MAX_PACKET_LEN];
                let len = session
                    .open(message, &mut frame)
                    .map_err(|_| Fault::Broken)?;
                Ok(plaintext(&frame[..len]))
            }
            _ => Err(Fault::Ignored),
        }
    }

    /// `None` while not up, or if the session is used up.
    pub fn seal(&mut self, report: &Report, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
        self.seal_frame(Frame::Report(*report), out)
    }

    /// As [`seal`](Self::seal), for one report of a companion message.
    pub fn seal_companion(
        &mut self,
        report: &Report,
        out: &mut [u8; MAX_PACKET_LEN],
    ) -> Option<usize> {
        self.seal_frame(Frame::Companion(*report), out)
    }

    fn seal_frame(&mut self, frame: Frame, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
        let session = self.session.as_mut()?;
        seal(frame, out, |plain, out| session.seal(plain, out))
    }
}

/// The dongle's end of one connection. It holds one handshake and then one
/// session: a new session takes a new connection.
#[derive(Default)]
pub struct DongleTunnel {
    state: DongleState,
}

// No allocator to box the larger variants with.
#[allow(clippy::large_enum_variant)]
#[derive(Default)]
enum DongleState {
    #[default]
    Idle,
    Pending {
        responder: Responder,
        since: u64,
    },
    Up(ResponderSession),
}

impl DongleTunnel {
    pub const fn new() -> Self {
        Self {
            state: DongleState::Idle,
        }
    }

    pub fn is_up(&self) -> bool {
        matches!(self.state, DongleState::Up(_))
    }

    pub fn receive<S: PairingStore>(
        &mut self,
        message: &[u8],
        now_ms: u64,
        entropy: &mut impl Entropy,
        store: &mut S,
        out: &mut [u8; MAX_PACKET_LEN],
    ) -> Result<Step, Fault> {
        match (MessageType::of(message), &mut self.state) {
            (Some(MessageType::Hello), DongleState::Pending { since, .. })
                if now_ms.saturating_sub(*since) < DONGLE_HANDSHAKE_TIMEOUT_MS =>
            {
                // A replayed hello must not displace the real one.
                Err(Fault::Ignored)
            }
            (Some(MessageType::Hello), DongleState::Idle | DongleState::Pending { .. }) => {
                // Not paired.
                let record = store.load().map_err(|_| Fault::Ignored)?;
                let (responder, len) = Responder::accept(&record, message, entropy, out)
                    .map_err(|_| Fault::Ignored)?;
                self.state = DongleState::Pending {
                    responder,
                    since: now_ms,
                };
                Ok(Step::Send(len))
            }
            (Some(MessageType::Confirm), DongleState::Pending { responder, .. }) => {
                match responder.read_confirm(message, store, out) {
                    Ok((session, len)) => {
                        self.state = DongleState::Up(session);
                        Ok(Step::Up(len))
                    }
                    // Still waiting for the real one.
                    Err(LinkError::Rejected | LinkError::Malformed) => Err(Fault::Ignored),
                    // Used up: the key unit's timeout brings a new hello.
                    Err(_) => {
                        self.state = DongleState::Idle;
                        Err(Fault::Ignored)
                    }
                }
            }
            (Some(MessageType::Data), DongleState::Up(session)) => {
                let mut frame = [0; MAX_PACKET_LEN];
                let len = session
                    .open(message, &mut frame, store)
                    .map_err(|_| Fault::Broken)?;
                Ok(plaintext(&frame[..len]))
            }
            _ => Err(Fault::Ignored),
        }
    }

    /// `None` while not up, or if the session is used up.
    pub fn seal(&mut self, report: &Report, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
        self.seal_frame(Frame::Report(*report), out)
    }

    /// As [`seal`](Self::seal), for one report of a companion message.
    pub fn seal_companion(
        &mut self,
        report: &Report,
        out: &mut [u8; MAX_PACKET_LEN],
    ) -> Option<usize> {
        self.seal_frame(Frame::Companion(*report), out)
    }

    fn seal_frame(&mut self, frame: Frame, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
        let DongleState::Up(session) = &mut self.state else {
            return None;
        };
        seal(frame, out, |plain, out| session.seal(plain, out))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    #[test]
    fn a_companion_report_is_not_printed() {
        let report = [b'p'; 64];
        let step = std::format!("{:?}", Step::Companion(report));
        assert_eq!(step, "Companion(..)");
        let frame = std::format!("{:?}", Frame::Companion(report));
        assert_eq!(frame, "Companion(..)");
        let forward = crate::companion::FromPage::Forward([Some(report), None]);
        assert_eq!(std::format!("{forward:?}"), "Forward(..)");
    }

    /// `.planning/decisions/2026-12-31-companion-channel.md`, section 3: older
    /// firmware ignores a frame type it does not know, so that boards with
    /// mixed versions degrade to a timeout. Keep that property.
    #[test]
    fn companion_channel_adr_an_unknown_frame_type_is_ignored() {
        let mut frame = [0; MAX_FRAME_LEN];
        for kind in [0x80, 0x83, 0xff] {
            frame[0] = kind;
            assert_eq!(plaintext(&frame), Step::Nothing);
        }
    }
}
