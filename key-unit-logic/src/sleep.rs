//! When the key unit goes into deep sleep, and in what order: first the link to
//! the dongle is parked, then the board sleeps. Only the buttons wake it, and
//! waking is a fresh boot ([`Boot::woken_by`](crate::app::Boot::woken_by)).

use core::time::Duration;

use crate::demo::Supply;
use crate::input::Button;

/// How long the screen is dark before the board sleeps.
pub const SLEEP_AFTER: Duration = Duration::from_secs(120);
/// The longest the link gets to shut down, which covers a scan or a connection
/// attempt under way. The board then sleeps anyway: waking resets the radio.
pub const PARK_LIMIT: Duration = Duration::from_secs(60);
/// The buttons that wake the board. BOOT cannot.
pub const WAKE: [Button; 2] = [Button::Power, Button::Demo];

/// What keeps the board awake, apart from use.
#[derive(Debug, Clone, Copy)]
pub struct Conditions {
    /// Only [`Supply::Ready`] allows sleep: 5V confirmed off, the PMU set up.
    pub supply: Supply,
    /// Something powers the USB-C port, or the PMU did not say.
    pub input_present: bool,
    /// A YubiKey menu job.
    pub job: bool,
    pub pairing: bool,
    /// A power warning on screen.
    pub warning: bool,
    /// A request from the computer waits for approval.
    pub prompt: bool,
    pub reboot: bool,
    /// Chosen in the menu, not yet acted on.
    pub command: bool,
    pub dev_mode: bool,
    /// The image is on trial: the reset on waking would roll it back.
    pub trial: bool,
    /// GPIO12 or GPIO16 is down, which would wake the board at once.
    pub button_down: bool,
}

impl Conditions {
    /// Everything but the port, which takes a read of the PMU to know.
    pub fn allow_but_for_input(&self) -> bool {
        self.supply == Supply::Ready
            && ![
                self.job,
                self.pairing,
                self.warning,
                self.prompt,
                self.reboot,
                self.command,
                self.dev_mode,
                self.trial,
                self.button_down,
            ]
            .contains(&true)
    }

    pub fn allow(&self) -> bool {
        self.allow_but_for_input() && !self.input_present
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Awake,
    /// The link is shutting down.
    Parking { deadline: Duration },
    /// Only until the board has gone to sleep.
    Sleep,
}

/// What the caller has to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Nothing,
    /// Shut the link down.
    Park,
    /// Bring it back.
    Unpark,
    /// Shut the peripherals down and sleep, or [`Sleeper::abort`].
    Sleep,
}

#[derive(Debug, Default)]
pub struct Sleeper {
    stage: Stage,
}

impl Sleeper {
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// `wanted`: idle for long enough and nothing against it. `parked`: the
    /// link is down for good.
    pub fn poll(&mut self, wanted: bool, parked: bool, now: Duration) -> Do {
        match self.stage {
            Stage::Awake if wanted => {
                self.stage = Stage::Parking {
                    deadline: now + PARK_LIMIT,
                };
                Do::Park
            }
            Stage::Parking { .. } if !wanted => {
                self.stage = Stage::Awake;
                Do::Unpark
            }
            Stage::Parking { deadline } if parked || now >= deadline => {
                self.stage = Stage::Sleep;
                Do::Sleep
            }
            Stage::Awake | Stage::Parking { .. } | Stage::Sleep => Do::Nothing,
        }
    }

    /// Stays awake after all. The caller brings the link back.
    pub fn abort(&mut self) {
        self.stage = Stage::Awake;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Conditions = Conditions {
        supply: Supply::Ready,
        input_present: false,
        job: false,
        pairing: false,
        warning: false,
        prompt: false,
        reboot: false,
        command: false,
        dev_mode: false,
        trial: false,
        button_down: false,
    };

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn every_condition_blocks() {
        assert!(IDLE.allow());
        let blockers: [fn(&mut Conditions); 13] = [
            |c| c.supply = Supply::On,
            |c| c.supply = Supply::Unconfirmed,
            |c| c.supply = Supply::Off,
            |c| c.input_present = true,
            |c| c.job = true,
            |c| c.pairing = true,
            |c| c.warning = true,
            |c| c.prompt = true,
            |c| c.reboot = true,
            |c| c.command = true,
            |c| c.dev_mode = true,
            |c| c.trial = true,
            |c| c.button_down = true,
        ];
        for (i, block) in blockers.iter().enumerate() {
            let mut conditions = IDLE;
            block(&mut conditions);
            assert!(!conditions.allow(), "blocker {i}: {conditions:?}");
        }
    }

    #[test]
    fn parks_then_sleeps() {
        let mut sleeper = Sleeper::default();
        assert_eq!(sleeper.poll(false, true, s(0)), Do::Nothing);
        assert_eq!(sleeper.poll(true, false, s(1)), Do::Park);
        assert_eq!(sleeper.poll(true, false, s(2)), Do::Nothing);
        assert_eq!(sleeper.poll(true, true, s(3)), Do::Sleep);
        assert_eq!(sleeper.stage(), Stage::Sleep);
        assert_eq!(sleeper.poll(false, false, s(4)), Do::Nothing);
    }

    #[test]
    fn aborts_while_parking_also_once_parked() {
        for parked in [false, true] {
            let mut sleeper = Sleeper::default();
            sleeper.poll(true, false, s(0));
            assert_eq!(sleeper.poll(false, parked, s(1)), Do::Unpark);
            assert_eq!(sleeper.stage(), Stage::Awake);
        }
    }

    #[test]
    fn a_link_that_never_parks_does_not_keep_the_board_up() {
        let mut sleeper = Sleeper::default();
        sleeper.poll(true, false, s(0));
        assert_eq!(sleeper.poll(true, false, s(59)), Do::Nothing);
        assert_eq!(sleeper.poll(true, false, s(60)), Do::Sleep);
    }
}
