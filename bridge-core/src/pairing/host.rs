//! The key unit's side.

use zeroize::Zeroizing;

use super::{
    proof, reports, Refusal, Reports, BEGIN, CHANNEL, COMMAND, COMMIT, FAILED, MAX_LEN, VERSION,
};
use crate::ctaphid::{Event, Exchange, ExchangeError, KeepaliveStatus, Report};
use crate::link::{Entropy, EntropyUnavailable, Identity, PairingRecord, KEY_LEN};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairError {
    Refused(Refusal),
    /// Not what a dongle would say.
    Protocol,
}

impl From<ExchangeError> for PairError {
    fn from(_: ExchangeError) -> Self {
        Self::Protocol
    }
}

pub enum HostStep {
    Pending,
    /// The dongle waits for its button.
    PressButton,
    /// Send these: the dongle has been told to store the pairing.
    Commit(Reports),
    /// The dongle has stored it. Store this, durably.
    Paired(PairingRecord),
}

enum State {
    AwaitKeys { identity: Identity },
    AwaitCommit { record: PairingRecord },
    Done,
}

/// One pairing attempt. The caller owns the timeouts: the dongle gives up on
/// its button after [`BUTTON_TIMEOUT_MS`](super::BUTTON_TIMEOUT_MS).
pub struct PairingHost {
    state: State,
    exchange: Exchange<MAX_LEN>,
}

impl PairingHost {
    /// Returns the attempt and the reports to send to the dongle.
    pub fn start(entropy: &mut impl Entropy) -> Result<(Self, Reports), EntropyUnavailable> {
        let identity = Identity::generate(entropy)?;
        let mut begin = [0; 2 + KEY_LEN];
        begin[0] = BEGIN;
        begin[1] = VERSION;
        begin[2..].copy_from_slice(&identity.public());
        let host = Self {
            state: State::AwaitKeys { identity },
            exchange: Exchange::new(CHANNEL, COMMAND),
        };
        Ok((host, reports(&begin)))
    }

    /// Takes an IN report. After an error or [`HostStep::Paired`] the attempt
    /// is over.
    pub fn on_report(&mut self, report: &Report) -> Result<HostStep, PairError> {
        if matches!(self.state, State::Done) {
            return Ok(HostStep::Pending);
        }
        let mut data = Zeroizing::new([0; MAX_LEN]);
        let len = match self.exchange.on_report(report) {
            Ok(Event::Pending) => return Ok(HostStep::Pending),
            Ok(Event::Keepalive(KeepaliveStatus::UP_NEEDED)) => return Ok(HostStep::PressButton),
            Ok(Event::Keepalive(_)) => return Ok(HostStep::Pending),
            Ok(Event::Response(response)) => {
                let len = response.len();
                data[..len].copy_from_slice(response);
                len
            }
            Err(e) => {
                self.state = State::Done;
                return Err(e.into());
            }
        };
        match (
            core::mem::replace(&mut self.state, State::Done),
            &data[..len],
        ) {
            (_, &[FAILED, code]) => Err(PairError::Refused(Refusal::from_code(code))),
            (State::AwaitKeys { identity }, &[BEGIN, ref rest @ ..])
                if rest.len() == 2 * KEY_LEN =>
            {
                let mut public = [0; KEY_LEN];
                public.copy_from_slice(&rest[..KEY_LEN]);
                let mut secret = Zeroizing::new([0; KEY_LEN]);
                secret.copy_from_slice(&rest[KEY_LEN..]);
                let mut commit = [0; 1 + KEY_LEN];
                commit[0] = COMMIT;
                commit[1..].copy_from_slice(&proof(&*secret, &identity.public(), &public));
                self.state = State::AwaitCommit {
                    record: PairingRecord::new(&identity, public, *secret),
                };
                self.exchange.restart(CHANNEL, COMMAND);
                Ok(HostStep::Commit(reports(&commit)))
            }
            (State::AwaitCommit { record }, &[COMMIT]) => Ok(HostStep::Paired(record)),
            _ => Err(PairError::Protocol),
        }
    }
}
