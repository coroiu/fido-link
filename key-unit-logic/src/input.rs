//! What the user does to the key unit: two buttons and the touchscreen.

use embedded_graphics::geometry::Point;

/// The buttons, in the order [`crate::app::Platform::buttons`]
/// reports them. Buttons are polled levels, not events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// GPIO12.
    Power = 0,
    /// GPIO16.
    Demo = 1,
    /// GPIO0. Only a strapping pin while the chip is being reset.
    Boot = 2,
}

/// One finger on the screen, in panel pixels (222x480, origin top left). A
/// contact is `Down`, any number of `Move`s, then `Up`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down(Point),
    Move(Point),
    Up(Point),
}
