//! CST226SE capacitive touch controller, one finger, polled.
//!
//! It shares the I2C bus with the PMU, and the PMU decides about 5V, so the
//! controller is **held in reset** whenever it is not wanted. It is wanted
//! while 5V is confirmed off, and while a request from the computer waits for
//! approval, which is with 5V on. In the second case it is
//! [held](Cst226se::hold_now) before 5V is switched off, so that it cannot jam
//! the bus then. Its errors stay in here.
//!
//! The report layout follows SensorLib's `TouchDrvCST226.cpp`, the reset times
//! its `reset()`; the orientation follows LilyGO's `CapacitiveTouch` example,
//! by which the raw coordinates are the portrait panel's. **None of it is
//! verified on hardware.**

use core::time::Duration;

use embedded_graphics::geometry::Point;
use embedded_hal::digital::OutputPin;
use embedded_hal::i2c::I2c;
use log::warn;

use crate::input::Touch;
use crate::screen::{PANEL_HEIGHT, PANEL_WIDTH};

pub const ADDRESS: u8 = 0x5A;

/// How often to poll while the controller is wanted.
pub const POLL: Duration = Duration::from_millis(20);
/// Reset low, then this long before the first read.
pub const RESET_LOW: Duration = Duration::from_millis(100);
pub const START_UP: Duration = Duration::from_millis(100);
/// Failed reads in a row before the controller is reset.
pub const MAX_ERRORS: u8 = 5;
/// How long it then stays in reset, so that a dead one is left alone.
pub const BACK_OFF: Duration = Duration::from_secs(2);

const REG_REPORT: u8 = 0x00;
const REPORT_LEN: usize = 28;
/// Marks a valid report, at byte 6.
const REPORT_MARK: u8 = 0xAB;
const MAX_FINGERS: u8 = 5;

/// The first finger in a report, if there is one.
fn finger(report: &[u8; REPORT_LEN]) -> Option<Point> {
    let [first, x, y, low, _, count, mark, ..] = *report;
    let fingers = count & 0x7F;
    let valid = mark == REPORT_MARK
        && first != REPORT_MARK
        && first != 0
        // The top bit marks the key below the screen, which is not used.
        && count & 0x80 == 0
        && (1..=MAX_FINGERS).contains(&fingers);
    valid.then(|| {
        let x = i32::from(x) << 4 | i32::from(low >> 4);
        let y = i32::from(y) << 4 | i32::from(low & 0x0F);
        Point::new(
            x.min(PANEL_WIDTH as i32 - 1),
            y.min(PANEL_HEIGHT as i32 - 1),
        )
    })
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// Reset low since then.
    Held {
        since: Duration,
    },
    /// Released, not to be read before then.
    Starting {
        until: Duration,
    },
    Ready,
}

pub struct Cst226se<I, R> {
    i2c: I,
    reset: R,
    state: State,
    /// Where the finger was last, while it is down.
    finger: Option<Point>,
    errors: u8,
    /// Not to be released before then.
    back_off_until: Duration,
}

impl<I: I2c, R: OutputPin> Cst226se<I, R> {
    /// Puts the controller in reset. `i2c` should give up quickly.
    pub fn new(i2c: I, reset: R) -> Self {
        let mut touch = Self {
            i2c,
            reset,
            state: State::Ready,
            finger: None,
            errors: 0,
            back_off_until: Duration::ZERO,
        };
        touch.hold(Duration::ZERO);
        touch
    }

    /// Whether it is out of reset or about to be.
    pub fn is_enabled(&self) -> bool {
        !matches!(self.state, State::Held { .. })
    }

    /// Whether the last read succeeded and showed a finger. A contact can end
    /// without an `Up`, when the controller stops answering or is held.
    pub fn contact(&self) -> bool {
        self.finger.is_some() && self.errors == 0
    }

    /// Releases the controller from reset, or holds it there. Call on every
    /// pass: releasing waits for the reset to have lasted long enough.
    pub fn set_enabled(&mut self, enabled: bool, now: Duration) {
        match (self.state, enabled) {
            (State::Held { since }, true) => {
                if now >= self.back_off_until && now.saturating_sub(since) >= RESET_LOW {
                    match self.reset.set_high() {
                        Ok(()) => {
                            self.state = State::Starting {
                                until: now + START_UP,
                            }
                        }
                        Err(e) => warn!("touch reset pin: {e:?}"),
                    }
                }
            }
            (State::Starting { .. } | State::Ready, false) => self.hold(now),
            _ => {}
        }
    }

    /// Puts the controller in reset at once, if it is out of it.
    pub fn hold_now(&mut self, now: Duration) {
        self.set_enabled(false, now);
    }

    fn hold(&mut self, now: Duration) {
        if let Err(e) = self.reset.set_low() {
            warn!("touch reset pin: {e:?}");
        }
        self.state = State::Held { since: now };
        // No made-up `Up`: it could count as a tap.
        self.finger = None;
        self.errors = 0;
    }

    /// Reads the controller once and returns what changed. Does no I2C while
    /// it is held or starting.
    pub fn poll(&mut self, now: Duration) -> Option<Touch> {
        match self.state {
            State::Held { .. } => return None,
            State::Starting { until } if now < until => return None,
            State::Starting { .. } | State::Ready => self.state = State::Ready,
        }
        let mut report = [0; REPORT_LEN];
        if let Err(e) = self.i2c.write_read(ADDRESS, &[REG_REPORT], &mut report) {
            self.errors += 1;
            if self.errors >= MAX_ERRORS {
                warn!("touch not answering, resetting it: {e:?}");
                self.hold(now);
                self.back_off_until = now + BACK_OFF;
            }
            return None;
        }
        self.errors = 0;
        let at = finger(&report);
        let touch = match (self.finger, at) {
            (None, Some(at)) => Some(Touch::Down(at)),
            (Some(last), Some(at)) if at != last => Some(Touch::Move(at)),
            (Some(last), None) => Some(Touch::Up(last)),
            _ => None,
        };
        self.finger = at;
        touch
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    use super::*;

    #[derive(Default)]
    struct Bus {
        report: [u8; REPORT_LEN],
        dead: bool,
        reads: usize,
    }

    impl ErrorType for Bus {
        type Error = ErrorKind;
    }

    impl I2c for Bus {
        fn transaction(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), ErrorKind> {
            assert_eq!(address, ADDRESS);
            self.reads += 1;
            if self.dead {
                return Err(ErrorKind::Other);
            }
            match ops {
                [Operation::Write([REG_REPORT]), Operation::Read(out)] => {
                    out.copy_from_slice(&self.report);
                }
                _ => panic!("unexpected transaction"),
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct Pin {
        high: bool,
    }

    impl embedded_hal::digital::ErrorType for Pin {
        type Error = Infallible;
    }

    impl OutputPin for Pin {
        fn set_low(&mut self) -> Result<(), Infallible> {
            self.high = false;
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            self.high = true;
            Ok(())
        }
    }

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn report(x: u16, y: u16) -> [u8; REPORT_LEN] {
        let mut report = [0; REPORT_LEN];
        report[0] = 0x06;
        report[1] = (x >> 4) as u8;
        report[2] = (y >> 4) as u8;
        report[3] = ((x & 0x0F) << 4) as u8 | (y & 0x0F) as u8;
        report[5] = 1;
        report[6] = REPORT_MARK;
        report
    }

    /// Released from reset and started, at 200 ms.
    fn started() -> Cst226se<Bus, Pin> {
        let mut touch = Cst226se::new(Bus::default(), Pin::default());
        touch.set_enabled(true, ms(100));
        assert!(touch.reset.high);
        assert_eq!(touch.poll(ms(199)), None);
        assert_eq!(touch.i2c.reads, 0);
        touch
    }

    #[test]
    fn starts_in_reset_and_leaves_the_bus_alone() {
        let mut touch = Cst226se::new(Bus::default(), Pin { high: true });
        assert!(!touch.reset.high);
        assert_eq!(touch.poll(ms(5000)), None);
        touch.set_enabled(true, ms(99));
        assert!(!touch.reset.high && !touch.is_enabled());
        assert_eq!(touch.i2c.reads, 0);
    }

    #[test]
    fn follows_a_finger() {
        let mut touch = started();
        assert_eq!(touch.poll(ms(200)), None);
        touch.i2c.report = report(111, 450);
        let at = Point::new(111, 450);
        assert_eq!(touch.poll(ms(220)), Some(Touch::Down(at)));
        assert_eq!(touch.poll(ms(240)), None);
        touch.i2c.report = report(5, 9);
        let to = Point::new(5, 9);
        assert_eq!(touch.poll(ms(260)), Some(Touch::Move(to)));
        touch.i2c.report[5] = 0;
        assert_eq!(touch.poll(ms(280)), Some(Touch::Up(to)));
        assert_eq!(touch.poll(ms(300)), None);
    }

    #[test]
    fn ignores_reports_that_are_not_a_finger() {
        for (byte, value) in [(6, 0), (0, 0), (0, REPORT_MARK), (5, 0), (5, 0x80), (5, 6)] {
            let mut bad = report(10, 10);
            bad[byte] = value;
            assert_eq!(finger(&bad), None, "byte {byte} = {value:#x}");
        }
        assert_eq!(finger(&report(4000, 4000)), Some(Point::new(221, 479)));
    }

    #[test]
    fn holding_it_forgets_the_finger_without_lifting_it() {
        let mut touch = started();
        touch.i2c.report = report(10, 10);
        assert!(touch.poll(ms(200)).is_some());
        assert!(touch.contact());
        touch.set_enabled(false, ms(220));
        assert!(!touch.contact());
        assert!(!touch.reset.high);
        assert_eq!(touch.poll(ms(240)), None);
        touch.set_enabled(true, ms(400));
        assert_eq!(
            touch.poll(ms(500)),
            Some(Touch::Down(Point::new(10, 10))),
            "a new contact"
        );
    }

    #[test]
    fn a_controller_that_stops_answering_is_reset_and_left_alone_a_while() {
        let mut touch = started();
        touch.i2c.dead = true;
        for i in 0..u64::from(MAX_ERRORS) {
            assert!(touch.is_enabled());
            assert_eq!(touch.poll(ms(200 + i * 20)), None);
        }
        assert!(!touch.reset.high);
        let reads = touch.i2c.reads;
        touch.set_enabled(true, ms(2000));
        assert_eq!(touch.poll(ms(2000)), None);
        assert!(!touch.is_enabled());
        assert_eq!(touch.i2c.reads, reads);
        touch.set_enabled(true, ms(2280));
        assert!(touch.is_enabled());
    }
}
