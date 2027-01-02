//! Which pixel art scene stands for what is really going on. With 5V off that
//! is the home screen: idle or searching.
//! Whether any of it may be on screen at all is [`app`](crate::app)'s call.

use core::time::Duration;

use bridge_core::approval::Operation;

use crate::relay::Usage;
use crate::scene::{Scene, TICK_MS};

/// How long after the last report it still counts as traffic.
pub const LINGER: Duration = Duration::from_secs(1);
/// How long a success stays on screen.
pub const DONE_TIME: Duration = Duration::from_millis(2500);

#[derive(Debug, Default)]
pub struct Live {
    usage: Usage,
    powered: bool,
    /// When a report last passed.
    traffic_at: Option<Duration>,
    done: Option<(Operation, Duration)>,
    /// The scene that is showing, and since when.
    shown: Option<(Scene, Duration)>,
}

/// A frame for [`Frame::render_live`](crate::scene::Frame::render_live).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shot {
    pub scene: Scene,
    pub tick: u32,
    pub done: Option<Operation>,
    /// 5V is on.
    pub powered: bool,
}

impl Live {
    /// Takes the relay's counters. With 5V off nothing is remembered but where
    /// they stand.
    pub fn observe(&mut self, usage: Usage, powered: bool, now: Duration) {
        self.powered = powered;
        let last = core::mem::replace(&mut self.usage, usage);
        if !powered {
            self.traffic_at = None;
            self.done = None;
            return;
        }
        if usage.reports != last.reports {
            self.traffic_at = Some(now);
        }
        if usage.successes != last.successes {
            self.done = usage.success.map(|op| (op, now + DONE_TIME));
        }
    }

    /// The scene for now; `linked`: the dongle is there and in range.
    fn scene(&self, linked: bool, now: Duration) -> Scene {
        let traffic = self
            .traffic_at
            .is_some_and(|at| now.saturating_sub(at) < LINGER);
        if !self.powered {
            // At rest: the relay has nothing to show.
            if linked {
                Scene::Idle
            } else {
                Scene::Searching
            }
        } else if !linked {
            Scene::Searching
        } else if traffic && self.usage.touch {
            Scene::Touch
        } else if self.done.is_some_and(|(_, until)| now < until) {
            Scene::Done
        } else if traffic {
            Scene::Relaying
        } else {
            Scene::Idle
        }
    }

    /// The frame to draw now.
    pub fn shot(&mut self, linked: bool, now: Duration) -> Shot {
        let scene = self.scene(linked, now);
        let since = match self.shown {
            Some((shown, since)) if shown == scene => since,
            _ => now,
        };
        self.shown = Some((scene, since));
        Shot {
            scene,
            tick: (now.saturating_sub(since).as_millis() / u128::from(TICK_MS)) as u32,
            done: self.done.map(|(op, _)| op),
            powered: self.powered,
        }
    }

    /// Something else has the screen.
    pub fn hide(&mut self) {
        self.shown = None;
    }

    /// The scene that is showing, if any.
    pub fn showing(&self) -> Option<Scene> {
        self.shown.map(|(scene, _)| scene)
    }

    /// Time left until the animation moves on.
    pub fn until_next_tick(&self, now: Duration) -> Option<Duration> {
        let (_, since) = self.shown?;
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

    fn usage(reports: u32, touch: bool, successes: u32) -> Usage {
        Usage {
            reports,
            touch,
            successes,
            success: (successes > 0).then_some(Operation::Register),
            ..Usage::default()
        }
    }

    #[test]
    fn idle_until_traffic_and_again_after_it() {
        let mut live = Live::default();
        live.observe(usage(0, false, 0), true, ms(0));
        assert_eq!(live.shot(true, ms(0)).scene, Scene::Idle);
        live.observe(usage(1, false, 0), true, ms(100));
        assert_eq!(live.shot(true, ms(100)).scene, Scene::Relaying);
        assert_eq!(live.shot(true, ms(1099)).scene, Scene::Relaying);
        assert_eq!(live.shot(true, ms(1100)).scene, Scene::Idle);
    }

    #[test]
    fn no_link_wins_over_everything() {
        let mut live = Live::default();
        live.observe(usage(1, true, 1), true, ms(0));
        assert_eq!(live.shot(false, ms(0)).scene, Scene::Searching);
    }

    #[test]
    fn a_touch_wins_over_done_and_done_over_traffic() {
        let mut live = Live::default();
        live.observe(usage(1, false, 1), true, ms(0));
        let shot = live.shot(true, ms(0));
        assert_eq!(shot.scene, Scene::Done);
        assert_eq!(shot.done, Some(Operation::Register));
        live.observe(usage(2, true, 1), true, ms(100));
        assert_eq!(live.shot(true, ms(100)).scene, Scene::Touch);
        live.observe(usage(3, false, 1), true, ms(200));
        assert_eq!(live.shot(true, ms(200)).scene, Scene::Done);
        assert_eq!(live.shot(true, DONE_TIME).scene, Scene::Idle);
    }

    #[test]
    fn a_silent_authenticator_is_not_waiting_for_a_touch_for_ever() {
        let mut live = Live::default();
        live.observe(usage(1, true, 0), true, ms(0));
        assert_eq!(live.shot(true, LINGER).scene, Scene::Idle);
    }

    #[test]
    fn nothing_carries_over_5v_off() {
        let mut live = Live::default();
        live.observe(usage(1, false, 1), true, ms(0));
        live.observe(usage(1, false, 1), false, ms(10));
        live.observe(usage(1, false, 1), true, ms(20));
        assert_eq!(live.shot(true, ms(20)).scene, Scene::Idle);
    }

    #[test]
    fn at_rest_it_is_idle_or_searching() {
        let mut live = Live::default();
        live.observe(usage(1, true, 1), false, ms(0));
        let shot = live.shot(true, ms(0));
        assert_eq!((shot.scene, shot.powered), (Scene::Idle, false));
        assert_eq!(live.shot(false, ms(0)).scene, Scene::Searching);
    }

    #[test]
    fn ticks_count_from_when_the_scene_appeared() {
        let mut live = Live::default();
        assert_eq!(live.until_next_tick(ms(0)), None);
        assert_eq!(live.shot(true, ms(500)).tick, 0);
        assert_eq!(live.shot(true, ms(500 + 3 * TICK_MS)).tick, 3);
        assert_eq!(live.shot(false, ms(900)).tick, 0);
        live.hide();
        assert_eq!(live.showing(), None);
    }
}
