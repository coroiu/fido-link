//! The menu, as `Menu.dc.html` in `.planning/design/project/` draws it, built
//! on [`crate::ui`]. The YubiKey screens are in [`crate::key_menu`].
//!
//! The menu shows [`Info`] and asks for changes with [`Command`]; it changes
//! nothing itself.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::Ipv4Addr;
use core::time::Duration;

use bridge_core::approval::Operation;

use crate::activity::{age, Log, Outcome as Ended};
use crate::approval::Name;
use crate::bar;
use crate::diagnostics::{self, Link};
use crate::icons::Icon;
use crate::input::Touch;
use crate::key_menu::{draw_confirm, Intent, KeyData, KeyPage, Nav, CANCEL, HOLD};
use crate::prompt::shown_char;
use crate::recent::Recent;
use crate::scene::{Frame, Ink};
use crate::settings::Settings;
use crate::ui::{Gesture, Gestures, List, Row, Stack, TouchButton};
use crate::yubikey::{Job, Outcome};

/// How long a destructive confirmation has to be held.
pub const HOLD_TIME: Duration = Duration::from_secs(3);
/// A finger that lands this soon after another screen appeared was aimed at the
/// one before, as the second tap of a double tap is.
pub const SETTLE_TIME: Duration = Duration::from_millis(300);

/// Closes the root screen, goes back from the others.
pub(crate) const BACK: TouchButton = TouchButton::new(2, 142, 70, 16, Ink::Ground, Ink::Request);
/// On the diagnostics screen, below what it says.
const LOG: TouchButton = TouchButton::new(2, 123, 70, 16, Ink::Ground, Ink::Request);
const CONFIRM: TouchButton = TouchButton::new(2, 120, 70, 18, Ink::Dark, Ink::Gold);
pub(crate) const LIST_TOP: i32 = 18;
pub(crate) const LIST_HEIGHT: i32 = 122;

/// What the rows show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Info {
    pub settings: Settings,
    pub dev_mode: bool,
    /// Percent; `None` if the PMU could not be read.
    pub battery: Option<u8>,
    /// A dongle's pairing is stored.
    pub paired: bool,
    pub low_battery: bool,
    pub battery_mv: Option<u16>,
    pub link: Link,
    /// Developer mode's, while on the network.
    pub address: Option<Ipv4Addr>,
    /// The range lock is on and the dongle is out of range.
    pub out_of_range: bool,
    /// 5V is confirmed off.
    pub five_volts_off: bool,
    /// One of the control loop's fixed texts.
    pub last_error: Option<&'static str>,
    pub version: &'static str,
    /// The platform can read OATH codes: the root screen offers them.
    pub codes: bool,
}

#[derive(Debug)]
pub enum Command {
    /// Use and store these.
    Set(Settings),
    /// Confirmed by the user. Restarts the board.
    ToggleDevMode,
    /// Confirmed by the user. Erase the pairing; restarts the board.
    ForgetPairing,
    /// Show the screen design demo.
    Demo,
    /// Do this with the YubiKey; [`Menu::finish`] takes the result.
    Yubikey(Job),
}

/// The rows of the device screen, in order.
#[derive(Debug, Clone, Copy)]
enum Item {
    ScreenOff,
    Brightness,
    /// Read only: pairing starts by plugging the dongle in with 5V on.
    Pairing,
    /// Read only.
    Battery,
    DevMode,
    /// Whether registrations and sign-ins have to be approved here.
    Approval,
    /// Whether requests are refused while the dongle is out of range.
    RangeLock,
    /// Shows the screen design; nothing in it is real.
    Demo,
    /// Only while paired, and last, so that the other rows keep their places.
    Forget,
}

const ITEMS: [Item; 9] = [
    Item::ScreenOff,
    Item::Brightness,
    Item::Pairing,
    Item::Battery,
    Item::DevMode,
    Item::Approval,
    Item::RangeLock,
    Item::Demo,
    Item::Forget,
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
            Item::Brightness => Row::new(
                "BRIGHTNESS",
                if info.settings.auto_brightness() {
                    String::from("AUTO")
                } else {
                    format!("{}", info.settings.brightness())
                },
            ),
            Item::Pairing => Row::new(
                "PAIRING",
                if info.paired { "1 DONGLE" } else { "NO DONGLE" },
            ),
            Item::Battery => Row::new(
                "BATTERY",
                info.battery
                    .map_or_else(|| String::from("?"), |percent| format!("{percent}")),
            ),
            // The address to push updates to is read here.
            Item::DevMode => match info.address.filter(|_| info.dev_mode) {
                Some(address) => Row::new("DEV MODE", format!("{address}")),
                None => Row::new("DEV MODE", on_off(info.dev_mode)),
            },
            Item::Approval => Row::new("APPROVAL", on_off(info.settings.approval())),
            Item::RangeLock => Row::new("RANGE LOCK", on_off(info.settings.range_lock())),
            Item::Demo => Row::new("DEMO", "SCREENS"),
            Item::Forget => {
                let mut row = Row::new("FORGET", "DONGLE");
                row.ink = Ink::Bad;
                row
            }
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
    ITEMS
        .iter()
        .filter(|item| info.paired || !matches!(item, Item::Forget))
        .map(|item| item.row(info))
        .collect()
}

/// Characters of a site on a row of the activity screen.
const SITE_COLUMNS: usize = 16;
/// Activity rows: a site, and beside its icon what became of it.
const ACTIVITY_ROW_HEIGHT: i32 = 30;

/// A site on one line, keeping its end: that is where the domain is.
fn short_site(site: &Name) -> String {
    match site {
        Name::Domain(id) => {
            let shown: Vec<char> = id.chars().map(shown_char).collect();
            match shown.len().checked_sub(SITE_COLUMNS) {
                None | Some(0) => shown.into_iter().collect(),
                Some(over) => ".."
                    .chars()
                    .chain(shown[over + 2..].iter().copied())
                    .collect(),
            }
        }
        Name::Hash([a, b, c, d]) => format!("U2F {a:02X}{b:02X}{c:02X}{d:02X}"),
        Name::Key => String::from("YUBIKEY"),
    }
}

fn activity_rows(log: &Log, recording: bool, now: Duration) -> Vec<Row> {
    let mut rows = Vec::new();
    if !recording {
        let mut row = Row::new("NOT RECORDING", "APPROVAL IS OFF");
        row.ink = Ink::Gold;
        rows.push(row);
    }
    rows.extend(log.entries().map(|entry| {
        let operation = match entry.event.operation {
            Operation::Register => "REGISTER",
            Operation::SignIn => "SIGN IN",
            Operation::Reset => "RESET",
        };
        let (outcome, ink) = match entry.event.outcome {
            Ended::Succeeded => ("SUCCEEDED", Ink::Ok),
            Ended::Failed => ("FAILED", Ink::Bad),
            Ended::Denied => ("DENIED", Ink::Bad),
            Ended::TimedOut => ("TIMED OUT", Ink::Gold),
            Ended::Refused => ("REFUSED", Ink::Bad),
            Ended::Cancelled => ("CANCELLED", Ink::Metal),
            Ended::Withheld => ("DONE: UNSENT", Ink::Gold),
        };
        let when = age(now.saturating_sub(entry.at));
        let mut row = Row::new(short_site(&entry.event.site), format!("{operation} {when}"));
        row.icon = Icon::of_name(&entry.event.site);
        if row.icon.is_some() {
            // Too long for one line beside the icon.
            row.value = format!("{operation}\n{when}");
        }
        row.note = Some((String::from(outcome), ink));
        row
    }));
    rows
}

#[derive(Debug)]
enum Page {
    Root(List),
    Key(KeyPage),
    Device(List),
    /// Read only.
    Diagnostics,
    /// Read only; [`Menu::set_recent`] fills it, newest first, with how long
    /// ago each line was.
    Log(Vec<(&'static str, String)>),
    /// Read only; [`Menu::set_activity`] fills it.
    Activity(List),
    /// Developer mode opens a network listener, so one tap is not enough.
    ConfirmDevMode,
    /// Held, like the other things that cannot be undone.
    ConfirmForget,
}

/// Closed until tapped.
#[derive(Default)]
pub struct Menu {
    pages: Stack<Page>,
    gestures: Gestures,
    info: Info,
    /// Shown in place of the title until the menu is closed.
    notice: Option<&'static str>,
    key: KeyData,
    /// Since when the hold button has been held, and how far that is, in
    /// percent.
    held_since: Option<Duration>,
    progress: u8,
    /// The screen change that `tick` has seen, and until when it settles.
    seen: u32,
    quiet_until: Option<Duration>,
    /// As of the last [`Menu::tick`].
    now: Duration,
}

impl Menu {
    /// The showing screen's title, or `None` while closed.
    pub fn title(&self) -> Option<&'static str> {
        self.pages.top().map(|page| match page {
            Page::Root(_) => "MENU",
            Page::Key(key) => key.title(),
            Page::Device(_) => "DEVICE",
            Page::Diagnostics => "DIAGNOSTICS",
            Page::Activity(_) => "ACTIVITY",
            Page::Log(_) => "LOG",
            Page::ConfirmDevMode => "DEV MODE",
            Page::ConfirmForget => "FORGET",
        })
    }

    /// Whether the showing screen has a button that acts when held.
    pub fn hold_to_confirm(&self) -> bool {
        matches!(
            self.pages.top(),
            Some(Page::Key(KeyPage::Delete(_) | KeyPage::Reset) | Page::ConfirmForget)
        )
    }

    /// The OATH accounts read from the YubiKey, one line each, for tests.
    pub fn code_lines(&self) -> Vec<String> {
        self.key.code_lines(self.now)
    }

    /// Closes the menu and forgets everything about the YubiKey, PINs included.
    pub fn close(&mut self) {
        self.pages.clear();
        self.cancel_contact();
        self.notice = None;
        self.key = KeyData::default();
    }

    /// The screen went dark: nobody is at the menu any more, so the YubiKey
    /// screens and what was typed there are dropped.
    pub fn lock(&mut self) {
        if matches!(self.pages.top(), Some(Page::Key(_))) {
            self.home();
            self.key = KeyData::default();
        }
    }

    /// The finger is gone without having been lifted.
    pub fn cancel_contact(&mut self) {
        self.gestures.cancel();
        self.held_since = None;
        self.progress = 0;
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
        // Coming back to the device screen rebuilds its rows.
        if let Some(Page::Device(list)) = self.pages.top_mut() {
            list.rows = rows(&info);
        }
    }

    /// Updates the log screen, if it is showing: call on every pass, as the
    /// ages change.
    pub fn set_recent(&mut self, recent: &Recent, now: Duration) {
        if let Some(Page::Log(lines)) = self.pages.top_mut() {
            *lines = recent
                .lines()
                .map(|(line, at)| (line, age(now.saturating_sub(at))))
                .collect();
        }
    }

    /// Updates the activity screen, if it is showing: call on every pass, as
    /// the ages change. Sites are only copied out of `log` while it shows.
    pub fn set_activity(&mut self, log: &Log, now: Duration) {
        let recording = self.info.settings.approval();
        if let Some(Page::Activity(list)) = self.pages.top_mut() {
            list.rows = activity_rows(log, recording, now);
        }
    }

    pub fn touch(&mut self, touch: Touch) -> Option<Command> {
        if let Touch::Down(_) = touch {
            self.held_since = None;
            self.progress = 0;
            // A closed menu has nothing to hit by mistake.
            let settling = self.pages.changes() != self.seen || self.quiet_until.is_some();
            if settling && self.pages.depth() > 0 {
                // The whole contact does nothing.
                self.gestures.cancel();
                return None;
            }
        }
        let gesture = self.gestures.feed(touch)?;
        let info = self.info;
        let data = &self.key;
        match (self.pages.top_mut(), gesture) {
            (None, Gesture::Tap(_)) => {
                self.open();
                None
            }
            (None, Gesture::Drag { .. }) => None,
            (
                Some(Page::Root(list) | Page::Device(list) | Page::Activity(list)),
                Gesture::Drag { from, dy },
            ) => {
                list.drag(from, dy);
                None
            }
            (Some(Page::Key(page)), Gesture::Drag { from, dy }) => {
                if let Some(list) = page.list_mut() {
                    list.drag(from, dy);
                }
                None
            }
            (Some(Page::Key(page)), Gesture::Tap(at)) => {
                let nav = page.tap(at, data);
                self.go(nav)
            }
            (
                Some(Page::Diagnostics | Page::Log(_) | Page::ConfirmDevMode | Page::ConfirmForget),
                Gesture::Drag { .. },
            ) => None,
            (Some(Page::ConfirmForget), Gesture::Tap(at)) => {
                // The other button has to be held: see `tick`.
                if CANCEL.hit(at) {
                    self.back();
                }
                None
            }
            (Some(_), Gesture::Tap(at)) if BACK.hit(at) => {
                self.back();
                None
            }
            (Some(Page::Diagnostics), Gesture::Tap(at)) => {
                if LOG.hit(at) {
                    self.pages.push(Page::Log(Vec::new()));
                }
                None
            }
            (Some(Page::Log(_) | Page::Activity(_)), Gesture::Tap(_)) => None,
            (Some(Page::ConfirmDevMode), Gesture::Tap(at)) => {
                CONFIRM.hit(at).then_some(Command::ToggleDevMode)
            }
            (Some(Page::Root(list)), Gesture::Tap(at)) => match list.hit(at)? {
                0 => {
                    let list = List::new(LIST_TOP, LIST_HEIGHT, rows(&info));
                    self.pages.push(Page::Device(list));
                    None
                }
                // The YubiKey screen needs the key read first.
                1 => self.go(Nav::Run(Intent::Status, Job::Status)),
                2 => {
                    self.pages.push(Page::Diagnostics);
                    None
                }
                3 => {
                    let list = List::new(LIST_TOP, LIST_HEIGHT, Vec::new())
                        .with_row_height(ACTIVITY_ROW_HEIGHT);
                    self.pages.push(Page::Activity(list));
                    None
                }
                _ => self.go(Nav::Run(Intent::Codes, Job::Codes { password: None })),
            },
            (Some(Page::Device(list)), Gesture::Tap(at)) => match ITEMS.get(list.hit(at)?)? {
                Item::ScreenOff => Some(Command::Set(info.settings.next_screen_off())),
                Item::Brightness => Some(Command::Set(info.settings.next_brightness())),
                Item::Approval => Some(Command::Set(info.settings.toggle_approval())),
                Item::RangeLock => Some(Command::Set(info.settings.toggle_range_lock())),
                Item::DevMode => {
                    self.pages.push(Page::ConfirmDevMode);
                    None
                }
                Item::Forget => {
                    self.pages.push(Page::ConfirmForget);
                    None
                }
                Item::Demo => Some(Command::Demo),
                Item::Pairing | Item::Battery => None,
            },
        }
    }

    /// Times a held confirmation, and how long a new screen ignores fingers.
    /// Call on every pass.
    pub fn tick(&mut self, now: Duration) -> Option<Command> {
        self.now = now;
        if let Some(Page::Key(page)) = self.pages.top_mut() {
            self.key.tick(page, now);
        }
        if self.pages.changes() != self.seen {
            self.seen = self.pages.changes();
            self.quiet_until = Some(now + SETTLE_TIME);
        } else if self.quiet_until.is_some_and(|until| now >= until) {
            self.quiet_until = None;
        }
        let on_button = self.gestures.pressed().is_some_and(|at| HOLD.hit(at));
        if !(on_button && self.hold_to_confirm()) {
            self.held_since = None;
            self.progress = 0;
            return None;
        }
        let held = now.saturating_sub(*self.held_since.get_or_insert(now));
        if held < HOLD_TIME {
            self.progress = (held.as_millis() * 100 / HOLD_TIME.as_millis()) as u8;
            return None;
        }
        // The rest of this contact does nothing.
        self.cancel_contact();
        match self.pages.top() {
            Some(Page::Key(page)) => {
                let nav = page.held(&self.key);
                self.go(nav)
            }
            _ => {
                self.back();
                Some(Command::ForgetPairing)
            }
        }
    }

    /// The YubiKey waits for a touch.
    pub fn touch_wanted(&mut self) {
        if let Some(Page::Key(KeyPage::Busy { touch, .. })) = self.pages.top_mut() {
            *touch = true;
        }
    }

    /// The job asked for with [`Command::Yubikey`] is over.
    pub fn finish(&mut self, outcome: Outcome) {
        if !matches!(self.pages.top(), Some(Page::Key(KeyPage::Busy { .. }))) {
            return;
        }
        let Some(Page::Key(KeyPage::Busy { intent, .. })) = self.pages.pop() else {
            return;
        };
        self.cancel_contact();
        let (stale, under, over) = self.key.finish(intent, outcome, self.now);
        if stale {
            self.home();
            self.key = KeyData::default();
        }
        if let Some(Page::Key(page)) = self.pages.top_mut() {
            self.key.refresh(page);
            self.key.tick(page, self.now);
        }
        for page in [under, over].into_iter().flatten() {
            self.pages.push(Page::Key(page));
        }
    }

    fn go(&mut self, nav: Nav) -> Option<Command> {
        match nav {
            Nav::Stay => {}
            Nav::Push(page) => self.pages.push(Page::Key(page)),
            Nav::Replace(page) => {
                self.pages.pop();
                self.pages.push(Page::Key(page));
            }
            Nav::Back => self.back(),
            Nav::Run(intent, job) => {
                // A PIN pad or a confirmation makes way for the busy screen.
                if matches!(
                    self.pages.top(),
                    Some(Page::Key(KeyPage::Pin(_) | KeyPage::Reset))
                ) {
                    self.pages.pop();
                }
                self.pages.push(Page::Key(KeyPage::Busy {
                    intent,
                    touch: false,
                }));
                return Some(Command::Yubikey(job));
            }
        }
        None
    }

    fn open(&mut self) {
        let mut items = Vec::from([
            Row::new("DEVICE", ""),
            Row::new("YUBIKEY", ""),
            Row::new("DIAGNOSTICS", ""),
            Row::new("ACTIVITY", ""),
        ]);
        // Last, so that the other rows keep their places.
        if self.info.codes {
            items.push(Row::new("CODES", ""));
        }
        let list = List::new(LIST_TOP, LIST_HEIGHT, items);
        self.pages.push(Page::Root(list));
    }

    /// Back to the root screen.
    fn home(&mut self) {
        while self.pages.depth() > 1 {
            self.pages.pop();
        }
    }

    fn back(&mut self) {
        self.pages.pop();
        match self.pages.top_mut() {
            None => {
                self.notice = None;
                self.key = KeyData::default();
            }
            Some(Page::Device(list)) => list.rows = rows(&self.info),
            // Leaving the YubiKey screen forgets what was read from it.
            Some(Page::Root(_)) => self.key = KeyData::default(),
            Some(Page::Key(page)) => self.key.refresh(page),
            Some(
                Page::Diagnostics
                | Page::Log(_)
                | Page::Activity(_)
                | Page::ConfirmDevMode
                | Page::ConfirmForget,
            ) => {}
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
            // Its own bars.
            Page::Key(key) => return key.draw(frame, &self.key, pressed, self.progress),
            Page::Root(list) => {
                list.draw(frame, pressed);
                if self.info.low_battery {
                    // Below the rows.
                    let y = if self.info.codes { 120 } else { 104 };
                    centred(frame, "LOW BATTERY", y, Ink::Bad, 1);
                    centred(frame, "CHARGE SOON", y + 10, Ink::Text, 1);
                }
            }
            Page::Device(list) => list.draw(frame, pressed),
            Page::Activity(list) => {
                // Nothing on it can be tapped.
                list.draw(frame, None);
                if list.rows.is_empty() {
                    centred(frame, "NOTHING SINCE", 60, Ink::Metal, 1);
                    centred(frame, "RESTART", 68, Ink::Metal, 1);
                }
            }
            Page::Diagnostics => {
                let mut y = 20;
                for section in diagnostics::sections(&self.info) {
                    for (line, ink) in section {
                        frame.text_at(&line, 2, y, ink, 1);
                        y += 7;
                    }
                    y += 4;
                }
                LOG.draw(frame, "LOG", pressed);
            }
            Page::Log(lines) => {
                let mut y = 20;
                for (line, when) in lines {
                    frame.text_at(line, 2, y, Ink::Text, 1);
                    frame.text_at(when, 2, y + 7, Ink::Metal, 1);
                    y += 16;
                }
            }
            // Its own buttons, no bars.
            Page::ConfirmForget => {
                centred(frame, "FORGET", 8, Ink::Bad, 2);
                centred(frame, "DONGLE", 20, Ink::Bad, 2);
                for (line, y) in [
                    ("IT NO LONGER", 40),
                    ("REACHES THIS", 48),
                    ("KEY UNIT", 56),
                    ("TO USE IT AGAIN", 72),
                    ("PAIR BY CABLE", 80),
                ] {
                    centred(frame, line, y, Ink::Text, 1);
                }
                centred(frame, "RESTARTS", 92, Ink::Metal, 1);
                return draw_confirm(frame, pressed, self.progress);
            }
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
        match self.notice {
            Some(notice) => draw_title(frame, notice, Ink::Bad),
            None => draw_title(frame, title, Ink::Gold),
        }
        let back = if self.pages.depth() > 1 {
            "< BACK"
        } else {
            "CLOSE"
        };
        BACK.draw(frame, back, pressed);
    }
}

/// The title bar, below the status bar and a row apart from it.
pub(crate) fn draw_title(frame: &mut Frame, title: &str, ink: Ink) {
    frame.rect(0, bar::ROWS, 74, 1, Ink::Bg);
    frame.rect(0, bar::ROWS + 1, 74, 15 - bar::ROWS, Ink::Ground);
    centred(frame, title, 10, ink, 1);
}

/// One line of text, centred across the screen.
pub(crate) fn centred(frame: &mut Frame, text: &str, y: i32, ink: Ink, size: i32) {
    let width = (text.len() as i32 * 4 - 1) * size;
    frame.text_at(text, 37 - width / 2, y, ink, size);
}

#[cfg(test)]
mod tests {
    use embedded_graphics::geometry::Point;

    use super::*;
    use crate::activity::Event;

    /// Panel y of the middle of each row, and of the two buttons.
    const DEVICE: i32 = 81;
    const YUBIKEY: i32 = 141;
    const SCREEN_OFF: i32 = 81;
    const BRIGHTNESS: i32 = 141;
    const PAIRING: i32 = 201;
    const BATTERY: i32 = 261;
    const DEV_MODE: i32 = 321;
    const CONFIRM_Y: i32 = 387;
    const CANCEL_Y: i32 = 417;
    const BACK_Y: i32 = 450;
    const ACTIVITY: i32 = 261;

    fn tap(menu: &mut Menu, y: i32) -> Option<Command> {
        menu.touch(Touch::Down(Point::new(111, y)));
        let command = menu.touch(Touch::Up(Point::new(111, y)));
        settle(menu);
        command
    }

    /// Lets a new screen start listening.
    fn settle(menu: &mut Menu) {
        menu.tick(Duration::ZERO);
        menu.tick(SETTLE_TIME);
    }

    /// The device screen.
    fn open() -> Menu {
        let mut menu = Menu::default();
        tap(&mut menu, 240);
        tap(&mut menu, DEVICE);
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
        assert_eq!(menu.title(), Some("MENU"));
        tap(&mut menu, DEVICE);
        assert_eq!(menu.title(), Some("DEVICE"));
        tap(&mut menu, BACK_Y);
        assert_eq!(menu.title(), Some("MENU"));
        tap(&mut menu, BACK_Y);
        assert_eq!(menu.title(), None);
    }

    #[test]
    fn rows_show_what_they_are_given() {
        let mut menu = open();
        assert_eq!(
            values(&menu),
            [
                "30 SEC",
                "AUTO",
                "NO DONGLE",
                "?",
                "OFF",
                "ON",
                "OFF",
                "SCREENS"
            ]
        );
        menu.set_info(Info {
            settings: Settings::from_stored(Some(100), Some(300), Some(0), Some(0), Some(1)),
            dev_mode: true,
            battery: Some(82),
            paired: true,
            ..Info::default()
        });
        assert_eq!(
            values(&menu),
            ["5 MIN", "100", "1 DONGLE", "82", "ON", "OFF", "ON", "SCREENS", "DONGLE"]
        );
    }

    #[test]
    fn taps_ask_for_changes() {
        let mut menu = open();
        let settings = Settings::default();
        assert!(matches!(
            tap(&mut menu, SCREEN_OFF),
            Some(Command::Set(s)) if s == settings.next_screen_off()
        ));
        assert!(matches!(
            tap(&mut menu, BRIGHTNESS),
            Some(Command::Set(s)) if s == settings.next_brightness()
        ));
        assert!(tap(&mut menu, PAIRING).is_none());
        assert!(tap(&mut menu, BATTERY).is_none());
        assert_eq!(menu.title(), Some("DEVICE"));
    }

    #[test]
    fn dev_mode_needs_a_confirmation() {
        let mut menu = open();
        assert!(tap(&mut menu, DEV_MODE).is_none());
        assert_eq!(menu.title(), Some("DEV MODE"));
        // A second tap on the same spot does nothing.
        assert!(tap(&mut menu, DEV_MODE).is_none());
        assert!(tap(&mut menu, BACK_Y).is_none());
        assert_eq!(menu.title(), Some("DEVICE"));
        tap(&mut menu, DEV_MODE);
        assert!(matches!(
            tap(&mut menu, CONFIRM_Y),
            Some(Command::ToggleDevMode)
        ));
    }

    #[test]
    fn a_drag_asks_for_nothing() {
        let mut menu = open();
        menu.touch(Touch::Down(Point::new(111, BRIGHTNESS)));
        menu.touch(Touch::Move(Point::new(111, BRIGHTNESS - 40)));
        assert!(menu
            .touch(Touch::Up(Point::new(111, BRIGHTNESS - 40)))
            .is_none());
    }

    /// Reset's row and the middle of its hold button.
    const RESET_ROW: i32 = 261;
    const HOLD_Y: i32 = 333;

    /// The reset confirmation of a YubiKey without a PIN.
    fn reset_screen() -> Menu {
        let mut menu = Menu::default();
        tap(&mut menu, 240);
        assert!(matches!(
            tap(&mut menu, YUBIKEY),
            Some(Command::Yubikey(Job::Status))
        ));
        assert_eq!(menu.title(), Some("BUSY"));
        let mut client = bridge_core::ctap2::Client::new(
            fake_yubikey::Fake::new(),
            crate::yubikey::tests::Count(0),
        );
        menu.finish(crate::yubikey::run(Job::Status, &mut client));
        settle(&mut menu);
        assert_eq!(menu.title(), Some("YUBIKEY"));
        tap(&mut menu, RESET_ROW);
        assert_eq!(menu.title(), Some("RESET"));
        menu
    }

    #[test]
    fn a_reset_must_be_held_for_three_seconds() {
        let ms = Duration::from_millis;
        let mut menu = reset_screen();
        // A tap does nothing.
        assert!(tap(&mut menu, HOLD_Y).is_none());
        assert!(menu.tick(ms(5000)).is_none());
        // Nor does letting go early, twice.
        for start in [10_000, 20_000] {
            menu.touch(Touch::Down(Point::new(111, HOLD_Y)));
            assert!(menu.tick(ms(start)).is_none());
            assert!(menu.tick(ms(start + 2999)).is_none());
            menu.touch(Touch::Up(Point::new(111, HOLD_Y)));
        }
        // Nor does a contact that was lost.
        menu.touch(Touch::Down(Point::new(111, HOLD_Y)));
        assert!(menu.tick(ms(30_000)).is_none());
        menu.cancel_contact();
        assert!(menu.tick(ms(40_000)).is_none());
        menu.touch(Touch::Down(Point::new(111, HOLD_Y)));
        assert!(menu.tick(ms(50_000)).is_none());
        assert!(matches!(
            menu.tick(ms(53_000)),
            Some(Command::Yubikey(Job::Reset))
        ));
        assert_eq!(menu.title(), Some("BUSY"));
        assert!(menu.tick(ms(60_000)).is_none());
    }

    /// The forget confirmation, scrolled to from the bottom of the device
    /// screen.
    fn forget_screen() -> Menu {
        let mut menu = open();
        menu.set_info(Info {
            paired: true,
            ..Info::default()
        });
        menu.touch(Touch::Down(Point::new(111, DEV_MODE)));
        menu.touch(Touch::Up(Point::new(111, SCREEN_OFF)));
        tap(&mut menu, FORGET_ROW);
        assert_eq!(menu.title(), Some("FORGET"));
        menu
    }

    /// The bottom row, once scrolled to the end.
    const FORGET_ROW: i32 = 393;

    #[test]
    fn forgetting_must_be_held_for_three_seconds() {
        let ms = Duration::from_millis;
        let mut menu = forget_screen();
        assert!(tap(&mut menu, HOLD_Y).is_none());
        menu.touch(Touch::Down(Point::new(111, HOLD_Y)));
        assert!(menu.tick(ms(10_000)).is_none());
        assert!(menu.tick(ms(12_999)).is_none());
        menu.touch(Touch::Up(Point::new(111, HOLD_Y)));
        menu.touch(Touch::Down(Point::new(111, HOLD_Y)));
        assert!(menu.tick(ms(20_000)).is_none());
        assert!(matches!(
            menu.tick(ms(23_000)),
            Some(Command::ForgetPairing)
        ));
        assert_eq!(menu.title(), Some("DEVICE"));
        assert!(menu.tick(ms(30_000)).is_none());
    }

    #[test]
    fn forgetting_can_be_cancelled_and_needs_a_pairing() {
        let mut menu = forget_screen();
        // The cancel button sits where the other confirmations have it.
        assert!(tap(&mut menu, CANCEL_Y).is_none());
        assert_eq!(menu.title(), Some("DEVICE"));
        let unpaired = open();
        assert_eq!(values(&unpaired).len(), 8);
    }

    #[test]
    fn a_new_screen_ignores_a_finger_that_lands_at_once() {
        let ms = Duration::from_millis;
        let mut menu = Menu::default();
        let press = |menu: &mut Menu, y| {
            menu.touch(Touch::Down(Point::new(111, y)));
            menu.touch(Touch::Up(Point::new(111, y)))
        };
        press(&mut menu, 240);
        // Before the first pass, and just short of the settle time.
        press(&mut menu, DEVICE);
        menu.tick(ms(1000));
        menu.tick(ms(1299));
        press(&mut menu, DEVICE);
        assert_eq!(menu.title(), Some("MENU"));
        menu.tick(ms(1300));
        press(&mut menu, DEVICE);
        assert_eq!(menu.title(), Some("DEVICE"));
    }

    #[test]
    fn a_dark_screen_drops_the_yubikey_screens() {
        let mut menu = reset_screen();
        menu.lock();
        assert_eq!(menu.title(), Some("MENU"));
    }

    fn logged(count: usize) -> Log {
        let mut log = Log::default();
        for i in 0..count {
            let site = Name::Domain(format!("site{i}.io"));
            let event = Event::new(Operation::SignIn, site, Ended::Succeeded);
            log.record(event, Duration::from_secs(i as u64));
        }
        log
    }

    fn activity(menu: &Menu) -> Vec<(String, String, String)> {
        match menu.pages.top() {
            Some(Page::Activity(list)) => list
                .rows
                .iter()
                .map(|r| {
                    let note = r.note.as_ref().map_or("", |(note, _)| note);
                    (r.label.clone(), r.value.clone(), note.into())
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn activity_lists_the_newest_first_with_its_age() {
        let mut menu = Menu::default();
        tap(&mut menu, 240);
        tap(&mut menu, ACTIVITY);
        assert_eq!(menu.title(), Some("ACTIVITY"));
        let log = logged(2);
        menu.set_activity(&log, Duration::from_secs(121));
        let row = |site: &str, when: &str| (site.into(), when.into(), "SUCCEEDED".into());
        assert_eq!(
            activity(&menu),
            [
                row("SITE1.IO", "SIGN IN\n2M AGO"),
                row("SITE0.IO", "SIGN IN\n2M AGO")
            ]
        );
        menu.set_activity(&Log::default(), Duration::ZERO);
        assert_eq!(activity(&menu), []);
        // A tap does nothing; back goes back.
        assert!(tap(&mut menu, DEVICE).is_none());
        assert_eq!(menu.title(), Some("ACTIVITY"));
        tap(&mut menu, BACK_Y);
        assert_eq!(menu.title(), Some("MENU"));
    }

    #[test]
    fn activity_says_that_nothing_is_recorded_with_approval_off() {
        let mut menu = Menu::default();
        menu.set_info(Info {
            settings: Settings::default().toggle_approval(),
            ..Info::default()
        });
        tap(&mut menu, 240);
        tap(&mut menu, ACTIVITY);
        menu.set_activity(&Log::default(), Duration::ZERO);
        assert_eq!(activity(&menu)[0].0, "NOT RECORDING");
    }

    #[test]
    fn a_site_is_one_line_that_keeps_its_end() {
        let short = |id: &str| short_site(&Name::Domain(id.into()));
        assert_eq!(short("webauthn.io"), "WEBAUTHN.IO");
        assert_eq!(short("abcdefghijklm.io"), "ABCDEFGHIJKLM.IO");
        assert_eq!(short("google.com.evil.example"), "..M.EVIL.EXAMPLE");
        assert_eq!(short("a b\u{e9}"), "A?B?");
        assert_eq!(short_site(&Name::Hash([0xab, 1, 2, 3])), "U2F AB010203");
        assert_eq!(short_site(&Name::Key), "YUBIKEY");
    }
}
