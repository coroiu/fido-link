//! What the buttons do, and a demo of the pixel art screens until there is a
//! radio link to drive them.
//!
//! The power button works as the 5V button always has. The demo button steps
//! through the screens while 5V is off; while 5V is on it switches it off.
//! The demo is never shown unless the PMU has confirmed 5V off, so the status
//! screen with its warnings always wins.

use core::time::Duration;

use crate::scene::{Scene, TICK_MS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PowerOn,
    PowerOff,
    NextScene,
}

/// The state of the 5V output as far as the buttons care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supply {
    /// A 5V session is running.
    On,
    /// No session, but 5V is not confirmed off.
    Unconfirmed,
    /// Confirmed off, the PMU not set up.
    Off,
    /// Confirmed off and the PMU set up.
    Ready,
}

pub fn action(power_clicked: bool, demo_clicked: bool, supply: Supply) -> Option<Action> {
    match supply {
        Supply::On => (power_clicked || demo_clicked).then_some(Action::PowerOff),
        Supply::Unconfirmed => None,
        Supply::Off | Supply::Ready if power_clicked => Some(Action::PowerOn),
        Supply::Ready if demo_clicked => Some(Action::NextScene),
        Supply::Off | Supply::Ready => None,
    }
}

/// Which screen the demo is on, if any.
#[derive(Debug, Default)]
pub struct Demo {
    current: Option<(Scene, Duration)>,
}

impl Demo {
    /// Status screen, then each scene in turn, then the status screen again.
    pub fn next(&mut self, now: Duration) {
        let scene = match self.current {
            None => Some(Scene::Searching),
            Some((Scene::Searching, _)) => Some(Scene::Relaying),
            Some((Scene::Relaying, _)) => Some(Scene::Touch),
            Some((Scene::Touch, _)) => Some(Scene::Done),
            Some((Scene::Done, _)) => None,
        };
        self.current = scene.map(|scene| (scene, now));
    }

    pub fn stop(&mut self) {
        self.current = None;
    }

    /// The scene and its animation tick, or `None` for the status screen.
    /// Anything but [`Supply::Ready`] ends the demo.
    pub fn frame(&mut self, supply: Supply, now: Duration) -> Option<(Scene, u32)> {
        if supply != Supply::Ready {
            self.stop();
        }
        let (scene, since) = self.current?;
        let tick = now.saturating_sub(since).as_millis() / u128::from(TICK_MS);
        Some((scene, tick as u32))
    }

    /// Time left until the animation moves on.
    pub fn until_next_tick(&self, now: Duration) -> Option<Duration> {
        let (_, since) = self.current?;
        let into = now.saturating_sub(since).as_millis() % u128::from(TICK_MS);
        Some(Duration::from_millis(TICK_MS - into as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn either_button_switches_5v_off() {
        assert_eq!(action(true, false, Supply::On), Some(Action::PowerOff));
        assert_eq!(action(false, true, Supply::On), Some(Action::PowerOff));
        assert_eq!(action(false, false, Supply::On), None);
    }

    #[test]
    fn only_the_power_button_switches_5v_on() {
        for supply in [Supply::Off, Supply::Ready] {
            assert_eq!(action(true, false, supply), Some(Action::PowerOn));
            assert_eq!(action(true, true, supply), Some(Action::PowerOn));
        }
        assert_eq!(action(false, true, Supply::Ready), Some(Action::NextScene));
        assert_eq!(action(false, true, Supply::Off), None);
    }

    #[test]
    fn nothing_happens_while_5v_is_unconfirmed() {
        assert_eq!(action(true, true, Supply::Unconfirmed), None);
    }

    #[test]
    fn cycles_through_the_scenes_and_back() {
        let mut demo = Demo::default();
        assert_eq!(demo.frame(Supply::Ready, ms(0)), None);
        for scene in [Scene::Searching, Scene::Relaying, Scene::Touch, Scene::Done] {
            demo.next(ms(1000));
            assert_eq!(demo.frame(Supply::Ready, ms(1000)), Some((scene, 0)));
        }
        demo.next(ms(1000));
        assert_eq!(demo.frame(Supply::Ready, ms(1000)), None);
    }

    #[test]
    fn anything_but_a_confirmed_off_supply_ends_the_demo() {
        for supply in [Supply::On, Supply::Unconfirmed, Supply::Off] {
            let mut demo = Demo::default();
            demo.next(ms(0));
            assert_eq!(demo.frame(supply, ms(0)), None);
            // It does not come back on its own.
            assert_eq!(demo.frame(Supply::Ready, ms(0)), None);
        }
    }

    #[test]
    fn ticks_count_from_when_the_scene_appeared() {
        let mut demo = Demo::default();
        assert_eq!(demo.until_next_tick(ms(0)), None);
        demo.next(ms(500));
        assert_eq!(
            demo.frame(Supply::Ready, ms(500 + 3 * TICK_MS + 10)),
            Some((Scene::Searching, 3))
        );
        assert_eq!(
            demo.until_next_tick(ms(500 + 3 * TICK_MS + 10)),
            Some(ms(TICK_MS - 10))
        );
    }
}
