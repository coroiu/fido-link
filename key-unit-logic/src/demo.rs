//! What the side button does to 5V, and a demo of the pixel art screens.
//!
//! The demo is started from the menu and stepped through by tapping the screen.
//! It is never shown unless the PMU has confirmed 5V off, so the status screen
//! with its warnings always wins.

use core::time::Duration;

use crate::scene::{Scene, TICK_MS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PowerOn,
    PowerOff,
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

pub fn action(side_clicked: bool, supply: Supply) -> Option<Action> {
    match supply {
        Supply::On => side_clicked.then_some(Action::PowerOff),
        Supply::Unconfirmed => None,
        Supply::Off | Supply::Ready => side_clicked.then_some(Action::PowerOn),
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
            None => Scene::ALL.first(),
            Some((current, _)) => Scene::ALL.iter().skip_while(|&&s| s != current).nth(1),
        }
        .copied();
        self.current = scene.map(|scene| (scene, now));
    }

    pub fn is_showing(&self) -> bool {
        self.current.is_some()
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
    fn the_side_button_switches_5v_on_and_off() {
        assert_eq!(action(true, Supply::On), Some(Action::PowerOff));
        assert_eq!(action(false, Supply::On), None);
        for supply in [Supply::Off, Supply::Ready] {
            assert_eq!(action(true, supply), Some(Action::PowerOn));
            assert_eq!(action(false, supply), None);
        }
    }

    #[test]
    fn nothing_happens_while_5v_is_unconfirmed() {
        assert_eq!(action(true, Supply::Unconfirmed), None);
    }

    #[test]
    fn cycles_through_the_scenes_and_back() {
        let mut demo = Demo::default();
        assert_eq!(demo.frame(Supply::Ready, ms(0)), None);
        for scene in Scene::ALL {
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
