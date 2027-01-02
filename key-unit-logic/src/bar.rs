//! The status bar at the top of every screen drawn on the pixel grid: the link
//! to the dongle and developer mode on the left, the battery on the right.
//! [`Screen`](crate::screen::Screen) draws it over the top [`ROWS`] rows, which
//! the screens leave free. The text status screen has no room for it.

use alloc::format;
use alloc::string::String;

use crate::scene::{Frame, Ink, WIDTH};

/// The grid rows it covers.
pub const ROWS: i32 = 7;
/// Inside the battery's outline.
const CELL_WIDTH: i32 = 6;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Dongle {
    /// No pairing is stored.
    #[default]
    Unpaired,
    Down,
    Up,
    /// Up, but the range lock refuses it.
    OutOfRange,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bar {
    /// Percent; `None` if there is no reading.
    pub battery: Option<u8>,
    pub low_battery: bool,
    pub charging: bool,
    pub dongle: Dongle,
    pub dev_mode: bool,
}

impl Bar {
    pub fn draw(&self, frame: &mut Frame) {
        frame.rect(0, 0, WIDTH as i32, ROWS, Ink::Ground);
        self.draw_dongle(frame);
        if self.dev_mode {
            frame.text_at("DEV", 16, 1, Ink::Gold, 1);
        }
        self.draw_battery(frame);
    }

    /// Three rising bars, with a mark for what is wrong.
    fn draw_dongle(&self, frame: &mut Frame) {
        let ink = match self.dongle {
            Dongle::Up => Ink::Ok,
            Dongle::OutOfRange => Ink::Gold,
            Dongle::Down | Dongle::Unpaired => Ink::Star,
        };
        for (x, height) in [(2, 1), (4, 3), (6, 5)] {
            frame.rect(x, 6 - height, 1, height, ink);
        }
        match self.dongle {
            Dongle::Down => {
                for (x, y) in [(9, 2), (11, 2), (10, 3), (9, 4), (11, 4)] {
                    frame.rect(x, y, 1, 1, Ink::Bad);
                }
            }
            Dongle::Unpaired => frame.text_at("?", 9, 1, Ink::Gold, 1),
            Dongle::Up | Dongle::OutOfRange => {}
        }
    }

    fn draw_battery(&self, frame: &mut Frame) {
        let ink = if self.low_battery {
            Ink::Bad
        } else {
            Ink::Text
        };
        // The outline and its terminal.
        frame.rect(63, 1, CELL_WIDTH + 2, 5, Ink::Metal);
        frame.rect(64, 2, CELL_WIDTH, 3, Ink::Ground);
        frame.rect(71, 2, 1, 3, Ink::Metal);
        if let Some(percent) = self.battery {
            // Rounded up: only an empty battery shows an empty cell.
            let filled = (i32::from(percent.min(100)) * CELL_WIDTH + 99) / 100;
            let fill = if self.low_battery { Ink::Bad } else { Ink::Ok };
            frame.rect(64, 2, filled, 3, fill);
        }
        let text = self
            .battery
            .map_or_else(|| String::from("?"), |percent| format!("{percent}%"));
        let x = 62 - (text.len() as i32 * 4 - 1);
        frame.text_at(&text, x, 1, ink, 1);
        if self.charging {
            // A bolt.
            for (dx, dy, width) in [(2, 0, 1), (1, 1, 1), (0, 2, 3), (1, 3, 1), (0, 4, 1)] {
                frame.rect(x - 5 + dx, 1 + dy, width, 1, Ink::Gold);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn drawn(bar: Bar) -> Frame {
        let mut frame = Frame::new();
        bar.draw(&mut frame);
        frame
    }

    fn full() -> Bar {
        Bar {
            battery: Some(100),
            low_battery: false,
            charging: true,
            dongle: Dongle::Up,
            dev_mode: true,
        }
    }

    #[test]
    fn stays_within_its_rows() {
        for spans in drawn(full()).changes(&Frame::new()) {
            assert!((spans.y as i32) < ROWS);
        }
    }

    #[test]
    fn every_value_shows() {
        let others = [
            Bar {
                battery: Some(40),
                ..full()
            },
            Bar {
                battery: None,
                ..full()
            },
            Bar {
                low_battery: true,
                ..full()
            },
            Bar {
                charging: false,
                ..full()
            },
            Bar {
                dev_mode: false,
                ..full()
            },
            Bar {
                dongle: Dongle::Down,
                ..full()
            },
            Bar {
                dongle: Dongle::Unpaired,
                ..full()
            },
            Bar {
                dongle: Dongle::OutOfRange,
                ..full()
            },
        ];
        for other in others {
            assert!(
                drawn(other).changes(&drawn(full())).next().is_some(),
                "{other:?}"
            );
        }
    }

    #[test]
    fn a_change_of_charge_redraws_only_the_right_end() {
        let lower = Bar {
            battery: Some(99),
            ..full()
        };
        let spans: Vec<_> = drawn(lower).changes(&drawn(full())).collect();
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|span| span.start >= 40), "{spans:?}");
    }
}
