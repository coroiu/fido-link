//! Pairing with a dongle in the port, as the screens show it. The exchange is
//! [`bridge_core::pairing`]; the control loop supplies the 5V, the buttons and
//! the USB.

use core::time::Duration;

use bridge_core::ctaphid::Report;
use bridge_core::link::{Entropy, PairingRecord};
use bridge_core::pairing::{HostStep, PairingHost, Reports, BUTTON_TIMEOUT_MS};

use crate::scene::{Scene, TICK_MS};

/// How long an unanswered screen keeps 5V on.
pub const IDLE_LIMIT: Duration = Duration::from_secs(60);
/// The dongle's own limit, and a margin so that its answer is heard.
pub const EXCHANGE_LIMIT: Duration = Duration::from_millis(BUTTON_TIMEOUT_MS + 5000);
/// The keys circle at least this long.
const SWAP_SHOW: Duration = Duration::from_millis(1500);

enum Phase {
    /// Waiting for the key unit's button.
    Confirm,
    /// Waiting for the dongle's button, then its keys.
    Dongle(PairingHost),
    /// The dongle has been told to store.
    Swapping(PairingHost),
    Paired,
    Failed,
}

/// What the caller has to do.
pub enum Do {
    Nothing,
    Send(Reports),
    /// Store this durably; then [`Flow::stored`].
    Store(PairingRecord),
}

pub struct Flow {
    phase: Phase,
    /// When the phase began.
    since: Duration,
}

impl Flow {
    pub fn new(now: Duration) -> Self {
        Self {
            phase: Phase::Confirm,
            since: now,
        }
    }

    fn set(&mut self, phase: Phase, now: Duration) {
        self.phase = phase;
        self.since = now;
    }

    /// The key unit's button: starts from the first screen and after a
    /// failure. `false`: the button means nothing here.
    pub fn confirm(&mut self, entropy: &mut impl Entropy, now: Duration) -> Option<Do> {
        if !matches!(self.phase, Phase::Confirm | Phase::Failed) {
            return None;
        }
        Some(match PairingHost::start(entropy) {
            Ok((host, begin)) => {
                self.set(Phase::Dongle(host), now);
                Do::Send(begin)
            }
            Err(_) => {
                self.set(Phase::Failed, now);
                Do::Nothing
            }
        })
    }

    pub fn on_report(&mut self, report: &Report, now: Duration) -> Do {
        let (Phase::Dongle(host) | Phase::Swapping(host)) = &mut self.phase else {
            return Do::Nothing;
        };
        match host.on_report(report) {
            Ok(HostStep::Pending | HostStep::PressButton) => Do::Nothing,
            Ok(HostStep::Commit(reports)) => {
                if let Phase::Dongle(host) = core::mem::replace(&mut self.phase, Phase::Failed) {
                    self.set(Phase::Swapping(host), now);
                }
                Do::Send(reports)
            }
            Ok(HostStep::Paired(record)) => Do::Store(record),
            Err(_) => {
                self.set(Phase::Failed, now);
                Do::Nothing
            }
        }
    }

    /// What came of [`Do::Store`].
    pub fn stored(&mut self, ok: bool) {
        // `since` stays: the keys circle for their time from the commit.
        self.phase = if ok { Phase::Paired } else { Phase::Failed };
    }

    /// The dongle is gone. `true` if that cut the exchange short.
    pub fn unplugged(&mut self) -> bool {
        let cut = matches!(self.phase, Phase::Dongle(_) | Phase::Swapping(_));
        if cut {
            self.phase = Phase::Failed;
        }
        cut
    }

    /// Fails a silent exchange. `true` once an unanswered screen has been up
    /// long enough: end it and switch 5V off.
    pub fn expired(&mut self, now: Duration) -> bool {
        let age = now.saturating_sub(self.since);
        match self.phase {
            Phase::Dongle(_) | Phase::Swapping(_) => {
                if age >= EXCHANGE_LIMIT {
                    self.set(Phase::Failed, now);
                }
                false
            }
            Phase::Confirm | Phase::Paired | Phase::Failed => age >= IDLE_LIMIT,
        }
    }

    pub fn scene(&self, now: Duration) -> Scene {
        match self.phase {
            Phase::Confirm => Scene::Confirm,
            Phase::Dongle(_) => Scene::Dongle,
            Phase::Swapping(_) => Scene::Swapping,
            Phase::Paired if now.saturating_sub(self.since) < SWAP_SHOW => Scene::Swapping,
            Phase::Paired => Scene::Paired,
            Phase::Failed => Scene::PairingFailed,
        }
    }

    /// Time left until the animation moves on.
    pub fn until_next_tick(&self, now: Duration) -> Duration {
        let into = now.saturating_sub(self.since).as_millis() % u128::from(TICK_MS);
        Duration::from_millis(TICK_MS - into as u64)
    }

    /// The scene's animation tick.
    pub fn tick(&self, now: Duration) -> u32 {
        (now.saturating_sub(self.since).as_millis() / u128::from(TICK_MS)) as u32
    }
}
