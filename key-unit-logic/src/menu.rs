//! The device settings menu, as the `device` screen of `Menu.dc.html` in
//! `.planning/design/project/` draws it, built on [`crate::ui`].
//!
//! The menu shows [`Info`] and asks for changes with [`Command`]; it changes
//! nothing itself.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::input::Touch;
use crate::scene::{Frame, Ink};
use crate::settings::Settings;
use crate::ui::{Gesture, Gestures, List, Row, Stack, TouchButton};

/// Closes the root screen, goes back from the others.
const BACK: TouchButton = TouchButton::new(2, 142, 70, 16, Ink::Ground, Ink::Request);
const CONFIRM: TouchButton = TouchButton::new(2, 120, 70, 18, Ink::Dark, Ink::Gold);
const LIST_TOP: i32 = 18;
const LIST_HEIGHT: i32 = 122;

/// What the rows show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Info {
    pub settings: Settings,
    pub dev_mode: bool,
    /// Percent; `None` if the PMU could not be read.
    pub battery: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Use and store these.
    Set(Settings),
    /// Confirmed by the user. Restarts the board.
    ToggleDevMode,
}

/// The rows of the device screen, in order.
#[derive(Debug, Clone, Copy)]
enum Item {
    ScreenOff,
    Brightness,
    /// Read only: there is no pairing yet.
    Pairing,
    /// Read only.
    Battery,
    DevMode,
}

const ITEMS: [Item; 5] = [
    Item::ScreenOff,
    Item::Brightness,
    Item::Pairing,
    Item::Battery,
    Item::DevMode,
];

impl Item {
    fn row(self, info: &Info) -> Row {
        match self {
            Item::ScreenOff => {
                let seconds = info.settings.screen_off_seconds();
                let value = if seconds < 60 {
                    format!("{seconds} SEC")
                } else {
                    format!("{} MIN", seconds / 60)
                };
                Row::new("SCREEN OFF", value)
            }
            Item::Brightness => Row::new("BRIGHTNESS", format!("{}", info.settings.brightness())),
            Item::Pairing => Row::new("PAIRING", "NO DONGLE"),
            Item::Battery => Row::new(
                "BATTERY",
                info.battery
                    .map_or_else(|| String::from("?"), |percent| format!("{percent}")),
            ),
            Item::DevMode => Row::new("DEV MODE", on_off(info.dev_mode)),
        }
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "ON"
    } else {
        "OFF"
    }
}

fn rows(info: &Info) -> Vec<Row> {
    ITEMS.iter().map(|item| item.row(info)).collect()
}

#[derive(Debug)]
enum Page {
    Device(List),
    /// Developer mode opens a network listener, so one tap is not enough.
    ConfirmDevMode,
}

/// Closed until tapped.
#[derive(Default)]
pub struct Menu {
    pages: Stack<Page>,
    gestures: Gestures,
    info: Info,
    /// Shown in place of the title until the menu is closed.
    notice: Option<&'static str>,
}

impl Menu {
    /// The showing screen's title, or `None` while closed.
    pub fn title(&self) -> Option<&'static str> {
        self.pages.top().map(|page| match page {
            Page::Device(_) => "DEVICE",
            Page::ConfirmDevMode => "DEV MODE",
        })
    }

    pub fn close(&mut self) {
        self.pages.clear();
        self.gestures.cancel();
        self.notice = None;
    }

    pub fn set_notice(&mut self, notice: &'static str) {
        self.notice = Some(notice);
    }

    /// Updates what the rows show, keeping the scroll position.
    pub fn set_info(&mut self, info: Info) {
        if info == self.info {
            return;
        }
        self.info = info;
        // Only the root has rows, so it is the top whenever they can be seen.
        if let Some(Page::Device(list)) = self.pages.top_mut() {
            list.rows = rows(&info);
        }
    }

    pub fn touch(&mut self, touch: Touch) -> Option<Command> {
        let gesture = self.gestures.feed(touch)?;
        let info = self.info;
        match (self.pages.top_mut(), gesture) {
            (None, Gesture::Tap(_)) => {
                self.open();
                None
            }
            (None, Gesture::Drag { .. }) => None,
            (Some(Page::Device(list)), Gesture::Drag { from, dy }) => {
                list.drag(from, dy);
                None
            }
            (Some(Page::ConfirmDevMode), Gesture::Drag { .. }) => None,
            (Some(_), Gesture::Tap(at)) if BACK.hit(at) => {
                self.back();
                None
            }
            (Some(Page::ConfirmDevMode), Gesture::Tap(at)) => {
                CONFIRM.hit(at).then_some(Command::ToggleDevMode)
            }
            (Some(Page::Device(list)), Gesture::Tap(at)) => match ITEMS.get(list.hit(at)?)? {
                Item::ScreenOff => Some(Command::Set(info.settings.next_screen_off())),
                Item::Brightness => Some(Command::Set(info.settings.next_brightness())),
                Item::DevMode => {
                    self.pages.push(Page::ConfirmDevMode);
                    None
                }
                Item::Pairing | Item::Battery => None,
            },
        }
    }

    fn open(&mut self) {
        let list = List::new(LIST_TOP, LIST_HEIGHT, rows(&self.info));
        self.pages.push(Page::Device(list));
    }

    fn back(&mut self) {
        self.pages.pop();
        if self.pages.depth() == 0 {
            self.notice = None;
        } else if let Some(Page::Device(list)) = self.pages.top_mut() {
            list.rows = rows(&self.info);
        }
    }

    /// Covers the whole frame. Draws nothing but the background while closed.
    pub fn draw(&self, frame: &mut Frame) {
        frame.fill(Ink::Bg);
        let (Some(page), Some(title)) = (self.pages.top(), self.title()) else {
            return;
        };
        let pressed = self.gestures.pressed();
        match page {
            Page::Device(list) => list.draw(frame, pressed),
            Page::ConfirmDevMode => {
                let turn = format!("TURN {}", on_off(!self.info.dev_mode));
                centred(frame, &turn, 32, Ink::Gold, 2);
                let about: [&str; 3] = if self.info.dev_mode {
                    ["NO MORE LOGS", "OR UPDATES", "OVER WIFI"]
                } else {
                    ["ALLOWS LOGS", "AND UPDATES", "OVER WIFI"]
                };
                for (line, y) in about.into_iter().zip([56, 64, 72]) {
                    centred(frame, line, y, Ink::Text, 1);
                }
                centred(frame, "RESTARTS", 90, Ink::Metal, 1);
                CONFIRM.draw(frame, "CONFIRM", pressed);
            }
        }
        frame.rect(0, 0, 74, 16, Ink::Ground);
        match self.notice {
            Some(notice) => centred(frame, notice, 6, Ink::Bad, 1),
            None => centred(frame, title, 6, Ink::Gold, 1),
        }
        let back = if self.pages.depth() > 1 {
            "< BACK"
        } else {
            "CLOSE"
        };
        BACK.draw(frame, back, pressed);
    }
}

/// One line of text, centred across the screen.
fn centred(frame: &mut Frame, text: &str, y: i32, ink: Ink, size: i32) {
    let width = (text.len() as i32 * 4 - 1) * size;
    frame.text_at(text, 37 - width / 2, y, ink, size);
}

#[cfg(test)]
mod tests {
    use embedded_graphics::geometry::Point;

    use super::*;

    /// Panel y of the middle of each row, and of the two buttons.
    const SCREEN_OFF: i32 = 81;
    const BRIGHTNESS: i32 = 141;
    const PAIRING: i32 = 201;
    const BATTERY: i32 = 261;
    const DEV_MODE: i32 = 321;
    const CONFIRM_Y: i32 = 387;
    const BACK_Y: i32 = 450;

    fn tap(menu: &mut Menu, y: i32) -> Option<Command> {
        menu.touch(Touch::Down(Point::new(111, y)));
        menu.touch(Touch::Up(Point::new(111, y)))
    }

    fn open() -> Menu {
        let mut menu = Menu::default();
        tap(&mut menu, 240);
        menu
    }

    fn values(menu: &Menu) -> Vec<String> {
        match menu.pages.top() {
            Some(Page::Device(list)) => list.rows.iter().map(|r| r.value.clone()).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn opens_and_closes() {
        let mut menu = Menu::default();
        assert_eq!(menu.title(), None);
        tap(&mut menu, 240);
        assert_eq!(menu.title(), Some("DEVICE"));
        tap(&mut menu, BACK_Y);
        assert_eq!(menu.title(), None);
    }

    #[test]
    fn rows_show_what_they_are_given() {
        let mut menu = open();
        assert_eq!(values(&menu), ["30 SEC", "70", "NO DONGLE", "?", "OFF"]);
        menu.set_info(Info {
            settings: Settings::from_stored(Some(100), Some(300)),
            dev_mode: true,
            battery: Some(82),
        });
        assert_eq!(values(&menu), ["5 MIN", "100", "NO DONGLE", "82", "ON"]);
    }

    #[test]
    fn taps_ask_for_changes() {
        let mut menu = open();
        let settings = Settings::default();
        assert_eq!(
            tap(&mut menu, SCREEN_OFF),
            Some(Command::Set(settings.next_screen_off()))
        );
        assert_eq!(
            tap(&mut menu, BRIGHTNESS),
            Some(Command::Set(settings.next_brightness()))
        );
        assert_eq!(tap(&mut menu, PAIRING), None);
        assert_eq!(tap(&mut menu, BATTERY), None);
        assert_eq!(menu.title(), Some("DEVICE"));
    }

    #[test]
    fn dev_mode_needs_a_confirmation() {
        let mut menu = open();
        assert_eq!(tap(&mut menu, DEV_MODE), None);
        assert_eq!(menu.title(), Some("DEV MODE"));
        // A second tap on the same spot does nothing.
        assert_eq!(tap(&mut menu, DEV_MODE), None);
        assert_eq!(tap(&mut menu, BACK_Y), None);
        assert_eq!(menu.title(), Some("DEVICE"));
        tap(&mut menu, DEV_MODE);
        assert_eq!(tap(&mut menu, CONFIRM_Y), Some(Command::ToggleDevMode));
    }

    #[test]
    fn a_drag_asks_for_nothing() {
        let mut menu = open();
        menu.touch(Touch::Down(Point::new(111, BRIGHTNESS)));
        menu.touch(Touch::Move(Point::new(111, BRIGHTNESS - 40)));
        assert_eq!(
            menu.touch(Touch::Up(Point::new(111, BRIGHTNESS - 40))),
            None
        );
    }
}
