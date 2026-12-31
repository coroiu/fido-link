//! The dongle's side.

use zeroize::Zeroizing;

use super::{
    proof, reports, Refusal, Reports, BEGIN, CHANNEL, COMMAND, COMMIT, FAILED, MAX_LEN, VERSION,
};
use crate::ctaphid::{
    keepalive_packet, Command, KeepaliveStatus, Packet, Reassembler, Report, INIT_DATA_LEN,
};
use crate::link::{Entropy, Identity, PairingRecord, PairingStore, KEY_LEN};

/// How long the button is waited for.
pub const BUTTON_TIMEOUT_MS: u64 = 30_000;
/// How long the commit is waited for after the keys are sent.
const COMMIT_TIMEOUT_MS: u64 = 5000;
/// How long the button has to stay down.
const DEBOUNCE_MS: u64 = 30;
const KEEPALIVE_MS: u64 = 500;

/// What to send to the key unit.
pub struct DeviceReply {
    pub reports: Reports,
    /// A new pairing has just been stored: end what runs on the old one.
    pub paired: bool,
}

impl DeviceReply {
    fn message(data: &[u8]) -> Self {
        Self {
            reports: reports(data),
            paired: false,
        }
    }

    fn refusal(why: Refusal) -> Self {
        Self::message(&[FAILED, why.code()])
    }
}

enum State {
    Idle,
    AwaitButton {
        key_public: [u8; KEY_LEN],
        deadline: u64,
        /// Seen up since the request: a button held all along does not count.
        armed: bool,
        down_since: Option<u64>,
        next_keepalive: u64,
    },
    AwaitCommit {
        record: PairingRecord,
        proof: [u8; KEY_LEN],
        deadline: u64,
    },
}

/// Feed it every report for which [`is_pairing`](super::is_pairing) holds, and
/// [`tick`](Self::tick) it while [`waiting`](Self::waiting).
pub struct PairingDevice {
    state: State,
    rx: Reassembler<MAX_LEN>,
}

impl PairingDevice {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            rx: Reassembler::new(),
        }
    }

    /// Whether [`tick`](Self::tick) has anything to do.
    pub fn waiting(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Whether the user should press the button now.
    pub fn wants_button(&self) -> bool {
        matches!(self.state, State::AwaitButton { .. })
    }

    pub fn on_report<S: PairingStore>(
        &mut self,
        report: &Report,
        now_ms: u64,
        store: &mut S,
    ) -> Option<DeviceReply> {
        if Packet::parse(report).cid() != CHANNEL {
            return None;
        }
        if let Packet::Init {
            command: Command::CANCEL,
            ..
        } = Packet::parse(report)
        {
            self.state = State::Idle;
            self.rx.reset();
            return None;
        }
        let mut data = Zeroizing::new([0; MAX_LEN]);
        let len = match self.rx.push(report) {
            Ok(None) => return None,
            Ok(Some(message)) if message.command == COMMAND => {
                let len = message.data.len();
                data[..len].copy_from_slice(message.data);
                len
            }
            _ => {
                self.state = State::Idle;
                return Some(DeviceReply::refusal(Refusal::BadMessage));
            }
        };
        // One report's worth is all that is ever sent here.
        const _: () = assert!(2 + KEY_LEN <= INIT_DATA_LEN);
        match data[..len] {
            [BEGIN, VERSION, ref public @ ..] => match <[u8; KEY_LEN]>::try_from(public) {
                Ok(key_public) => {
                    self.state = State::AwaitButton {
                        key_public,
                        deadline: now_ms.saturating_add(BUTTON_TIMEOUT_MS),
                        armed: false,
                        down_since: None,
                        next_keepalive: now_ms,
                    };
                    None
                }
                Err(_) => {
                    self.state = State::Idle;
                    Some(DeviceReply::refusal(Refusal::BadMessage))
                }
            },
            [COMMIT, ref given @ ..] => {
                let State::AwaitCommit {
                    record,
                    proof,
                    deadline,
                } = core::mem::replace(&mut self.state, State::Idle)
                else {
                    return Some(DeviceReply::refusal(Refusal::BadMessage));
                };
                if now_ms >= deadline || given != proof {
                    return Some(DeviceReply::refusal(Refusal::BadMessage));
                }
                Some(match store.save(&record) {
                    Ok(()) => DeviceReply {
                        reports: reports(&[COMMIT]),
                        paired: true,
                    },
                    Err(_) => DeviceReply::refusal(Refusal::Store),
                })
            }
            _ => {
                self.state = State::Idle;
                Some(DeviceReply::refusal(Refusal::BadMessage))
            }
        }
    }

    /// Call often while [`waiting`](Self::waiting). `button` is whether it is
    /// down.
    pub fn tick(
        &mut self,
        now_ms: u64,
        button: bool,
        entropy: &mut impl Entropy,
    ) -> Option<DeviceReply> {
        match &mut self.state {
            State::Idle => None,
            State::AwaitCommit { deadline, .. } => {
                if now_ms >= *deadline {
                    self.state = State::Idle;
                }
                None
            }
            State::AwaitButton {
                key_public,
                deadline,
                armed,
                down_since,
                next_keepalive,
            } => {
                if now_ms >= *deadline {
                    self.state = State::Idle;
                    return Some(DeviceReply::refusal(Refusal::NoButton));
                }
                if !button {
                    *armed = true;
                    *down_since = None;
                } else if *armed {
                    let since = *down_since.get_or_insert(now_ms);
                    if now_ms.saturating_sub(since) >= DEBOUNCE_MS {
                        let key_public = *key_public;
                        return Some(self.approve(key_public, now_ms, entropy));
                    }
                }
                if now_ms < *next_keepalive {
                    return None;
                }
                *next_keepalive = now_ms.saturating_add(KEEPALIVE_MS);
                Some(DeviceReply {
                    reports: [
                        Some(keepalive_packet(CHANNEL, KeepaliveStatus::UP_NEEDED)),
                        None,
                    ],
                    paired: false,
                })
            }
        }
    }

    fn approve(
        &mut self,
        key_public: [u8; KEY_LEN],
        now_ms: u64,
        entropy: &mut impl Entropy,
    ) -> DeviceReply {
        let mut secret = Zeroizing::new([0; KEY_LEN]);
        let identity =
            Identity::generate(entropy).and_then(|i| entropy.fill(&mut *secret).map(|()| i));
        let Ok(identity) = identity else {
            self.state = State::Idle;
            return DeviceReply::refusal(Refusal::Entropy);
        };
        let mut keys = Zeroizing::new([0; MAX_LEN]);
        keys[0] = BEGIN;
        keys[1..1 + KEY_LEN].copy_from_slice(&identity.public());
        keys[1 + KEY_LEN..].copy_from_slice(&*secret);
        self.state = State::AwaitCommit {
            record: PairingRecord::new(&identity, key_public, *secret),
            proof: proof(&*secret, &key_public, &identity.public()),
            deadline: now_ms.saturating_add(COMMIT_TIMEOUT_MS),
        };
        DeviceReply::message(&*keys)
    }
}
