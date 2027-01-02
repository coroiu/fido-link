//! The YubiKey screens of the menu, after `Menu.dc.html` and `Pin.dc.html` in
//! `.planning/design/project/`. They ask for a [`Job`] and show what came of
//! it. No PIN or PIN-derived secret is kept once the job that needs it has been
//! handed out.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::ctap2::{CredentialId, MIN_PIN_CODE_POINTS};
use embedded_graphics::geometry::Point;

use crate::menu::{centred, BACK, LIST_HEIGHT, LIST_TOP};
use crate::oath::{Account, Entry, Value};
use crate::scene::{Frame, Ink};
use crate::ui::{List, Row, TouchButton, ICON_COLUMNS};
use crate::yubikey::{Failure, Job, KeyStatus, Outcome, Passkey, PinEntry};

/// Characters that fit a list row and a full line.
const ROW_TEXT: usize = 17;
const LINE_TEXT: usize = 18;
/// Passkey rows: a site, and beside its icon the user.
const PASSKEY_ROW_HEIGHT: i32 = 25;

/// The buttons of a destructive confirmation.
pub(crate) const HOLD: TouchButton = TouchButton::new(4, 100, 66, 22, Ink::Bad, Ink::Bg);
pub(crate) const CANCEL: TouchButton = TouchButton::new(4, 128, 66, 22, Ink::Dark, Ink::Text);
/// The whole strip below the keypad.
const PAD_CANCEL: TouchButton = TouchButton::new(2, 144, 70, 16, Ink::Bg, Ink::Metal);

/// What a job was started for.
#[derive(Debug)]
pub(crate) enum Intent {
    Status,
    SetPin,
    ChangePin,
    List,
    Delete(Box<CredentialId>),
    Reset,
    Codes,
    Code(Box<Account>),
}

#[derive(Debug)]
pub(crate) enum Stage {
    /// The PIN that opens the passkeys, for listing or deleting.
    Unlock(Intent),
    Current,
    /// The OATH applet's password, for what was asked of it.
    Password(Intent),
    New {
        current: Option<Box<PinEntry>>,
    },
    Repeat {
        current: Option<Box<PinEntry>>,
        new: Box<PinEntry>,
    },
}

/// What the top of the pad says about the last attempt.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Banner {
    None,
    Wrong(Option<u64>),
    NoMatch,
    WrongPassword,
}

#[derive(Debug)]
pub(crate) struct PinPad {
    stage: Stage,
    entry: Box<PinEntry>,
    banner: Banner,
    /// Fewest digits of a new PIN.
    new_min: usize,
}

impl PinPad {
    fn new(stage: Stage, new_min: usize) -> Self {
        Self {
            stage,
            entry: Box::default(),
            banner: Banner::None,
            new_min,
        }
    }

    /// Digits needed before `OK` works. A PIN already set may be shorter than
    /// a new one has to be.
    fn needed(&self) -> usize {
        match self.stage {
            Stage::Unlock(_) | Stage::Current => MIN_PIN_CODE_POINTS,
            // Yubico names no minimum.
            Stage::Password(_) => 1,
            Stage::New { .. } | Stage::Repeat { .. } => self.new_min,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Message {
    ink: Ink,
    lines: Vec<String>,
}

impl Message {
    fn new(ink: Ink, lines: &[&str]) -> Self {
        Self {
            ink,
            lines: lines.iter().map(|l| l.to_string()).collect(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum KeyPage {
    Busy {
        intent: Intent,
        touch: bool,
    },
    Home(List),
    Info,
    Pin(PinPad),
    Passkeys(List),
    Delete(usize),
    Reset,
    /// The OATH accounts.
    Codes(List),
    Message(Message),
}

/// What has been read from the YubiKey in the port.
#[derive(Debug, Default)]
pub(crate) struct KeyData {
    status: Option<KeyStatus>,
    passkeys: Vec<Passkey>,
    listed: bool,
    codes: Vec<Account>,
    /// One for each of `codes`.
    shown: Vec<Shown>,
}

/// What an account's row says.
#[derive(Debug)]
enum Shown {
    /// Wiped with the entry, at the latest when it stops being valid.
    Code {
        entry: Entry,
        until: Duration,
    },
    Expired,
    Touch,
    Hotp,
}

impl Shown {
    fn new(entry: Entry, now: Duration) -> Self {
        match &entry.value {
            Value::Code(code) => {
                // Whole seconds of the wall clock: up to one less is left.
                let left = code.valid_for.saturating_sub(Duration::from_secs(1));
                Shown::Code {
                    until: now + left,
                    entry,
                }
            }
            Value::Touch => Shown::Touch,
            Value::Hotp => Shown::Hotp,
        }
    }

    fn note(&self, now: Duration) -> (String, Ink) {
        match self {
            Shown::Code { entry, until } => {
                let Value::Code(code) = &entry.value else {
                    return (String::new(), Ink::Gold);
                };
                let digits = code.digits();
                let (first, last) = digits.split_at(digits.len() / 2);
                let left = until.saturating_sub(now).as_millis().div_ceil(1000);
                (format!("{first} {last} {left}S"), Ink::Gold)
            }
            Shown::Expired => (String::from("EXPIRED: TAP"), Ink::Metal),
            Shown::Touch => (String::from("TAP AND TOUCH"), Ink::Request),
            Shown::Hotp => (String::from("HOTP: NOT SHOWN"), Ink::Metal),
        }
    }
}

/// Where a touch or an outcome leads.
pub(crate) enum Nav {
    Stay,
    Push(KeyPage),
    /// In place of the top screen.
    Replace(KeyPage),
    Back,
    /// Shows the busy screen over the current one and asks for the job.
    Run(Intent, Job),
}

/// The three keys of a row, `DEL` and `OK` in the last.
const KEYS: [&str; 12] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "DEL", "0", "OK",
];

fn key_button(index: usize, fill: Ink, ink: Ink) -> TouchButton {
    let (column, row) = (index as i32 % 3, index as i32 / 3);
    TouchButton::new(2 + column * 24, 46 + row * 24, 22, 22, fill, ink)
}

impl KeyPage {
    pub(crate) fn title(&self) -> &'static str {
        match self {
            KeyPage::Busy { touch: true, .. } => "TOUCH",
            KeyPage::Busy { .. } => "BUSY",
            KeyPage::Home(_) => "YUBIKEY",
            KeyPage::Info => "INFO",
            KeyPage::Pin(PinPad {
                stage: Stage::Password(_),
                ..
            }) => "PASSWORD",
            KeyPage::Pin(_) => "PIN",
            KeyPage::Passkeys(_) => "PASSKEYS",
            KeyPage::Delete(_) => "DELETE",
            KeyPage::Reset => "RESET",
            KeyPage::Codes(_) => "CODES",
            KeyPage::Message(_) => "RESULT",
        }
    }

    pub(crate) fn list_mut(&mut self) -> Option<&mut List> {
        match self {
            KeyPage::Home(list) | KeyPage::Passkeys(list) | KeyPage::Codes(list) => Some(list),
            _ => None,
        }
    }

    /// Screens with their own buttons, instead of the title and back bars.
    fn bare(&self) -> bool {
        matches!(
            self,
            KeyPage::Busy { .. } | KeyPage::Pin(_) | KeyPage::Delete(_) | KeyPage::Reset
        )
    }

    pub(crate) fn tap(&mut self, at: Point, data: &KeyData) -> Nav {
        match self {
            KeyPage::Busy { .. } => Nav::Stay,
            KeyPage::Delete(_) | KeyPage::Reset => {
                if CANCEL.hit(at) {
                    Nav::Back
                } else {
                    // The other button has to be held: see `held`.
                    Nav::Stay
                }
            }
            KeyPage::Pin(pad) => pad.tap(at),
            _ if BACK.hit(at) => Nav::Back,
            KeyPage::Info | KeyPage::Message(_) => Nav::Stay,
            KeyPage::Home(list) => match (list.hit(at), &data.status) {
                (Some(row), Some(status)) => data.choose(row, status),
                _ => Nav::Stay,
            },
            KeyPage::Passkeys(list) => match list.hit(at) {
                Some(index) if index < data.passkeys.len() => Nav::Push(KeyPage::Delete(index)),
                _ => Nav::Stay,
            },
            KeyPage::Codes(list) => list.hit(at).map_or(Nav::Stay, |row| data.ask_code(row)),
        }
    }

    /// The confirmation button has been held long enough.
    pub(crate) fn held(&self, data: &KeyData) -> Nav {
        match self {
            KeyPage::Reset => Nav::Run(Intent::Reset, Job::Reset),
            KeyPage::Delete(index) => match data.passkeys.get(*index) {
                Some(passkey) => {
                    let stage = Stage::Unlock(Intent::Delete(passkey.id.clone()));
                    Nav::Replace(KeyPage::Pin(PinPad::new(stage, data.min_pin())))
                }
                None => Nav::Back,
            },
            _ => Nav::Stay,
        }
    }

    /// `progress` is how much of the hold has been done, in percent.
    pub(crate) fn draw(
        &self,
        frame: &mut Frame,
        data: &KeyData,
        pressed: Option<Point>,
        progress: u8,
    ) {
        match self {
            KeyPage::Busy { intent, touch } => draw_busy(frame, intent, *touch),
            KeyPage::Home(list) => list.draw(frame, pressed),
            KeyPage::Codes(list) => {
                if list.rows.is_empty() {
                    centred(frame, "NONE SAVED", 70, Ink::Metal, 1);
                }
                list.draw(frame, pressed);
            }
            KeyPage::Passkeys(list) => {
                if list.rows.is_empty() {
                    centred(frame, "NONE SAVED", 70, Ink::Metal, 1);
                }
                list.draw(frame, pressed);
            }
            KeyPage::Info => data.draw_info(frame),
            KeyPage::Pin(pad) => pad.draw(frame, pressed),
            KeyPage::Delete(index) => {
                centred(frame, "DELETE", 4, Ink::Bad, 2);
                centred(frame, "PASSKEY", 16, Ink::Bad, 2);
                if let Some(passkey) = data.passkeys.get(*index) {
                    for (line, y) in delete_site(&passkey.site).iter().zip([32, 39]) {
                        centred(frame, line, y, Ink::Text, 1);
                    }
                    for (line, y) in wrapped(&passkey.user).iter().zip([50, 57]) {
                        centred(frame, line, y, Ink::Gold, 1);
                    }
                }
                centred(frame, "ITS SIGN-IN", 70, Ink::Text, 1);
                centred(frame, "STOPS WORKING", 77, Ink::Text, 1);
                centred(frame, "NO UNDO", 88, Ink::Bad, 1);
                draw_confirm(frame, pressed, progress);
            }
            KeyPage::Reset => {
                centred(frame, "ERASE ALL", 6, Ink::Bad, 2);
                centred(frame, "PASSKEYS", 20, Ink::Bad, 2);
                centred(frame, "AND THE PIN", 34, Ink::Bad, 1);
                for (line, y) in [
                    ("EVERY SIGN-IN", 50),
                    ("AND 2ND FACTOR", 58),
                    ("WITH THIS KEY", 66),
                    ("STOPS WORKING", 74),
                ] {
                    centred(frame, line, y, Ink::Text, 1);
                }
                centred(frame, "NO UNDO", 88, Ink::Bad, 1);
                draw_confirm(frame, pressed, progress);
            }
            KeyPage::Message(message) => {
                for (line, y) in message.lines.iter().zip((40..).step_by(10)) {
                    centred(frame, line, y, message.ink, 1);
                }
            }
        }
        if !self.bare() {
            frame.rect(0, 0, 74, 16, Ink::Ground);
            let title = match self {
                KeyPage::Message(_) => "YUBIKEY",
                page => page.title(),
            };
            centred(frame, title, 6, Ink::Gold, 1);
            BACK.draw(frame, "< BACK", pressed);
        }
    }
}

/// What a touch on the YubiKey will do, in large letters.
fn touch_lines(intent: &Intent) -> [(&'static str, i32, Ink, i32); 2] {
    match intent {
        Intent::Reset => [
            ("TOUCH TO", 52, Ink::Gold, 2),
            ("ERASE ALL", 68, Ink::Bad, 2),
        ],
        _ => [("TOUCH", 50, Ink::Gold, 3), ("YOUR KEY", 70, Ink::Gold, 2)],
    }
}

fn draw_busy(frame: &mut Frame, intent: &Intent, touch: bool) {
    if touch {
        for (line, y, ink, size) in touch_lines(intent) {
            centred(frame, line, y, ink, size);
        }
    } else {
        let what = match intent {
            Intent::Status => ["READING", "YUBIKEY"],
            Intent::SetPin => ["SETTING", "PIN"],
            Intent::ChangePin => ["CHANGING", "PIN"],
            Intent::List => ["READING", "PASSKEYS"],
            Intent::Delete(_) => ["DELETING", "PASSKEY"],
            Intent::Reset => ["RESETTING", "YUBIKEY"],
            Intent::Codes => ["READING", "CODES"],
            Intent::Code(_) => ["READING", "CODE"],
        };
        for (line, y) in what.into_iter().zip([56, 70]) {
            centred(frame, line, y, Ink::Request, 2);
        }
    }
    centred(frame, "KEEP KEY IN", 120, Ink::Text, 1);
    centred(frame, "SIDE BUTTON", 142, Ink::Metal, 1);
    centred(frame, "CANCELS", 149, Ink::Metal, 1);
}

pub(crate) fn draw_confirm(frame: &mut Frame, pressed: Option<Point>, progress: u8) {
    // Held is shown by the bar, not by lighting the whole button.
    HOLD.draw(frame, "HOLD 3 SEC", None);
    let width = 66 * i32::from(progress.min(100)) / 100;
    frame.rect(HOLD.area.top_left.x, 118, width, 4, Ink::Flash);
    CANCEL.draw(frame, "CANCEL", pressed);
}

impl PinPad {
    fn tap(&mut self, at: Point) -> Nav {
        if PAD_CANCEL.hit(at) {
            return Nav::Back;
        }
        let Some(index) = (0..KEYS.len()).find(|&i| key_button(i, Ink::Bg, Ink::Bg).hit(at)) else {
            return Nav::Stay;
        };
        match KEYS[index] {
            "DEL" => self.entry.pop(),
            "OK" if self.entry.len() >= self.needed() => return self.submit(),
            "OK" => {}
            digit => digit.bytes().for_each(|d| self.entry.push(d)),
        }
        Nav::Stay
    }

    fn submit(&mut self) -> Nav {
        let entry = core::mem::take(&mut self.entry);
        let min = self.new_min;
        match core::mem::replace(&mut self.stage, Stage::Current) {
            Stage::Unlock(Intent::Delete(id)) => {
                let job = Job::Delete {
                    pin: entry,
                    id: id.clone(),
                };
                Nav::Run(Intent::Delete(id), job)
            }
            Stage::Unlock(_) => Nav::Run(Intent::List, Job::List { pin: entry }),
            Stage::Password(Intent::Code(account)) => {
                let job = Job::Code {
                    account: account.clone(),
                    password: Some(entry),
                };
                Nav::Run(Intent::Code(account), job)
            }
            Stage::Password(_) => {
                let job = Job::Codes {
                    password: Some(entry),
                };
                Nav::Run(Intent::Codes, job)
            }
            Stage::Current => {
                let stage = Stage::New {
                    current: Some(entry),
                };
                Nav::Replace(KeyPage::Pin(PinPad::new(stage, min)))
            }
            Stage::New { current } => {
                let stage = Stage::Repeat {
                    current,
                    new: entry,
                };
                Nav::Replace(KeyPage::Pin(PinPad::new(stage, min)))
            }
            Stage::Repeat { current, new } if new.matches(&entry) => match current {
                Some(current) => Nav::Run(Intent::ChangePin, Job::ChangePin { current, new }),
                None => Nav::Run(Intent::SetPin, Job::SetPin { new }),
            },
            Stage::Repeat { current, .. } => {
                let mut pad = PinPad::new(Stage::New { current }, min);
                pad.banner = Banner::NoMatch;
                Nav::Replace(KeyPage::Pin(pad))
            }
        }
    }

    fn draw(&self, frame: &mut Frame, pressed: Option<Point>) {
        let (title, subtitle) = match &self.stage {
            Stage::Unlock(Intent::Delete(_)) => ("ENTER PIN", "TO DELETE"),
            Stage::Unlock(_) => ("ENTER PIN", "YUBIKEY"),
            Stage::Current => ("OLD PIN", "CURRENT ONE"),
            Stage::New { .. } => ("NEW PIN", "DIGITS ONLY"),
            Stage::Repeat { .. } => ("REPEAT", "NEW PIN"),
            Stage::Password(_) => ("PASSWORD", "DIGITS ONLY"),
        };
        match self.banner {
            Banner::None => {
                centred(frame, title, 5, Ink::Gold, 2);
                centred(frame, subtitle, 19, Ink::Text, 1);
            }
            Banner::Wrong(left) => {
                centred(frame, "WRONG PIN", 5, Ink::Bad, 2);
                let left = left.map_or_else(|| subtitle.to_string(), tries_left);
                centred(frame, &left, 19, Ink::Bad, 1);
            }
            Banner::WrongPassword => {
                centred(frame, "WRONG", 5, Ink::Bad, 2);
                centred(frame, "PASSWORD", 19, Ink::Bad, 1);
            }
            Banner::NoMatch => {
                centred(frame, "NO MATCH", 5, Ink::Bad, 2);
                centred(frame, "NEW PIN AGAIN", 19, Ink::Bad, 1);
            }
        }
        let shown = self.entry.len().min(12) as i32;
        for i in 0..shown {
            frame.rect(37 - shown * 3 + i * 6 + 1, 33, 4, 4, Ink::Request);
        }
        frame.rect(13, 40, 48, 1, Ink::Dark);
        let ready = self.entry.len() >= self.needed();
        for (i, label) in KEYS.into_iter().enumerate() {
            let (fill, ink) = match label {
                "OK" if ready => (Ink::Ok, Ink::Bg),
                "OK" => (Ink::Ground, Ink::Text),
                _ => (Ink::Dark, Ink::Text),
            };
            let button = key_button(i, fill, ink);
            button.draw(frame, "", pressed);
            let zoom = if label.len() > 1 { 1 } else { 2 };
            let width = (label.len() as i32 * 4 - 1) * zoom;
            let Point { x, y } = button.area.top_left;
            let dy = if label.len() > 1 { 9 } else { 6 };
            frame.text_at(label, x + 11 - width / 2, y + dy, ink, zoom);
        }
        PAD_CANCEL.draw(frame, "CANCEL", None);
    }
}

fn tries_left(left: u64) -> String {
    let word = if left == 1 { "TRY" } else { "TRIES" };
    format!("{left} {word} LEFT")
}

/// Upper case, with `?` for what the font has no glyph for.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| c.to_ascii_uppercase())
        .map(|c| match c {
            'A'..='Z' | '0'..='9' | ' ' | '-' | '.' | '_' | '@' | ':' | '/' | '+' => c,
            _ => '?',
        })
        .collect()
}

/// At most two lines; the second ends in dots if there is more.
fn wrapped(text: &str) -> Vec<String> {
    let chars: Vec<char> = plain(text).chars().collect();
    let mut lines: Vec<String> = chars
        .chunks(LINE_TEXT)
        .take(2)
        .map(|c| c.iter().collect())
        .collect();
    if chars.len() > 2 * LINE_TEXT {
        if let Some(last) = lines.last_mut() {
            last.truncate(LINE_TEXT - 2);
            last.push_str("..");
        }
    }
    lines
}

/// A site in `room` characters. Of one too long, the end is kept, as on the
/// prompt: that is where the domain is.
fn site_end(site: &str, room: usize) -> String {
    let mut text = plain(site);
    if text.len() > room {
        // All ASCII, so any index is a character boundary.
        text.replace_range(..text.len() - room + 3, "...");
    }
    text
}

/// The site on the delete screen, as up to two lines.
fn delete_site(site: &str) -> Vec<String> {
    wrapped(&site_end(site, 2 * LINE_TEXT))
}

/// A name as up to two lines beside a row's icon.
fn beside_icon(text: &str) -> String {
    let mut text = plain(text);
    if text.len() > 2 * ICON_COLUMNS {
        text.truncate(2 * ICON_COLUMNS - 2);
        text.push_str("..");
    }
    if text.len() > ICON_COLUMNS {
        text.insert(ICON_COLUMNS, '\n');
    }
    text
}

fn shortened(text: &str) -> String {
    let mut text = plain(text);
    if text.len() > ROW_TEXT {
        text.truncate(ROW_TEXT - 2);
        text.push_str("..");
    }
    text
}

impl KeyData {
    fn min_pin(&self) -> usize {
        self.status.map_or(MIN_PIN_CODE_POINTS, |s| {
            usize::try_from(s.info.min_pin_length)
                .map_or(MIN_PIN_CODE_POINTS, |n| n.clamp(MIN_PIN_CODE_POINTS, 63))
        })
    }

    fn home_rows(&self) -> Vec<Row> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        let pin = match (status.info.client_pin, status.retries) {
            (None, _) => String::from("UNSUPPORTED"),
            (Some(false), _) => String::from("NOT SET"),
            _ if status.blocked() => String::from("BLOCKED"),
            (_, Some(r)) => {
                let word = if r.retries == 1 { "TRY" } else { "TRIES" };
                format!("{} {word}", r.retries)
            }
            (_, None) => String::new(),
        };
        let passkeys = if !status.manages_passkeys() {
            String::from("UNSUPPORTED")
        } else if !status.pin_set() {
            String::from("NEEDS A PIN")
        } else if status.blocked() {
            String::from("BLOCKED")
        } else if self.listed {
            format!("{} SAVED", self.passkeys.len())
        } else {
            String::from("ASKS PIN")
        };
        let set = if status.pin_set() {
            "CHANGE PIN"
        } else {
            "SET PIN"
        };
        let mut reset = Row::new("RESET", "ERASES ALL");
        reset.ink = Ink::Bad;
        Vec::from([
            Row::new(set, pin),
            Row::new("PASSKEYS", passkeys),
            Row::new("INFO", ""),
            reset,
        ])
    }

    fn home(&self) -> KeyPage {
        KeyPage::Home(List::new(LIST_TOP, LIST_HEIGHT, self.home_rows()))
    }

    fn passkey_rows(&self) -> Vec<Row> {
        self.passkeys
            .iter()
            .map(|p| {
                let mut row = Row::new(site_end(&p.site, ROW_TEXT), beside_icon(&p.user));
                row.icon = Some(p.icon);
                row
            })
            .collect()
    }

    fn code_rows(&self, now: Duration) -> Vec<Row> {
        self.codes
            .iter()
            .zip(&self.shown)
            .map(|(account, shown)| {
                let (issuer, name) = account.labels();
                let mut row = if issuer.is_empty() {
                    Row::new(shortened(&name), "")
                } else {
                    Row::new(shortened(&issuer), shortened(&name))
                };
                row.note = Some(shown.note(now));
                row
            })
            .collect()
    }

    /// An account was tapped: one without a code to read asks for it.
    fn ask_code(&self, row: usize) -> Nav {
        match (self.codes.get(row), self.shown.get(row)) {
            (Some(account), Some(Shown::Touch | Shown::Expired)) => {
                let account = Box::new(account.clone());
                let job = Job::Code {
                    account: account.clone(),
                    password: None,
                };
                Nav::Run(Intent::Code(account), job)
            }
            _ => Nav::Stay,
        }
    }

    /// Drops the codes that are no longer valid and brings an open list up to
    /// date.
    pub(crate) fn tick(&mut self, page: &mut KeyPage, now: Duration) {
        for shown in &mut self.shown {
            if matches!(shown, Shown::Code { until, .. } if now >= *until) {
                *shown = Shown::Expired;
            }
        }
        if let KeyPage::Codes(list) = page {
            list.rows = self.code_rows(now);
        }
    }

    /// The rows of the OATH accounts, for tests.
    pub(crate) fn code_lines(&self, now: Duration) -> Vec<String> {
        self.code_rows(now)
            .into_iter()
            .map(|row| {
                let note = row.note.map(|(text, _)| text).unwrap_or_default();
                format!("{}|{}|{note}", row.label, row.value)
            })
            .collect()
    }

    /// A row of the YubiKey screen was tapped.
    fn choose(&self, row: usize, status: &KeyStatus) -> Nav {
        let message = |lines: &[&str]| Nav::Push(KeyPage::Message(Message::new(Ink::Text, lines)));
        let blocked = || message(&["PIN BLOCKED", "", "ONLY A RESET", "HELPS"]);
        let pad = |stage, min| Nav::Push(KeyPage::Pin(PinPad::new(stage, min)));
        match row {
            0 if status.info.client_pin.is_none() => message(&["NOT SUPPORTED"]),
            0 if status.blocked() => blocked(),
            0 if status.pin_set() => pad(Stage::Current, self.min_pin()),
            0 => pad(Stage::New { current: None }, self.min_pin()),
            1 if !status.manages_passkeys() => message(&["NOT SUPPORTED"]),
            1 if !status.pin_set() => message(&["SET A PIN", "FIRST"]),
            1 if status.blocked() => blocked(),
            1 => pad(Stage::Unlock(Intent::List), self.min_pin()),
            2 => Nav::Push(KeyPage::Info),
            3 => Nav::Push(KeyPage::Reset),
            _ => Nav::Stay,
        }
    }

    fn draw_info(&self, frame: &mut Frame) {
        let Some(status) = &self.status else {
            return;
        };
        let info = &status.info;
        let firmware = info.firmware_version.map_or_else(
            || String::from("?"),
            |v| format!("{}.{}.{}", (v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF),
        );
        let fido = if info.versions.fido_2_1 {
            "2.1"
        } else if info.versions.fido_2_1_pre {
            "2.1 PRE"
        } else if info.versions.fido_2_0 {
            "2.0"
        } else {
            "U2F"
        };
        let pin = if status.pin_set() { "SET" } else { "NOT SET" };
        let mut rows = Vec::from([
            ("FIRMWARE", firmware),
            ("FIDO", String::from(fido)),
            ("PIN", String::from(pin)),
            ("MIN PIN LENGTH", info.min_pin_length.to_string()),
        ]);
        if let Some(free) = info.remaining_discoverable_credentials {
            rows.push(("FREE SLOTS", free.to_string()));
        }
        for ((name, value), y) in rows.iter().zip((19..).step_by(18)) {
            frame.text_at(name, 4, y, Ink::Metal, 1);
            frame.text_at(value, 4, y + 7, Ink::Text, 1);
        }
        let model: String = info.aaguid[..4]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        frame.text_at("AAGUID", 4, 113, Ink::Metal, 1);
        frame.text_at(&model, 4, 120, Ink::Text, 1);
    }

    /// The top of the stack below the busy screen, whose job ended with
    /// `outcome`. Returns the screens to push and whether to drop the YubiKey
    /// screens first.
    pub(crate) fn finish(
        &mut self,
        intent: Intent,
        outcome: Outcome,
        now: Duration,
    ) -> (bool, Option<KeyPage>, Option<KeyPage>) {
        let done = |lines: &[&str]| Some(KeyPage::Message(Message::new(Ink::Ok, lines)));
        match outcome {
            Outcome::Status(status) => {
                self.status = Some(status);
                (false, Some(self.home()), None)
            }
            Outcome::PinChanged(status) => {
                self.status = status;
                let text = match intent {
                    Intent::SetPin => "PIN SET",
                    _ => "PIN CHANGED",
                };
                // Without a fresh status the screen would be stale.
                (status.is_none(), None, done(&[text]))
            }
            Outcome::Listed(passkeys) => {
                self.passkeys = passkeys;
                self.listed = true;
                let list = List::new(LIST_TOP, LIST_HEIGHT, self.passkey_rows())
                    .with_row_height(PASSKEY_ROW_HEIGHT);
                (false, Some(KeyPage::Passkeys(list)), None)
            }
            Outcome::Deleted(passkeys) => {
                let stale = passkeys.is_none();
                self.listed = !stale;
                self.passkeys = passkeys.unwrap_or_default();
                (stale, None, done(&["PASSKEY", "DELETED"]))
            }
            Outcome::Reset(status) => {
                *self = KeyData {
                    status,
                    ..KeyData::default()
                };
                (status.is_none(), None, done(&["YUBIKEY RESET"]))
            }
            Outcome::Codes(entries) => {
                self.codes = entries.iter().map(|e| e.account.clone()).collect();
                self.shown = entries.into_iter().map(|e| Shown::new(e, now)).collect();
                let list = List::tall(LIST_TOP, LIST_HEIGHT, self.code_rows(now));
                (false, Some(KeyPage::Codes(list)), None)
            }
            Outcome::Code(entry) => {
                let row = self.codes.iter().position(|a| *a == entry.account);
                if let Some(slot) = row.and_then(|row| self.shown.get_mut(row)) {
                    *slot = Shown::new(entry, now);
                }
                (false, None, None)
            }
            Outcome::Failed(failure) => self.failed(intent, failure),
        }
    }

    fn failed(
        &mut self,
        intent: Intent,
        failure: Failure,
    ) -> (bool, Option<KeyPage>, Option<KeyPage>) {
        if matches!(failure, Failure::PasswordNeeded | Failure::WrongPassword) {
            let mut pad = PinPad::new(Stage::Password(intent), MIN_PIN_CODE_POINTS);
            if failure == Failure::WrongPassword {
                pad.banner = Banner::WrongPassword;
            }
            return (false, None, Some(KeyPage::Pin(pad)));
        }
        if let Failure::WrongPin(left) = failure {
            if let Some(retries) = self.status.as_mut().and_then(|s| s.retries.as_mut()) {
                retries.retries = left.unwrap_or(retries.retries);
            }
            if left != Some(0) {
                let stage = match intent {
                    Intent::ChangePin => Stage::Current,
                    intent => Stage::Unlock(intent),
                };
                let mut pad = PinPad::new(stage, self.min_pin());
                pad.banner = Banner::Wrong(left);
                return (false, None, Some(KeyPage::Pin(pad)));
            }
        }
        if matches!(failure, Failure::PinBlocked | Failure::WrongPin(Some(0))) {
            if let Some(retries) = self.status.as_mut().and_then(|s| s.retries.as_mut()) {
                retries.retries = 0;
            }
        }
        // The change may have happened: everything has to be read again.
        let stale = matches!(
            failure,
            Failure::NoAnswer { unknown: true }
                | Failure::Removed { unknown: true }
                | Failure::Cancelled { unknown: true }
        );
        let lines: &[&str] = match failure {
            _ if stale => &[
                "RESULT UNKNOWN",
                "",
                "IT MAY HAVE",
                "HAPPENED.",
                "CHECK BEFORE",
                "TRYING AGAIN",
            ],
            Failure::WrongPin(_) | Failure::PinBlocked => {
                &["PIN BLOCKED", "", "ONLY A RESET", "HELPS"]
            }
            Failure::PinRefused => &["PIN REFUSED", "", "TRY A LONGER", "OR LESS SIMPLE", "ONE"],
            Failure::MustChangePin => &["CHANGE THE", "PIN FIRST"],
            Failure::NotSet => &["NO PIN SET"],
            Failure::NotTouched => &["NOT TOUCHED", "IN TIME", "", "NOTHING DONE"],
            Failure::TooLate => &["TOO LATE", "", "TRY AGAIN"],
            Failure::NoAnswer { .. } => &["NO ANSWER", "FROM YUBIKEY"],
            Failure::Removed { .. } => &["YUBIKEY", "REMOVED"],
            Failure::Cancelled { .. } => &["CANCELLED"],
            Failure::NoKey => &["NO YUBIKEY"],
            Failure::Cabled => &["UNPLUG USB", "FIRST"],
            Failure::PowerFailed => &["5V FAILED"],
            Failure::Unsupported => &["NOT SUPPORTED"],
            Failure::Refused(_) => &["YUBIKEY", "REFUSED"],
            Failure::Internal => &["FAILED"],
            Failure::NoTime => &["TIME NOT SET", "", "CODES NEED IT"],
            // Handled above.
            Failure::PasswordNeeded | Failure::WrongPassword => &["PASSWORD"],
            Failure::Card(_) => &["YUBIKEY", "REFUSED"],
        };
        let mut message = Message::new(Ink::Bad, lines);
        if let Failure::Refused(code) = failure {
            message.lines.push(format!("CODE {code:02X}"));
        }
        if let Failure::Card(status) = failure {
            message.lines.push(format!("STATUS {status:04X}"));
        }
        (stale, None, Some(KeyPage::Message(message)))
    }

    /// Brings the rows of an open list up to date.
    pub(crate) fn refresh(&self, page: &mut KeyPage) {
        match page {
            KeyPage::Home(list) => list.rows = self.home_rows(),
            KeyPage::Passkeys(list) => list.rows = self.passkey_rows(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_touch_that_resets_says_it_erases() {
        let text = touch_lines(&Intent::Reset).map(|(line, ..)| line).join(" ");
        assert_eq!(text, "TOUCH TO ERASE ALL");
        let text = touch_lines(&Intent::Status)
            .map(|(line, ..)| line)
            .join(" ");
        assert_eq!(text, "TOUCH YOUR KEY");
    }

    #[test]
    fn a_long_site_keeps_its_end_in_the_list_and_on_delete() {
        let lookalike = "github.com.evil.example";
        assert_eq!(site_end(lookalike, ROW_TEXT), "...M.EVIL.EXAMPLE");
        assert_eq!(delete_site(lookalike), ["GITHUB.COM.EVIL.EX", "AMPLE"]);

        let long = format!("{}.evil.example", "github.com.".repeat(20));
        let lines = delete_site(&long);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("..."));
        assert!(lines.concat().ends_with(".EVIL.EXAMPLE"));
        assert_eq!(site_end("github.com", ROW_TEXT), "GITHUB.COM");
    }
}
