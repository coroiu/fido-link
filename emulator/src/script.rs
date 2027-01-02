//! Headless mode: one command per line, on simulated time. The commands are
//! listed in the README.

use std::error::Error;
use std::path::Path;
use std::time::Duration;

use bridge_core::approval::Operation;
use bridge_core::companion::{Info, Request, Status as Answered, Wifi as Network};
use bridge_core::ctap2::Status;
use bridge_core::ctaphid::{
    init_request, Command, ErrorCode, Fragmenter, Packet, Report, BROADCAST_CID,
};
use embedded_graphics::geometry::Point;
use key_unit_logic::activity::Outcome as Ended;
use key_unit_logic::approval::Name;
use key_unit_logic::companion::Change;
use key_unit_logic::input::{Button, Touch};
use key_unit_logic::menu::SETTLE_TIME;

use crate::png_file;
use crate::request;
use crate::sim::{lock, Image, Sim, Wifi, HEIGHT, WIDTH};
use fake_yubikey::sha;

/// How long a touch or a step of a drag lasts.
const TOUCH_STEP: Duration = Duration::from_millis(20);
/// Long enough for the control loop to see a button go down or up.
const PRESS_MS: u64 = 100;

pub struct Script {
    sim: Sim,
    /// Where the finger is, while it is down.
    finger: Option<Point>,
    /// The page's last request ID, and the last `GetInfo` answer it got.
    id: u16,
    info: Option<Info>,
}

impl Script {
    pub fn new(mut sim: Sim) -> Self {
        sim.advance(Duration::ZERO);
        Self {
            sim,
            finger: None,
            id: 0,
            info: None,
        }
    }

    /// Runs one line. Empty lines and `#` comments do nothing.
    pub fn line(&mut self, line: &str) -> Result<(), Box<dyn Error>> {
        let line = line.trim();
        if line.starts_with('#') {
            return Ok(());
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [] => {}
            ["wait", ms] => self.sim.advance(millis(ms)?),
            ["tap", x, y] => {
                self.down(point(x, y)?)?;
                self.sim.advance(Duration::from_millis(50));
                self.up(None)?;
                // A new screen ignores a finger at first.
                self.sim.advance(SETTLE_TIME);
            }
            ["down", x, y] => self.down(point(x, y)?)?,
            ["move", x, y] => self.moved(point(x, y)?)?,
            ["up"] => self.up(None)?,
            ["up", x, y] => self.up(Some(point(x, y)?))?,
            ["drag", x1, y1, x2, y2] => self.drag(point(x1, y1)?, point(x2, y2)?, 200)?,
            ["drag", x1, y1, x2, y2, ms] => {
                self.drag(point(x1, y1)?, point(x2, y2)?, ms.parse()?)?
            }
            ["press", name] => self.press(button(name)?, PRESS_MS)?,
            ["press", name, ms] => self.press(button(name)?, ms.parse()?)?,
            ["hold", name] => self.button_level(button(name)?, true),
            ["release", name] => self.button_level(button(name)?, false),
            ["set", what, value] => self.set(what, value)?,
            ["reset"] => {
                lock(&self.sim.world).reset = true;
                self.sim.advance(Duration::ZERO);
            }
            ["shot", path] => {
                let percent = lock(&self.sim.world).backlight;
                png_file::write(Path::new(path), &self.sim.pixels, percent)?;
                println!("wrote {path}");
            }
            ["computer"] => self.computer_sends(),
            ["computer", "register", site] => self.computer_cbor(&request::registration(site)?)?,
            ["computer", "signin", site] => self.computer_cbor(&request::assertion(site, true)?)?,
            ["computer", "preflight", site] => {
                self.computer_cbor(&request::assertion(site, false)?)?
            }
            ["computer", "reset"] => self.computer_cbor(&[0x07])?,
            ["computer", "cancel"] => self.computer_message(Command::CANCEL, &[])?,
            ["companion", request @ ..] => {
                let reports = self.request(request)?;
                lock(&self.sim.world).from_page.extend(reports);
                self.sim.advance(Duration::from_millis(PRESS_MS));
            }
            ["past-dongle", request @ ..] => {
                let reports = self.request(request)?;
                lock(&self.sim.world).past_dongle.extend(reports);
                self.sim.advance(Duration::from_millis(PRESS_MS));
            }
            ["expect", "key-unit", value] => {
                let answer = lock(&self.sim.world).key_unit_sent.pop_back();
                let got = answer.map_or("nothing", |a| status_name(a.status));
                if got != *value {
                    return Err(format!("the key unit last sent {got}").into());
                }
            }
            ["touch-lost"] => {
                self.finger.take().ok_or("the finger is not down")?;
                lock(&self.sim.world).touch_lost = true;
                self.sim.advance(TOUCH_STEP);
            }
            ["expect", "companion", value] => {
                let answer = lock(&self.sim.world).to_page.pop_front();
                if let Some(info) = answer.and_then(|a| a.info) {
                    self.info = Some(info);
                }
                let got = answer.map_or("nothing", |a| status_name(a.status));
                if got != *value {
                    return Err(format!("the page got {got}").into());
                }
            }
            ["expect", "info", ..] => {
                let wanted = words[2..].join(" ");
                let got = self.info.as_ref().map_or_else(|| "none".into(), info_words);
                if !got.contains(&wanted) {
                    return Err(format!("the info is {got:?}, without {wanted:?}").into());
                }
            }
            ["expect", "question", ..] => {
                let wanted = words[2..].join(" ");
                let got = match self.sim.question() {
                    None => "none".into(),
                    Some(Change::ApprovalOn) => "approval".into(),
                    Some(Change::RangeLockOn) => "range-lock".into(),
                    Some(Change::SetWifi(wifi)) => format!("wifi {}", wifi.ssid()),
                    Some(Change::ClearWifi) => "wifi-clear".into(),
                };
                if got != wanted {
                    return Err(format!("the question is {got}, not {wanted}").into());
                }
            }
            ["expect", "wifi", "none"] => {
                if lock(&self.sim.world).network.is_some() {
                    return Err("a network is stored".into());
                }
            }
            ["expect", "wifi", name, password @ ..] => {
                let password = password.first().copied().unwrap_or_default();
                let wanted = network(name, password)?;
                if lock(&self.sim.world).network != Some(wanted) {
                    // Without what is there: it may be a password.
                    return Err("that network and password are not stored".into());
                }
            }
            ["expect", "stored", value] => {
                let count = lock(&self.sim.world).settings_stored;
                if count != value.parse()? {
                    return Err(format!("the settings were written {count} times").into());
                }
            }
            ["update"] => {
                lock(&self.sim.world).image = Image::Installed;
                self.sim.advance(Duration::from_millis(PRESS_MS));
            }
            ["print"] => self.print(),
            ["expect", "dev", value] => {
                let on = lock(&self.sim.world).dev_mode;
                if on != switch(value)? {
                    return Err(format!("dev mode is {}", if on { "on" } else { "off" }).into());
                }
            }
            ["expect", "image", value] => {
                let image = image_name(lock(&self.sim.world).image);
                if image != *value {
                    return Err(format!("image is {image}").into());
                }
            }
            ["expect", "sleep", value] => {
                let stage = self.sim.sleep_stage();
                if stage != *value {
                    return Err(format!("the board is {stage}").into());
                }
            }
            ["expect", "adc", value] => {
                if lock(&self.sim.world).adc_on() != switch(value)? {
                    return Err(format!("the PMU's ADC is not {value}").into());
                }
            }
            ["expect", "light", "standby"] => {
                if lock(&self.sim.world).light_active {
                    return Err("the light sensor is measuring".into());
                }
            }
            ["expect", "light", "active"] => {
                if !lock(&self.sim.world).light_active {
                    return Err("the light sensor is in standby".into());
                }
            }
            ["expect", "boots", value] => {
                let boots = lock(&self.sim.world).boots;
                if boots != value.parse()? {
                    return Err(format!("booted {boots} times").into());
                }
            }
            ["expect", "computer", value] => {
                let report = lock(&self.sim.world).to_computer.pop_front();
                let got = report.as_ref().map_or("nothing", reply_name);
                if got != *value {
                    return Err(format!("the computer got {got}").into());
                }
            }
            ["expect", "scene", value] => {
                let got = match self.sim.live_scene() {
                    None => "none".into(),
                    Some(scene) => format!("{scene:?}").to_lowercase(),
                };
                if got != *value {
                    return Err(format!("the scene is {got}, not {value}").into());
                }
            }
            ["expect", "pairing", value] => {
                let got = match self.sim.pairing_scene() {
                    None => "none".into(),
                    Some(scene) => format!("{scene:?}").to_lowercase(),
                };
                if got != *value {
                    return Err(format!("pairing screen is {got}, not {value}").into());
                }
            }
            ["expect", "paired", value] => {
                let want = switch(value)?;
                let mut world = lock(&self.sim.world);
                let got = (world.key_pairing.paired(), world.dongle_pairing.paired());
                if got != (want, want) {
                    return Err(format!("paired (key unit, dongle) is {got:?}").into());
                }
            }
            ["expect", "paired", side @ ("key" | "dongle"), value] => {
                let mut world = lock(&self.sim.world);
                let slots = match *side {
                    "key" => &mut world.key_pairing,
                    _ => &mut world.dongle_pairing,
                };
                if slots.paired() != switch(value)? {
                    return Err(format!("the {side} side disagrees").into());
                }
            }
            ["expect", "relayed", value] => {
                let count = lock(&self.sim.world).relayed;
                if count != value.parse()? {
                    return Err(format!("{count} relayed reports reached the YubiKey").into());
                }
            }
            ["expect", "prompt", ..] => {
                let wanted = words[2..].join(" ");
                let got = match self.sim.prompt() {
                    None => "none".into(),
                    Some(ask) => {
                        let operation = match ask.operation {
                            Operation::Register => "register",
                            Operation::SignIn => "signin",
                            Operation::Reset => "reset",
                        };
                        match &ask.site {
                            Name::Domain(site) => format!("{operation} {site}"),
                            Name::Hash(_) => format!("{operation} u2f"),
                            Name::Key => operation.into(),
                        }
                    }
                };
                if got != wanted {
                    return Err(format!("prompt is {got}, not {wanted}").into());
                }
            }
            ["expect", "codes", ..] => {
                // The screen's font has capitals only.
                let wanted = words[2..].join(" ").to_ascii_uppercase();
                let got = self.sim.code_lines().join(" / ");
                if !got.contains(&wanted) {
                    return Err(format!("the codes are {got:?}, without {wanted:?}").into());
                }
            }
            ["expect", "activity", ..] => {
                let wanted = words[2..].join(" ");
                let got: Vec<String> = self
                    .sim
                    .activity()
                    .map(|event| {
                        let operation = match event.operation {
                            Operation::Register => "register",
                            Operation::SignIn => "signin",
                            Operation::Reset => "reset",
                        };
                        let site = match &event.site {
                            Name::Domain(site) => site.as_str(),
                            Name::Hash(_) => "u2f",
                            Name::Key => "key",
                        };
                        let outcome = match event.outcome {
                            Ended::Succeeded => "succeeded",
                            Ended::Failed => "failed",
                            Ended::Withheld => "unsent",
                            Ended::Denied => "denied",
                            Ended::TimedOut => "timeout",
                            Ended::Refused => "refused",
                            Ended::Cancelled => "cancelled",
                        };
                        format!("{operation} {site} {outcome}")
                    })
                    .collect();
                let got = if got.is_empty() {
                    "none".into()
                } else {
                    got.join(" / ")
                };
                if got != wanted {
                    return Err(format!("activity is {got}, not {wanted}").into());
                }
            }
            ["expect", "touch", value] => {
                let on = self.sim.wants_touch();
                if on != switch(value)? {
                    return Err(format!("touch is {}", if on { "on" } else { "off" }).into());
                }
            }
            ["expect", "bus", "clean"] => {
                let count = lock(&self.sim.world).off_with_touch_live;
                if count != 0 {
                    return Err(format!("5V switched off {count} times with touch live").into());
                }
            }
            ["stall", ms] => self.sim.stall(Duration::from_millis(ms.parse()?)),
            // Lost and back before the control loop looks; no time passes.
            ["drop-link"] => lock(&self.sim.world).drop_link = true,
            ["expect", "keepalives"] => {
                if std::mem::take(&mut lock(&self.sim.world).keepalives) == 0 {
                    return Err("the computer got no keepalive".into());
                }
            }
            ["expect", "5v", value] => {
                let on = lock(&self.sim.world).five_volts();
                if on != switch(value)? {
                    return Err(format!("5V is {}", if on { "on" } else { "off" }).into());
                }
            }
            ["expect", "backlight", value] => {
                let percent = lock(&self.sim.world).backlight;
                if percent != value.parse()? {
                    return Err(format!("backlight is {percent}").into());
                }
            }
            ["expect", "light", "quiet"] => {
                let count = lock(&self.sim.world).light_with_5v;
                if count != 0 {
                    return Err(format!("{count} light sensor transfers with 5V on").into());
                }
            }
            ["expect", "pin", value] => {
                let pin = lock(&self.sim.world).key.pin.clone();
                let wanted = (*value != "none").then(|| sha(value.as_bytes())[..16].to_vec());
                if pin != wanted {
                    return Err(format!("the PIN is not {value}").into());
                }
            }
            ["expect", "passkeys", value] => {
                let count = lock(&self.sim.world).key.credentials.len();
                if count != value.parse()? {
                    return Err(format!("{count} passkeys").into());
                }
            }
            ["expect", "menu", ..] => {
                let wanted = words[2..].join(" ");
                let title = self.sim.menu_title().unwrap_or("closed");
                if title != wanted {
                    return Err(format!("menu is {title}, not {wanted}").into());
                }
            }
            ["expect", "text", ..] => {
                let wanted = words[2..].join(" ");
                let text = self.text();
                if !text.contains(&wanted) {
                    return Err(format!("status text does not contain {wanted:?}: {text}").into());
                }
            }
            ["expect", "diag", ..] => {
                let wanted = words[2..].join(" ");
                let text = self.sim.diagnostics();
                if !text.contains(&wanted) {
                    return Err(format!("diagnostics do not contain {wanted:?}: {text}").into());
                }
            }
            ["expect", "bar", ..] => {
                let wanted = words[2..].join(" ");
                let got = self.sim.bar();
                if !got.contains(&wanted) {
                    return Err(format!("the status bar does not say {wanted:?}: {got}").into());
                }
            }
            ["expect", "log", ..] => {
                let wanted = words[2..].join(" ");
                let got = self.sim.recent().join(" / ");
                if !got.contains(&wanted) {
                    return Err(format!("the log does not contain {wanted:?}: {got}").into());
                }
            }
            _ => return Err(format!("unknown command: {line}").into()),
        }
        Ok(())
    }

    /// A request from the computer: `CTAPHID_INIT`, which the YubiKey answers
    /// if it gets there.
    fn computer_sends(&mut self) {
        let request = init_request(BROADCAST_CID, &[0xC0; 8]);
        lock(&self.sim.world).from_computer.push_back(request);
        self.sim.advance(Duration::from_millis(PRESS_MS));
    }

    /// A message from the computer through the dongle, on channel
    /// [`request::CHANNEL`].
    fn computer_message(&mut self, command: Command, data: &[u8]) -> Result<(), Box<dyn Error>> {
        let reports =
            Fragmenter::new(request::CHANNEL, command, data).map_err(|_| "message too long")?;
        lock(&self.sim.world).from_computer.extend(reports);
        // Longer than a new question ignores fingers for.
        self.sim
            .advance(SETTLE_TIME + Duration::from_millis(PRESS_MS));
        Ok(())
    }

    fn computer_cbor(&mut self, data: &[u8]) -> Result<(), Box<dyn Error>> {
        self.computer_message(Command::CBOR, data)
    }

    /// The reports of a request from the page.
    fn request(&mut self, words: &[&str]) -> Result<Vec<Report>, Box<dyn Error>> {
        let request = match words {
            ["info"] => Request::GetInfo,
            ["brightness", percent] => Request::SetBrightness(percent.parse()?),
            ["screen-off", seconds] => Request::SetScreenOff(seconds.parse()?),
            ["approval", "on"] => Request::ApprovalOn,
            ["approval", "off"] => Request::ApprovalOff,
            ["range-lock", "on"] => Request::RangeLockOn,
            ["range-lock", "off"] => Request::RangeLockOff,
            ["wifi", "clear"] => Request::ClearWifi,
            ["wifi", name] => Request::SetWifi(network(name, "")?),
            ["wifi", name, password] => Request::SetWifi(network(name, password)?),
            _ => return Err(format!("no companion request {words:?}").into()),
        };
        self.id += 1;
        let reports = request.encode(self.id).reports();
        Ok(reports.into_iter().flatten().collect())
    }

    fn down(&mut self, at: Point) -> Result<(), Box<dyn Error>> {
        if self.finger.is_some() {
            return Err("the finger is already down".into());
        }
        self.finger = Some(at);
        self.touch(Touch::Down(at));
        Ok(())
    }

    fn moved(&mut self, at: Point) -> Result<(), Box<dyn Error>> {
        self.finger.ok_or("the finger is not down")?;
        self.finger = Some(at);
        self.touch(Touch::Move(at));
        Ok(())
    }

    fn up(&mut self, at: Option<Point>) -> Result<(), Box<dyn Error>> {
        let last = self.finger.take().ok_or("the finger is not down")?;
        self.touch(Touch::Up(at.unwrap_or(last)));
        Ok(())
    }

    fn touch(&mut self, touch: Touch) {
        lock(&self.sim.world).touches.push_back(touch);
        self.sim.advance(TOUCH_STEP);
    }

    fn drag(&mut self, from: Point, to: Point, ms: u64) -> Result<(), Box<dyn Error>> {
        let step = TOUCH_STEP.as_millis() as u64;
        let steps = i32::try_from((ms / step).clamp(1, 10_000))?;
        self.down(from)?;
        for i in 1..=steps {
            self.moved(from + (to - from) * i / steps)?;
        }
        self.up(None)
    }

    fn button_level(&mut self, button: Button, pressed: bool) {
        lock(&self.sim.world).buttons[button as usize] = pressed;
        self.sim.advance(Duration::from_millis(PRESS_MS));
    }

    fn press(&mut self, button: Button, ms: u64) -> Result<(), Box<dyn Error>> {
        lock(&self.sim.world).buttons[button as usize] = true;
        self.sim.advance(Duration::from_millis(ms));
        self.button_level(button, false);
        Ok(())
    }

    fn set(&mut self, what: &str, value: &str) -> Result<(), Box<dyn Error>> {
        {
            let mut world = lock(&self.sim.world);
            match what {
                "cable" => world.cable = switch(value)?,
                // One port: plugging one in pulls the other out.
                "yubikey" => {
                    world.yubikey = switch(value)?;
                    world.dongle &= !world.yubikey;
                }
                "dongle" => {
                    world.dongle = switch(value)?;
                    world.yubikey &= !world.dongle;
                }
                "dongle-button" => world.dongle_button = switch(value)?,
                // Both boards, as if paired before; takes effect at a `reset`.
                "paired" if switch(value)? => {
                    world.key_pairing.pair();
                    world.dongle_pairing.pair();
                }
                "key-waits" => world.key_waits = switch(value)?,
                "signs-first" => world.signs_first = switch(value)?,
                "yubikey-mute" => world.mute = switch(value)?,
                "cbor-mute" => world.cbor_mute = switch(value)?,
                "touch" => world.key_touched = switch(value)?,
                "time" if value == "none" => world.unix_start = None,
                "time" => world.unix_start = Some(value.parse()?),
                "password" if value == "none" => world.card.set_password(None),
                "password" => world.card.set_password(Some(value.as_bytes())),
                "pin" if value == "none" => world.key.pin = None,
                "pin" => world.key.pin = Some(sha(value.as_bytes())[..16].to_vec()),
                "retries" => world.key.retries = value.parse()?,
                "boost-fault" => world.boost_fault = switch(value)?,
                "i2c-dead" => world.i2c_dead = switch(value)?,
                "adc-fault" => world.adc_fault = switch(value)?,
                "link-lags" => world.link_lags = switch(value)?,
                "stuck-on" => world.stuck_on = switch(value)?,
                "watchdog-dead" => world.watchdog_dead = switch(value)?,
                "park-hang" => world.park_hang = switch(value)?,
                "net-stuck" => world.net_stuck = switch(value)?,
                "usb-stuck" => world.usb_stuck = switch(value)?,
                "deinit-fault" => world.deinit_fault = switch(value)?,
                "battery" => world.battery_mv = value.parse()?,
                "light" => world.light = value.parse()?,
                "light-fault" => world.light_dead = switch(value)?,
                "store-fault" => world.store_fault = switch(value)?,
                "signal" if value == "none" => world.signal = None,
                "signal" => world.signal = Some(value.parse()?),
                "link-fault" => world.link_fault = switch(value)?,
                "wifi" => {
                    world.wifi = match value {
                        "off" => Wifi::Off,
                        "down" => Wifi::Down,
                        "up" => Wifi::Up,
                        _ => return Err("wifi is off, down or up".into()),
                    }
                }
                _ => return Err(format!("unknown state: {what}").into()),
            }
        }
        self.sim.advance(Duration::from_millis(PRESS_MS));
        Ok(())
    }

    /// The status rows as one line of words.
    fn text(&self) -> String {
        let rows: Vec<String> = self.sim.status_rows().collect();
        rows.join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn print(&self) {
        let (five_volts, dev, image, boots) = {
            let world = lock(&self.sim.world);
            (world.five_volts(), world.dev_mode, world.image, world.boots)
        };
        println!(
            "t={}ms 5v={} session={:?} screen={} dev={} image={} boots={boots}",
            self.sim.clock.now().as_millis(),
            if five_volts { "on" } else { "off" },
            self.sim.session(),
            match self.sim.menu_title() {
                Some(title) => format!("menu {title}"),
                None if self.sim.showing_art() => "art".into(),
                None => "status".into(),
            },
            if dev { "on" } else { "off" },
            image_name(image),
        );
        for row in self.sim.status_rows().filter(|row| !row.is_empty()) {
            println!("  {row}");
        }
    }
}

/// What a report to the computer is, for `expect computer`.
fn reply_name(report: &Report) -> &'static str {
    match Packet::parse(report) {
        Packet::Init {
            command: Command::ERROR,
            data,
            ..
        } => match data.first() {
            Some(&code) if code == ErrorCode::CHANNEL_BUSY.0 => "busy",
            _ => "error",
        },
        Packet::Init {
            command: Command::CBOR,
            data,
            ..
        } => match Status(data[0]) {
            Status::OPERATION_DENIED => "denied",
            Status::USER_ACTION_TIMEOUT => "timeout",
            Status::KEEPALIVE_CANCEL => "cancelled",
            _ => "reply",
        },
        _ => "reply",
    }
}

fn network(name: &str, password: &str) -> Result<Network, Box<dyn Error>> {
    Network::new(name.as_bytes(), password.as_bytes())
        .ok_or_else(|| "not a network the key unit takes".into())
}

fn status_name(status: Answered) -> &'static str {
    match status {
        Answered::Ok => "ok",
        Answered::Asking => "asking",
        Answered::Denied => "denied",
        Answered::TimedOut => "timeout",
        Answered::Interrupted => "interrupted",
        Answered::Busy => "busy",
        Answered::NotAllowed => "not-allowed",
        Answered::BadRequest => "bad-request",
        Answered::Unsupported => "unsupported",
        Answered::StoreFailed => "store-failed",
        Answered::NoKeyUnit => "no-key-unit",
    }
}

fn info_words(info: &Info) -> String {
    let on = |on| if on { "on" } else { "off" };
    let brightness = match info.brightness {
        0 => "auto".into(),
        percent => percent.to_string(),
    };
    format!(
        "approval={} range-lock={} wifi={} brightness={brightness} screen-off={} \
         battery={} signal={} version={}",
        on(info.approval),
        on(info.range_lock),
        on(info.wifi_set),
        info.screen_off_s,
        info.battery_percent
            .map_or_else(|| "?".into(), |p| p.to_string()),
        info.rssi_dbm.map_or_else(|| "?".into(), |r| r.to_string()),
        info.version(),
    )
}

fn image_name(image: Image) -> &'static str {
    match image {
        Image::Confirmed => "confirmed",
        Image::Installed => "installed",
        Image::Trial => "trial",
    }
}

fn millis(text: &str) -> Result<Duration, Box<dyn Error>> {
    Ok(Duration::from_millis(text.parse()?))
}

fn point(x: &str, y: &str) -> Result<Point, Box<dyn Error>> {
    let point = Point::new(x.parse()?, y.parse()?);
    let inside = |v: i32, max: usize| usize::try_from(v).is_ok_and(|v| v < max);
    if !inside(point.x, WIDTH) || !inside(point.y, HEIGHT) {
        return Err(format!("{x} {y} is off the {WIDTH}x{HEIGHT} panel").into());
    }
    Ok(point)
}

fn button(name: &str) -> Result<Button, Box<dyn Error>> {
    match name {
        "side" | "power" | "gpio12" => Ok(Button::Power),
        "demo" | "gpio16" => Ok(Button::Demo),
        "boot" | "gpio0" => Ok(Button::Boot),
        _ => Err(
            format!("no button {name}: side, power (gpio12), demo (gpio16) or boot (gpio0)").into(),
        ),
    }
}

fn switch(value: &str) -> Result<bool, Box<dyn Error>> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("{value}: expected on or off").into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::sim::{blank_pixels, Clock};
    use key_unit_logic::scene::Scene;

    fn script() -> Script {
        Script::new(Sim::new(Arc::default(), blank_pixels(), Clock::simulated()))
    }

    fn run(script: &mut Script, lines: &str) {
        for line in lines.split(';') {
            script
                .line(line)
                .unwrap_or_else(|e| panic!("{line}: {e}\n{}", script.text()));
        }
    }

    #[test]
    fn diagnostics_show_link_battery_5v_error_and_version() {
        let mut script = script();
        run(
            &mut script,
            "set signal none; expect diag LINK NOT PAIRED; tap 111 240; tap 111 201; \
             expect menu DIAGNOSTICS; expect 5v off; \
             expect diag BATTERY 3884 MV 62%; \
             expect diag 5V OFF; expect diag LAST ERROR NONE; expect diag EMULATOR; \
             set signal -71; expect diag LINK UP -71 DBM; tap 111 450; expect menu MENU",
        );
    }

    #[test]
    fn the_status_bar_follows_and_leaves_a_dark_screen_dark() {
        let mut script = script();
        run(
            &mut script,
            "expect bar battery=62 low=off charging=off dongle=Unpaired dev=off; \
             set paired on; reset; wait 2000; expect bar dongle=Up; \
             set signal none; wait 500; expect bar dongle=Down; \
             set signal -60; set cable on; wait 1500; expect bar charging=on; \
             set battery 4220; wait 1500; expect bar battery=100 low=off charging=off; \
             set cable off; set battery 3500; wait 5000; \
             expect bar low=on charging=off; wait 40000; expect backlight 0; \
             set battery 3480; wait 3000; expect backlight 0",
        );
    }

    #[test]
    fn diagnostics_keep_the_last_error() {
        let mut script = script();
        run(
            &mut script,
            "set cable on; press power; wait 2000; expect text REFUSED; \
             expect diag LAST ERROR 5V REFUSED: USB IN; set cable off; \
             press power; wait 500; expect 5v on; expect diag 5V REFUSED",
        );
    }

    #[test]
    fn diagnostics_log_lists_what_happened() {
        let mut script = script();
        run(
            &mut script,
            "set cable on; press power; wait 2000; expect log 5V REFUSED: USB IN / ; \
             expect log STARTED; set cable off; press power; wait 500; \
             expect log 5V ON / ; expect log 5V REFUSED: USB IN; press power; wait 500; \
             expect log 5V OFF / ; tap 111 240; tap 111 201; \
             expect menu DIAGNOSTICS; tap 111 393; expect menu LOG; \
             tap 111 450; expect menu DIAGNOSTICS",
        );
    }

    #[test]
    fn a_failed_battery_reading_keeps_the_error_that_says_more() {
        run(
            &mut script(),
            "set yubikey off; press power; expect 5v on; set boost-fault on; \
             set adc-fault on; wait 1100; expect 5v off; expect log PMU READ FAILED / ; \
             expect log 5V FAULT; wait 3000; expect diag LAST ERROR 5V FAULT",
        );
    }

    #[test]
    fn a_failed_battery_reading_alone_is_the_last_error() {
        run(
            &mut script(),
            "set adc-fault on; wait 3000; expect diag LAST ERROR PMU READ FAILED",
        );
    }

    #[test]
    fn a_low_battery_warns_and_recovers_with_hysteresis() {
        let mut script = script();
        run(
            &mut script,
            "set battery 3504; wait 4000; expect text LOW BATTERY: 3504 mV; \
             set battery 3664; wait 4000; expect text LOW BATTERY; \
             set battery 3724; wait 4000; expect text battery 3724 mV",
        );
        assert!(!script.text().contains("LOW BATTERY"));
    }

    #[test]
    fn a_low_battery_lights_the_screen_once_and_lets_it_go_dark() {
        run(
            &mut script(),
            "wait 40000; expect backlight 0; set battery 3500; wait 4000; \
             expect backlight 70; wait 40000; expect backlight 0; \
             expect text LOW BATTERY",
        );
    }

    #[test]
    fn a_low_battery_leaves_the_question_and_5v_alone() {
        let mut script = relaying();
        run(
            &mut script,
            "computer signin webauthn.io; set battery 3400; wait 4000",
        );
        run(
            &mut script,
            "expect prompt signin webauthn.io; expect 5v on; set touch on; wait 300; \
             expect computer reply; expect relayed 1; expect 5v on; \
             expect text LOW BATTERY",
        );
    }

    #[test]
    fn five_volts_on_then_off_when_the_key_goes() {
        run(
            &mut script(),
            "expect 5v off; press power; wait 100; expect 5v on; \
             expect text 5V on. Device enumerated; expect text 1050:0407; \
             set yubikey off; expect 5v off; expect text 5V off: device removed",
        );
    }

    #[test]
    fn the_yubikey_answers_init() {
        run(
            &mut script(),
            "press power; wait 200; expect text INIT ok: ch 00000001 proto 2 fw 5.4.3 caps 05; \
             set yubikey off; set yubikey on; press power; wait 200; expect text ch 00000002",
        );
    }

    #[test]
    fn a_silent_yubikey_is_reported() {
        run(
            &mut script(),
            "set yubikey-mute on; press power; wait 8000; expect text INIT sent; \
             wait 2000; expect text INIT: no reply; expect 5v on",
        );
    }

    #[test]
    fn a_lost_init_is_sent_again() {
        run(
            &mut script(),
            "set yubikey-mute on; press power; wait 500; set yubikey-mute off; \
             expect text INIT sent; wait 3000; expect text INIT ok",
        );
    }

    #[test]
    fn refuses_5v_while_a_cable_powers_the_port() {
        run(
            &mut script(),
            "set cable on; press power; wait 2000; expect 5v off; expect text REFUSED",
        );
    }

    #[test]
    fn switches_off_without_a_device() {
        run(
            &mut script(),
            "set yubikey off; press power; expect 5v on; wait 31000; expect 5v off; \
             expect text no device",
        );
    }

    #[test]
    fn warns_while_5v_cannot_be_switched_off() {
        run(
            &mut script(),
            "press power; set stuck-on on; press demo; expect 5v on; expect text MAY BE ON; \
             set stuck-on off; wait 1100; expect 5v off; expect text 5V off. Side button for 5V",
        );
    }

    #[test]
    fn a_reset_switches_5v_off() {
        run(
            &mut script(),
            "press power; expect 5v on; reset; expect 5v off",
        );
    }

    /// From a closed menu: the demo, through the last row of the device screen.
    const OPEN_DEMO: &str = "tap 111 240; tap 111 81; drag 111 321 111 81; wait 500; \
         tap 111 387; expect menu closed";

    #[test]
    fn the_menu_shows_the_demo_and_taps_step_through_it() {
        let mut script = script();
        run(&mut script, OPEN_DEMO);
        for _ in Scene::ALL {
            assert!(script.sim.showing_art());
            run(
                &mut script,
                "tap 111 240; expect menu closed; expect 5v off",
            );
        }
        assert!(!script.sim.showing_art());
        run(&mut script, "tap 111 240; expect menu MENU");
    }

    #[test]
    fn the_side_button_leaves_the_demo_and_switches_5v_on() {
        let mut script = script();
        run(&mut script, OPEN_DEMO);
        run(&mut script, "press side; expect 5v on");
        assert!(!script.sim.showing_art());
    }

    #[test]
    fn both_ends_of_the_side_button_are_one_press() {
        // Overlapping, either one first. Gaps are `SideButton`'s tests.
        for (first, second) in [("power", "demo"), ("demo", "power")] {
            let mut script = script();
            run(
                &mut script,
                &format!(
                    "wait 200; hold {first}; hold {second}; release {first}; release {second}; \
                     wait 500; expect 5v on; press {first}; expect 5v off"
                ),
            );
        }
    }

    const OPEN_MENU: &str = "tap 111 240; tap 111 81; expect menu DEVICE";

    #[test]
    fn taps_navigate_the_menu() {
        run(
            &mut script(),
            "tap 111 240; tap 111 81; tap 111 321; expect menu DEV MODE; tap 111 450; \
             expect menu DEVICE; tap 111 450; expect menu MENU; tap 111 450; expect menu closed",
        );
    }

    #[test]
    fn a_drag_is_not_a_tap() {
        let mut script = script();
        run(&mut script, "drag 111 300 111 100; expect menu closed");
        run(&mut script, OPEN_MENU);
        // Released over the back button, a drag that started on it, and one
        // from the brightness row.
        run(
            &mut script,
            "drag 111 300 111 450; drag 111 450 111 300; drag 111 141 111 101; \
             expect menu DEVICE; expect backlight 70",
        );
    }

    #[test]
    fn brightness_is_applied_and_survives_a_reset() {
        run(
            &mut script(),
            "expect backlight 70; tap 111 240; tap 111 81; tap 111 141; expect backlight 10; \
             tap 111 141; expect backlight 30; reset; expect backlight 30",
        );
    }

    #[test]
    fn brightness_follows_the_light_until_set_by_hand() {
        let mut script = script();
        run(
            &mut script,
            "wait 1000; expect backlight 70; set light 0; wait 15000; expect backlight 20; \
             set light 60000; wait 9000; press boot; expect backlight 100",
        );
        // A short press of BOOT does nothing but keep the screen lit.
        // A sensor that stops answering leaves the last level.
        run(
            &mut script,
            "set light-fault on; set light 0; wait 12000; press boot; expect backlight 100; \
             set light-fault off; wait 20000; press boot; expect backlight 20",
        );
        // By hand, the light no longer matters; after 100 it is automatic again.
        run(
            &mut script,
            "tap 111 240; tap 111 81; tap 111 141; expect backlight 10; set light 60000; \
             wait 9000; expect backlight 10; tap 111 141; tap 111 141; tap 111 141; tap 111 141; \
             expect backlight 100; set light 0; tap 111 141; wait 15000; expect backlight 20",
        );
    }

    #[test]
    fn waking_shows_the_level_for_the_light_now() {
        run(
            &mut script(),
            "wait 31000; expect backlight 0; set light 0; wait 15000; expect backlight 0; \
             press demo; expect backlight 20",
        );
    }

    #[test]
    fn the_light_sensor_is_left_alone_while_5v_is_on() {
        run(
            &mut script(),
            "wait 1000; press power; expect 5v on; set light 0; wait 20000; \
             expect backlight 70; expect light quiet; press demo; expect 5v off; wait 15000; \
             expect backlight 20; press power; expect 5v on; expect light quiet",
        );
    }

    #[test]
    fn a_question_in_a_dark_room_stays_readable() {
        run(
            &mut script(),
            "set light 0; wait 15000; press power; wait 200; expect backlight 20; \
             computer signin webauthn.io; expect prompt signin webauthn.io; expect backlight 30; \
             expect light quiet",
        );
        // The same with a manual brightness below the minimum.
        run(
            &mut script(),
            "tap 111 240; tap 111 81; tap 111 141; press power; wait 200; expect backlight 10; \
             computer signin webauthn.io; expect prompt signin webauthn.io; expect backlight 30",
        );
    }

    #[test]
    fn a_failed_store_is_reported_and_not_kept() {
        run(
            &mut script(),
            "set store-fault on; tap 111 240; tap 111 81; tap 111 141; expect backlight 10; \
             expect text Settings not saved; reset; expect backlight 70",
        );
    }

    #[test]
    fn the_screen_goes_dark_and_a_touch_only_wakes_it() {
        run(
            &mut script(),
            "tap 111 240; tap 111 81; wait 29000; expect backlight 70; wait 2000; expect backlight 0; \
             tap 111 141; expect backlight 70; tap 111 450; tap 111 450; expect menu closed; \
             wait 31000; tap 111 240; expect menu closed; tap 111 240; expect menu MENU",
        );
    }

    #[test]
    fn the_chosen_idle_time_counts() {
        run(
            &mut script(),
            "tap 111 240; tap 111 81; tap 111 81; wait 59000; expect backlight 70; wait 2000; \
             expect backlight 0; press demo; expect backlight 70",
        );
    }

    #[test]
    fn the_screen_stays_on_while_5v_is_on_or_unconfirmed() {
        run(
            &mut script(),
            "press power; wait 100000; expect 5v on; expect backlight 70; \
             press demo; expect 5v off; wait 29000; expect backlight 70; wait 2000; \
             expect backlight 0; press power; set watchdog-dead on; set stuck-on on; press demo; wait 100000; \
             expect text MAY BE ON; expect backlight 70",
        );
    }

    #[test]
    fn a_warning_stays_lit_past_the_screen_timeout() {
        for (cause, warning) in [
            ("set cable on; press power; wait 2000", "REFUSED"),
            ("set boost-fault on; press power; wait 2000", "5V failed"),
            (
                "set yubikey off; press power; set boost-fault on; wait 1100",
                "5V FAULT",
            ),
        ] {
            let mut script = script();
            run(&mut script, cause);
            run(
                &mut script,
                &format!("expect 5v off; wait 100000; expect text {warning}; expect backlight 70"),
            );
            // Once it is gone, the screen goes dark as usual.
            run(
                &mut script,
                "set cable off; set boost-fault off; set yubikey on; press power; \
                 expect 5v on; press demo; expect 5v off; wait 31000; expect backlight 0",
            );
        }
    }

    #[test]
    fn a_dark_screen_is_lit_before_5v_goes_on() {
        let mut script = script();
        run(
            &mut script,
            "wait 31000; expect backlight 0; press power; expect 5v on",
        );
        assert_eq!(lock(&script.sim.world).backlight_at_5v, Some(70));
    }

    #[test]
    fn dev_mode_is_toggled_from_the_menu_after_a_confirmation() {
        run(
            &mut script(),
            "tap 111 240; tap 111 81; tap 111 321; expect menu DEV MODE; expect dev off; \
             tap 111 387; wait 1500; expect dev on; expect boots 2; \
             tap 111 240; tap 111 81; tap 111 321; tap 111 387; wait 1500; expect dev off; expect boots 3",
        );
    }

    #[test]
    fn five_volts_closes_the_menu_and_keeps_it_closed() {
        run(
            &mut script(),
            "tap 111 240; press power; expect 5v on; expect menu closed; \
             tap 111 240; expect menu closed; press demo; expect 5v off; expect menu closed; \
             tap 111 240; expect menu MENU",
        );
    }

    #[test]
    fn warnings_win_over_the_menu() {
        let mut script = script();
        run(
            &mut script,
            "set cable on; tap 111 240; press power; wait 2000; expect text REFUSED; \
             expect menu closed",
        );
        assert!(!script.sim.showing_art());
        run(
            &mut script,
            "set cable off; press power; set stuck-on on; press demo; expect text MAY BE ON; \
             tap 111 240; expect menu closed",
        );
        assert!(!script.sim.showing_art());
    }

    #[test]
    fn a_tap_does_not_cover_a_refusal_or_a_fault() {
        let mut refused = script();
        run(
            &mut refused,
            "set cable on; press power; wait 2000; expect text REFUSED; tap 111 240; \
             expect menu closed; set cable off; tap 111 240; expect menu closed",
        );
        // Gone with the message.
        run(
            &mut refused,
            "press power; expect 5v on; press demo; tap 111 240; expect menu MENU",
        );

        run(
            &mut script(),
            "set yubikey off; press power; expect 5v on; set boost-fault on; wait 1100; expect 5v off; \
             expect text 5V FAULT; tap 111 240; expect menu closed",
        );
    }

    #[test]
    fn either_end_of_the_side_button_switches_5v_on_from_the_menu() {
        for end in ["power", "demo"] {
            run(
                &mut script(),
                &format!("tap 111 240; press {end}; expect 5v on; expect menu closed"),
            );
        }
    }

    /// From a closed menu: the YubiKey screen, its status read.
    const OPEN_YUBIKEY: &str = "tap 111 240; tap 111 141; wait 1500; expect menu YUBIKEY; \
                                expect 5v off";
    // Rows of the YubiKey screen.
    const PIN_ROW: &str = "tap 111 81";
    const PASSKEYS_ROW: &str = "tap 111 141";
    const RESET_ROW: &str = "tap 111 261";
    /// Holds the confirmation button down long enough.
    const CONFIRM: &str = "down 111 333; wait 3400; up";

    /// Taps `digits` and `OK` on the PIN pad.
    fn enter(script: &mut Script, digits: &str) {
        for key in digits.chars().map(Some).chain([None]) {
            let index = match key {
                Some('0') => 10,
                Some(digit) => digit.to_digit(10).unwrap() as i32 - 1,
                None => 11,
            };
            let (x, y) = (2 + index % 3 * 24 + 11, 46 + index / 3 * 24 + 11);
            run(script, &format!("tap {} {}", x * 3, y * 3));
        }
    }

    fn yubikey() -> Script {
        let mut script = script();
        run(&mut script, OPEN_YUBIKEY);
        script
    }

    #[test]
    fn the_yubikey_screen_powers_the_key_only_while_reading_it() {
        let mut script = script();
        run(
            &mut script,
            "tap 111 240; tap 111 141; expect menu BUSY; wait 100; expect 5v on; \
             wait 1500; expect menu YUBIKEY; expect 5v off",
        );
        run(&mut script, "tap 111 450; expect menu MENU");
    }

    const OPEN_CODES: &str = "tap 111 240; tap 111 321; wait 1500; expect menu CODES";

    #[test]
    fn codes_are_listed_with_5v_off_again_and_run_out() {
        let mut script = script();
        run(&mut script, OPEN_CODES);
        run(
            &mut script,
            "expect 5v off; expect codes GitHub|octocat|; expect codes Example|alice@example.com|; \
             expect codes AWS|ops|TAP AND TOUCH; expect codes bank||HOTP: NOT SHOWN",
        );
        // 30 s codes are gone within 30 s, the 60 s one within 60. The tap on
        // the HOTP row does nothing but keep the screen lit.
        run(
            &mut script,
            "wait 15000; tap 111 345; expect menu CODES; wait 14000",
        );
        run(
            &mut script,
            "expect codes octocat|EXPIRED: TAP; expect codes alice@example.com|5295",
        );
        // A tap calculates that one again.
        run(
            &mut script,
            "tap 111 93; wait 1500; expect menu CODES; expect 5v off",
        );
        run(&mut script, "expect codes GitHub|octocat|");
        run(&mut script, "tap 111 450; expect menu MENU");
    }

    #[test]
    fn a_touch_account_gives_its_code_after_a_touch() {
        let mut script = script();
        run(&mut script, OPEN_CODES);
        run(
            &mut script,
            "tap 111 261; wait 1000; expect menu TOUCH; set touch on",
        );
        run(&mut script, "wait 1500; expect menu CODES; expect 5v off");
        let lines = script.sim.code_lines().join(" / ");
        assert!(
            !lines.contains("TAP AND TOUCH") && lines.contains("AWS|OPS|"),
            "{lines}"
        );
    }

    #[test]
    fn a_password_protected_applet_asks_for_it() {
        let mut script = script();
        run(
            &mut script,
            "set password 2468; tap 111 240; tap 111 321; wait 1500",
        );
        run(&mut script, "expect menu PASSWORD; expect 5v off");
        enter(&mut script, "1111");
        run(&mut script, "wait 1500; expect menu PASSWORD");
        enter(&mut script, "2468");
        run(
            &mut script,
            "wait 1500; expect menu CODES; expect codes GitHub|octocat|",
        );
    }

    #[test]
    fn without_the_time_there_are_no_codes() {
        let mut script = script();
        run(
            &mut script,
            "set time none; tap 111 240; tap 111 321; wait 1500",
        );
        run(&mut script, "expect menu RESULT; expect 5v off");
        assert!(script.sim.code_lines().is_empty());
    }

    #[test]
    fn a_first_pin_is_set() {
        let mut script = script();
        run(&mut script, "set pin none");
        run(&mut script, OPEN_YUBIKEY);
        run(&mut script, PIN_ROW);
        enter(&mut script, "2580");
        // A mistyped repeat starts the new PIN over.
        enter(&mut script, "2581");
        run(&mut script, "expect menu PIN; expect 5v off");
        enter(&mut script, "2580");
        enter(&mut script, "2580");
        run(
            &mut script,
            "wait 1500; expect menu RESULT; expect pin 2580; expect 5v off; \
             tap 111 450; expect menu YUBIKEY",
        );
    }

    #[test]
    fn a_wrong_current_pin_asks_again_then_the_pin_is_changed() {
        let mut script = yubikey();
        run(&mut script, PIN_ROW);
        for pin in ["0000", "778899", "778899"] {
            enter(&mut script, pin);
        }
        run(
            &mut script,
            "wait 1500; expect menu PIN; expect pin 1234; expect 5v off",
        );
        for pin in ["1234", "778899", "778899"] {
            enter(&mut script, pin);
        }
        run(
            &mut script,
            "wait 1500; expect menu RESULT; expect pin 778899",
        );
    }

    #[test]
    fn a_double_tap_does_not_type_a_digit() {
        let mut script = yubikey();
        // The second tap lands where the pad then has its `2`.
        run(
            &mut script,
            "down 111 141; up; down 111 141; up; wait 500; expect menu PIN",
        );
        enter(&mut script, "1234");
        run(&mut script, "wait 1500; expect menu PASSKEYS");
    }

    #[test]
    fn a_pin_shorter_than_the_new_minimum_can_still_be_changed() {
        let mut script = script();
        lock(&script.sim.world).key.min_pin_length = 8;
        run(&mut script, OPEN_YUBIKEY);
        run(&mut script, PIN_ROW);
        enter(&mut script, "1234");
        // Too short for a new one: `OK` does nothing.
        enter(&mut script, "5678");
        run(&mut script, "wait 1500; expect menu PIN; expect pin 1234");
        enter(&mut script, "5678");
        enter(&mut script, "56785678");
        run(
            &mut script,
            "wait 1500; expect menu RESULT; expect pin 56785678",
        );
    }

    #[test]
    fn a_short_pin_cannot_be_sent() {
        let mut script = yubikey();
        run(&mut script, PASSKEYS_ROW);
        enter(&mut script, "123");
        run(&mut script, "wait 1000; expect menu PIN; expect 5v off");
    }

    #[test]
    fn the_last_wrong_pin_blocks() {
        let mut script = script();
        run(&mut script, "set retries 2");
        run(&mut script, OPEN_YUBIKEY);
        run(&mut script, PASSKEYS_ROW);
        enter(&mut script, "0000");
        run(&mut script, "wait 1500; expect menu PIN");
        enter(&mut script, "0000");
        run(
            &mut script,
            "wait 1500; expect menu RESULT; tap 111 450; expect menu YUBIKEY",
        );
        // Blocked: the PIN is not asked for any more.
        run(&mut script, PASSKEYS_ROW);
        run(&mut script, "expect menu RESULT; tap 111 450");
        run(&mut script, PIN_ROW);
        run(&mut script, "expect menu RESULT");
    }

    #[test]
    fn a_passkey_is_deleted_after_a_held_confirmation_and_the_pin() {
        let mut script = yubikey();
        run(&mut script, PASSKEYS_ROW);
        enter(&mut script, "1234");
        run(
            &mut script,
            "wait 1500; expect menu PASSKEYS; tap 111 81; expect menu DELETE",
        );
        // A tap is not enough, and cancel goes back.
        run(
            &mut script,
            "tap 111 333; expect menu DELETE; tap 111 417; expect menu PASSKEYS",
        );
        run(
            &mut script,
            "tap 111 81; down 111 333; wait 2500; up; expect menu DELETE",
        );
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "expect menu PIN; expect passkeys 2; expect 5v off",
        );
        enter(&mut script, "1234");
        run(
            &mut script,
            "wait 1500; expect menu RESULT; expect passkeys 1; expect 5v off; \
             tap 111 450; expect menu PASSKEYS",
        );
    }

    #[test]
    fn a_reset_is_held_and_touched() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(
            &mut script,
            "expect menu RESET; wait 5000; expect passkeys 2",
        );
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "wait 1500; expect menu TOUCH; expect 5v on; expect passkeys 2",
        );
        run(
            &mut script,
            "set touch on; wait 500; expect menu RESULT; expect passkeys 0; expect pin none; \
             expect 5v off; tap 111 450; expect menu YUBIKEY",
        );
    }

    #[test]
    fn a_reset_that_is_not_touched_does_nothing() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "wait 33000; expect menu RESULT; expect passkeys 2; expect 5v off",
        );
    }

    #[test]
    fn a_button_cancels_a_job_and_switches_5v_off() {
        for button in ["power", "demo"] {
            let mut script = yubikey();
            run(&mut script, RESET_ROW);
            run(&mut script, CONFIRM);
            run(
                &mut script,
                &format!(
                    "wait 1500; expect menu TOUCH; press {button}; expect menu RESULT; \
                     expect 5v off; wait 40000; expect 5v off; expect passkeys 2"
                ),
            );
        }
    }

    #[test]
    fn the_computer_reaches_the_yubikey_while_5v_is_on() {
        // The first reply after power-up answers the key unit's own `INIT`:
        // broadcast replies all go back.
        run(
            &mut script(),
            "computer; expect computer error; press power; wait 200; expect computer reply; \
             expect computer nothing; computer; expect computer reply; expect relayed 1",
        );
    }

    #[test]
    fn the_computer_is_answered_busy_during_a_job() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(&mut script, CONFIRM);
        // The YubiKey is powered and waiting for the job's touch. Its answer to
        // the key unit's own `INIT` has not gone to the computer either.
        run(
            &mut script,
            "wait 1500; expect menu TOUCH; expect 5v on; expect computer nothing; \
             computer; expect computer busy; expect computer nothing; expect relayed 0",
        );
        run(
            &mut script,
            "set touch on; wait 500; expect menu RESULT; expect passkeys 0; expect 5v off; \
             computer; expect computer error; expect relayed 0; \
             press power; wait 200; expect computer reply; computer; expect computer reply; expect relayed 1",
        );
    }

    #[test]
    fn a_cancelled_job_lets_the_computer_back_in() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "wait 1500; expect menu TOUCH; press power; expect menu RESULT; expect 5v off; \
             press power; wait 200; expect computer reply; computer; expect computer reply",
        );
    }

    #[test]
    fn a_job_that_gets_no_answer_times_out() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(&mut script, "set cbor-mute on");
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "wait 2000; expect menu BUSY; wait 3000; expect menu RESULT; expect 5v off; \
             tap 111 450; expect menu MENU",
        );
    }

    #[test]
    fn jobs_without_a_usable_key_fail_with_5v_off() {
        for setup in [
            "set yubikey off",
            "set yubikey-mute on",
            "set boost-fault on",
        ] {
            let mut script = script();
            run(&mut script, setup);
            run(
                &mut script,
                "tap 111 240; tap 111 141; wait 15000; expect menu RESULT; expect 5v off; \
                 tap 111 450; expect menu MENU",
            );
        }
        let mut script = script();
        run(
            &mut script,
            "set cable on; tap 111 240; tap 111 141; wait 3000; expect menu RESULT; \
             expect 5v off",
        );
    }

    #[test]
    fn pulling_the_key_during_a_job_ends_it() {
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(&mut script, CONFIRM);
        run(
            &mut script,
            "wait 1500; set yubikey off; wait 500; expect menu RESULT; expect 5v off; \
             expect passkeys 2",
        );
    }

    #[test]
    fn a_dark_screen_forgets_the_yubikey() {
        let mut script = yubikey();
        run(&mut script, PASSKEYS_ROW);
        enter(&mut script, "1234");
        run(
            &mut script,
            "wait 1500; expect menu PASSKEYS; wait 31000; expect backlight 0; expect menu MENU",
        );
    }

    #[test]
    fn a_long_press_toggles_dev_mode_and_reboots() {
        run(
            &mut script(),
            "expect text Dev mode off; press boot 1000; expect dev off; expect boots 1; \
             press boot 3100; wait 1500; expect dev on; expect boots 2; \
             expect text Dev mode ON 192.168.1.42; \
             press boot 3100; wait 1500; expect dev off; expect boots 3",
        );
    }

    #[test]
    fn an_update_switches_5v_off_reboots_and_is_kept() {
        run(
            &mut script(),
            "press boot 3100; wait 1500; press power; wait 100; expect 5v on; \
             update; expect 5v off; wait 1000; expect boots 3; expect image trial; \
             press boot 3100; expect text New image on trial; expect dev on; \
             wait 8000; expect image confirmed; expect boots 3",
        );
    }

    #[test]
    fn an_update_waits_for_5v_to_be_off() {
        run(
            &mut script(),
            "press boot 3100; wait 1500; press power; set stuck-on on; update; wait 5000; \
             expect 5v on; expect boots 2; expect text MAY BE ON; \
             set stuck-on off; wait 3000; expect 5v off; expect boots 3",
        );
    }

    #[test]
    fn an_image_that_does_not_come_up_is_rolled_back() {
        run(
            &mut script(),
            "press boot 3100; wait 1500; set wifi down; update; wait 1000; \
             expect image trial; wait 118000; expect image trial; wait 3000; \
             expect image confirmed; expect boots 4",
        );
    }

    #[test]
    fn a_reset_during_the_trial_rolls_back() {
        run(
            &mut script(),
            "press boot 3100; wait 1500; update; wait 1000; expect image trial; reset; \
             expect image confirmed",
        );
    }

    #[test]
    fn a_stuck_network_task_reboots() {
        run(
            &mut script(),
            "press boot 3100; wait 1500; set net-stuck on; wait 118000; expect boots 2; \
             wait 4000; expect boots 3",
        );
    }

    #[test]
    fn idle_5v_goes_off_after_two_minutes_and_the_board_sleeps() {
        let mut script = script();
        run(
            &mut script,
            "press power; wait 119000; expect 5v on; wait 2000; expect 5v off; \
             expect text 5V off: idle 2 min; expect log IDLE 2 MIN; expect backlight 70",
        );
        // Then as after any other switch-off.
        run(
            &mut script,
            "wait 151000; expect sleep asleep; press power; wait 2000; expect 5v on",
        );
    }

    #[test]
    fn the_computer_using_the_yubikey_restarts_the_idle_time() {
        run(
            &mut script(),
            "press power; wait 100000; computer; wait 100000; expect 5v on; \
             wait 21000; expect 5v off",
        );
    }

    #[test]
    fn a_request_the_yubikey_never_answers_counts_as_idle() {
        run(
            &mut script(),
            "press power; wait 500; set yubikey-mute on; computer; wait 115000; \
             expect 5v on; wait 10000; expect 5v off; expect relayed 1",
        );
    }

    #[test]
    fn a_question_keeps_5v_on_and_the_time_starts_after_it() {
        run(
            &mut script(),
            "press power; wait 115000; computer signin webauthn.io; wait 10000; \
             expect prompt signin webauthn.io; expect 5v on; wait 125000; expect prompt none; \
             expect 5v on; wait 20000; expect 5v off; expect text idle",
        );
    }

    #[test]
    fn a_dongle_in_the_port_is_not_idle() {
        // Past the idle time in all, with no report passing the relay.
        run(
            &mut script(),
            "set dongle on; press power; wait 55000; press power; wait 50000; expect 5v on; \
             wait 20000; expect 5v on",
        );
    }

    #[test]
    fn a_stopped_control_loop_is_switched_off_by_the_pmu() {
        let mut script = script();
        // No pass of the control loop, and so no feed, during a stall.
        run(&mut script, "press power; wait 5000; stall 30000");
        assert!(lock(&script.sim.world).five_volts());
        run(&mut script, "stall 11000");
        assert!(!lock(&script.sim.world).five_volts());
    }

    #[test]
    fn a_jammed_bus_is_switched_off_by_the_pmu() {
        let mut script = script();
        run(
            &mut script,
            "press power; wait 5000; set i2c-dead on; wait 2000; expect 5v on; \
             expect text MAY BE ON; wait 41000; expect 5v off; expect text MAY BE ON; \
             set i2c-dead off; wait 3000; expect text 5V off",
        );
    }

    #[test]
    fn stuck_usb_tasks_switch_5v_off_and_restart() {
        run(
            &mut script(),
            "press power; wait 500; expect 5v on; set usb-stuck on; set yubikey off; \
             wait 14000; expect 5v on; expect boots 1; wait 3000; expect 5v off; \
             expect boots 2",
        );
    }

    #[test]
    fn stuck_usb_tasks_count_also_with_5v_off() {
        run(
            &mut script(),
            "press power; wait 500; press demo; expect 5v off; set usb-stuck on; \
             wait 17000; expect boots 2; wait 60000; expect boots 2",
        );
    }

    #[test]
    fn no_restart_for_usb_while_5v_is_stuck_on() {
        run(
            &mut script(),
            "press power; wait 500; set watchdog-dead on; set stuck-on on; set usb-stuck on; \
             wait 60000; \
             expect 5v on; expect boots 1; expect text MAY BE ON; \
             set stuck-on off; wait 3000; expect 5v off; expect boots 2",
        );
    }

    #[test]
    fn a_stalled_control_loop_is_not_stuck_usb() {
        run(
            &mut script(),
            "press power; wait 500; stall 9000; wait 2000; expect 5v on; expect boots 1",
        );
    }

    #[test]
    fn a_failed_bluetooth_shutdown_restarts_if_the_board_stays_awake() {
        // The button that stops the parking arrives as the shutdown fails.
        run(
            &mut script(),
            "set deinit-fault on; set park-hang on; wait 151000; expect sleep parking; \
             expect boots 1; set park-hang off; press demo; wait 1000; expect boots 2; \
             computer signin webauthn.io; wait 100; expect boots 2",
        );
    }

    #[test]
    fn a_failed_bluetooth_shutdown_does_not_keep_the_board_up() {
        run(
            &mut script(),
            "set deinit-fault on; wait 152000; expect sleep asleep; expect boots 1; \
             press demo; wait 500; expect sleep awake; expect boots 2",
        );
    }

    /// Holds the question's button for long enough, and lets go.
    const HOLD: &str = "down 111 333; wait 3400; up";
    const REFUSE: &str = "tap 111 429";

    /// A key unit with a page asking it things.
    fn companion(lines: &str) -> Script {
        let mut script = script();
        run(&mut script, lines);
        script
    }

    #[test]
    fn the_page_reads_and_sets_what_is_free_without_a_question() {
        companion(
            "companion info; expect companion ok; \
             expect info approval=on range-lock=off wifi=off brightness=auto screen-off=30; \
             expect info battery=62 signal=-55; \
             companion brightness 10; expect companion ok; expect backlight 10; \
             expect question none; expect stored 1; wait 5000; \
             companion screen-off 300; expect companion ok; expect stored 2; \
             companion info; expect companion ok; expect info brightness=10 screen-off=300; \
             reset; expect backlight 10; wait 200000; expect backlight 10; \
             companion brightness 11; expect companion bad-request; \
             companion screen-off 31; expect companion bad-request",
        );
    }

    #[test]
    fn free_settings_are_written_only_when_changed_and_at_most_every_5_s() {
        companion(
            "companion brightness 0; expect companion ok; companion screen-off 30; \
             expect companion ok; expect stored 0; \
             companion brightness 10; expect companion ok; expect stored 1; \
             companion brightness 30; expect companion ok; expect backlight 30; \
             companion brightness 50; expect companion ok; expect stored 1; \
             wait 6000; expect stored 2; reset; expect backlight 50; \
             companion brightness 70; expect stored 3; \
             companion brightness 10; companion brightness 70; wait 6000; expect stored 3",
        );
    }

    #[test]
    fn a_setting_not_yet_written_is_written_before_sleep_or_a_restart() {
        companion(
            "companion brightness 10; companion brightness 30; expect stored 1; \
             hold boot; wait 3500; release boot; wait 1000; expect boots 2; expect stored 2; \
             expect backlight 30",
        );
    }

    #[test]
    fn the_page_cannot_switch_protection_off() {
        companion(
            "companion approval off; expect companion not-allowed; \
             companion range-lock off; expect companion not-allowed; expect question none; \
             companion info; expect companion ok; expect info approval=on",
        );
    }

    #[test]
    fn a_confirmed_change_needs_a_hold_of_three_seconds() {
        let mut script = companion(
            "companion range-lock on; expect companion asking; expect question range-lock; \
             wait 1000; tap 111 333; expect question range-lock; \
             down 111 333; wait 2500; up; expect question range-lock; expect companion nothing",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion ok; expect question none; companion info; expect companion ok; \
             expect info range-lock=on; reset; companion range-lock on; expect companion ok",
        );
    }

    #[test]
    fn approval_is_switched_on_from_the_page() {
        let mut script = script();
        // As stored by someone who switched it off in the menu.
        lock(&script.sim.world).settings.2 = Some(0);
        run(
            &mut script,
            "reset; companion info; expect companion ok; expect info approval=off; \
             companion approval on; expect companion asking; expect question approval; \
             wait 500",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion ok; press power; wait 500; computer signin webauthn.io; \
             expect prompt signin webauthn.io",
        );
    }

    #[test]
    fn wifi_is_set_and_cleared_with_a_hold_each() {
        let mut script = companion(
            "companion wifi home hunter2hunter2; expect companion asking; \
             expect question wifi home; expect wifi none; wait 500",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion ok; expect wifi home hunter2hunter2; companion info; \
             expect companion ok; expect info wifi=on; \
             companion wifi clear; expect companion asking; expect question wifi-clear",
        );
        // It follows another, so it arms after 1 s and not 0.3 s.
        run(&mut script, "wait 400");
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect question wifi-clear; expect wifi home hunter2hunter2",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion ok; expect wifi none; companion wifi clear; expect companion ok; \
             expect question none",
        );
        // Neither the screen's texts nor the logs have the password.
        assert!(!script.text().contains("hunter2"));
        assert!(!script.sim.recent().concat().contains("hunter2"));
        assert!(!script.sim.diagnostics().contains("hunter2"));
    }

    #[test]
    fn what_is_asked_is_what_is_stored() {
        let mut script = companion(
            "companion wifi home; expect companion asking; \
             companion wifi evil; expect companion busy; expect question wifi home; \
             companion brightness 10; expect companion busy; wait 500",
        );
        run(&mut script, HOLD);
        run(&mut script, "expect companion ok; expect wifi home");
    }

    #[test]
    fn a_denial_and_silence_refuse_questions_for_30_s() {
        let mut script = companion("companion wifi home; expect companion asking");
        run(&mut script, REFUSE);
        run(
            &mut script,
            "expect companion denied; expect wifi none; companion range-lock on; \
             expect companion busy; companion brightness 10; expect companion ok; wait 30000; \
             companion range-lock on; expect companion asking; wait 29000; \
             expect question range-lock; wait 1500; expect companion timeout; \
             expect question none; companion range-lock on; expect companion busy; \
             wait 30000; companion range-lock on; expect companion asking",
        );
    }

    #[test]
    fn either_button_denies_and_power_does_not_switch_5v_on() {
        companion(
            "companion wifi home; press power; wait 200; expect companion asking; \
             expect companion denied; expect 5v off; expect question none",
        );
        companion(
            "companion wifi home; press demo; expect companion asking; \
             expect companion denied; expect wifi none",
        );
    }

    #[test]
    fn a_sign_in_wins_and_the_hold_under_way_does_not_answer_it() {
        let mut script = companion(
            "press power; wait 500; companion range-lock on; expect companion asking; \
             expect touch on; wait 500; down 111 333; wait 1000; \
             computer signin webauthn.io; expect companion interrupted; \
             expect question none; expect prompt signin webauthn.io; wait 3000; up; \
             expect prompt signin webauthn.io; \
             companion range-lock on; expect companion busy",
        );
        run(
            &mut script,
            "set touch on; wait 300; expect computer reply; companion range-lock on",
        );
        // An interruption is not a refusal.
        run(&mut script, "expect companion asking; expect bus clean");
    }

    #[test]
    fn nothing_is_asked_during_a_menu_job_or_a_pairing() {
        companion(
            "tap 111 240; tap 111 141; expect menu BUSY; companion wifi home; \
             expect companion busy; companion info; expect companion ok",
        );
        companion(
            "set dongle on; press power; wait 500; expect pairing confirm; set signal -50; \
             companion wifi home; expect companion no-key-unit",
        );
    }

    #[test]
    fn nothing_is_asked_during_an_update_trial() {
        companion(
            "tap 111 240; tap 111 81; tap 111 321; tap 111 387; wait 1500; set wifi down; \
             update; wait 2000; expect image trial; companion wifi home; expect companion busy; \
             expect question none",
        );
    }

    #[test]
    fn a_dropped_link_ends_the_question() {
        for drop in ["drop-link", "set signal none"] {
            let mut script = companion("companion wifi home; expect companion asking");
            run(&mut script, drop);
            run(
                &mut script,
                "wait 100; expect question none; expect companion no-key-unit; \
                 expect companion nothing; expect wifi none",
            );
        }
    }

    #[test]
    fn a_change_that_cannot_be_stored_says_so() {
        let mut script = companion(
            "set store-fault on; companion brightness 10; expect companion store-failed; \
             companion wifi home; expect companion asking; wait 500",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion store-failed; expect wifi none; \
             expect diag LAST ERROR WIFI NOT SAVED",
        );
    }

    #[test]
    fn a_question_lights_the_screen_and_leaves_it_dark_after() {
        let mut script = companion(
            "wait 31000; expect backlight 0; companion range-lock on; expect companion asking; \
             expect backlight 70; wait 31000; expect companion timeout; expect backlight 0",
        );
        // Nor does a setting light a dark screen.
        run(
            &mut script,
            "companion screen-off 300; expect companion ok; expect backlight 0; \
             companion brightness 100; expect companion ok; expect backlight 0",
        );
    }

    #[test]
    fn a_polling_page_neither_lights_the_screen_nor_keeps_the_board_up() {
        let mut script = script();
        for _ in 0..14 {
            run(&mut script, "companion info; wait 9900");
        }
        run(&mut script, "expect backlight 0; expect sleep awake");
        run(
            &mut script,
            "companion info; wait 12000; expect sleep asleep",
        );
    }

    #[test]
    fn a_sleeping_key_unit_is_no_key_unit() {
        companion("wait 152000; expect sleep asleep; companion info; expect companion no-key-unit");
    }

    #[test]
    fn a_polling_page_does_not_keep_5v_on() {
        let mut script = script();
        run(&mut script, "press power; wait 500");
        for _ in 0..13 {
            run(&mut script, "companion info; wait 9900");
        }
        run(&mut script, "expect 5v off");
    }

    #[test]
    fn forgetting_the_dongle_erases_the_network() {
        let mut script = paired();
        run(
            &mut script,
            "companion wifi home; expect companion asking; wait 500",
        );
        run(&mut script, HOLD);
        run(&mut script, "expect wifi home; reset; wait 500");
        run(&mut script, TO_FORGET);
        run(&mut script, HOLD_FORGET);
        run(
            &mut script,
            "expect boots 3; expect paired key off; expect wifi none",
        );
    }

    #[test]
    fn nothing_is_asked_over_a_confirmation_that_is_held() {
        let mut script = paired();
        run(&mut script, TO_FORGET);
        run(
            &mut script,
            "down 111 333; wait 1500; companion wifi home; expect companion busy; \
             expect question none; wait 2000; up; wait 1500; expect boots 2",
        );
        // The same for the YubiKey's reset.
        let mut script = yubikey();
        run(&mut script, RESET_ROW);
        run(
            &mut script,
            "expect menu RESET; companion wifi home; expect companion busy",
        );
    }

    #[test]
    fn the_key_unit_takes_one_request_while_it_asks() {
        companion(
            "companion wifi home; expect key-unit asking; past-dongle wifi evil; \
             expect key-unit busy; past-dongle brightness 10; expect key-unit busy; \
             past-dongle info; expect key-unit busy; expect question wifi home; \
             expect backlight 70",
        );
    }

    #[test]
    fn a_question_that_follows_another_arms_later() {
        let mut script = companion("companion wifi home; expect companion asking; wait 500");
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect companion ok; companion range-lock on; expect companion asking; wait 400",
        );
        run(&mut script, HOLD);
        run(
            &mut script,
            "expect question range-lock; expect companion nothing",
        );
        run(&mut script, HOLD);
        run(&mut script, "expect companion ok");
    }

    #[test]
    fn a_hold_whose_finger_is_lost_does_not_count() {
        companion(
            "companion wifi home; wait 500; down 111 333; wait 1000; touch-lost; wait 3000; \
             expect question wifi home; expect wifi none",
        );
    }

    #[test]
    fn a_setting_not_yet_written_is_written_before_sleep() {
        companion(
            "wait 148000; companion brightness 10; companion brightness 30; expect stored 1; \
             wait 3000; expect sleep asleep; expect stored 2",
        );
    }

    #[test]
    fn a_question_keeps_the_board_up() {
        companion(
            "wait 145000; companion wifi home; expect companion asking; wait 10000; \
             expect sleep awake; expect question wifi home",
        );
    }

    #[test]
    fn a_pairing_refuses_and_interrupts_while_the_link_is_still_up() {
        companion(
            "set link-lags on; set dongle on; press power; wait 500; expect pairing confirm; \
             companion wifi home; expect companion busy",
        );
        companion(
            "set link-lags on; set yubikey off; press power; wait 500; companion wifi home; \
             expect companion asking; set dongle on; wait 500; expect pairing confirm; \
             expect companion interrupted",
        );
    }

    #[test]
    fn a_change_that_could_not_be_stored_is_asked_again() {
        for change in ["approval", "range-lock"] {
            let mut script = script();
            lock(&script.sim.world).settings.2 = Some(0);
            let ask = format!("companion {change} on; expect companion asking; wait 1500");
            run(&mut script, "reset; set store-fault on");
            run(&mut script, &ask);
            run(&mut script, HOLD);
            run(
                &mut script,
                "expect companion store-failed; set store-fault off",
            );
            run(&mut script, &ask);
            run(&mut script, HOLD);
            run(
                &mut script,
                &format!(
                    "expect companion ok; reset; companion info; expect companion ok; \
                     expect info {change}=on"
                ),
            );
        }
    }

    #[test]
    fn a_free_setting_that_could_not_be_stored_is_not_called_stored() {
        let mut script = companion(
            "set store-fault on; companion brightness 10; expect companion store-failed; \
             companion brightness 10; expect companion store-failed; wait 6000; \
             companion brightness 10; expect companion store-failed",
        );
        run(
            &mut script,
            "set store-fault off; wait 6000; expect stored 1; companion brightness 10; \
             expect companion ok; expect stored 1; reset; expect backlight 10",
        );
    }

    #[test]
    fn a_failed_deferred_write_is_tried_again() {
        companion(
            "companion brightness 10; companion brightness 30; expect stored 1; \
             set store-fault on; wait 6000; expect diag LAST ERROR SETTINGS NOT SAVED; \
             set store-fault off; wait 6000; expect stored 2; reset; expect backlight 30",
        );
    }

    #[test]
    fn a_restart_interrupts_the_question_and_a_warning_refuses_one() {
        companion(
            "companion wifi home; expect companion asking; hold boot; wait 3200; \
             expect companion interrupted; release boot",
        );
        companion(
            "set cable on; press power; wait 500; expect text REFUSED; companion wifi home; \
             expect companion busy; expect question none",
        );
    }

    #[test]
    fn rejects_bad_input() {
        let mut script = script();
        for line in ["tap 222 0", "up", "move 1 1", "press reset", "frobnicate"] {
            assert!(script.line(line).is_err(), "{line}");
        }
    }

    /// 5V on with the dongle in the port.
    const PLUG_DONGLE: &str = "set dongle on; press power; wait 500; expect 5v on; \
                               expect pairing confirm";
    const DONGLE_BUTTON: &str = "set dongle-button on; wait 200; set dongle-button off";

    #[test]
    fn pairs_with_a_button_on_both_boards() {
        let mut script = script();
        run(&mut script, "expect paired off");
        run(&mut script, PLUG_DONGLE);
        run(
            &mut script,
            "press power; expect pairing dongle; wait 2000; expect paired off; \
             expect pairing dongle",
        );
        run(&mut script, DONGLE_BUTTON);
        run(
            &mut script,
            "expect paired on; wait 2000; expect pairing paired; expect 5v on; \
             set dongle off; expect 5v off; expect pairing none; expect paired on",
        );
        assert!(!lock(&script.sim.world).link_paused);
        // The menu says so, and the pairing is still there after a restart.
        run(
            &mut script,
            "reset; wait 500; tap 111 240; tap 111 81; wait 500",
        );
        assert!(script.sim.showing_art());
    }

    #[test]
    fn the_dongle_needs_its_button_and_says_when_it_gave_up() {
        let mut script = script();
        run(&mut script, PLUG_DONGLE);
        // Held before the request: it does not count.
        run(
            &mut script,
            "set dongle-button on; press power; wait 31000; expect pairing pairingfailed; \
             expect paired off; set dongle-button off",
        );
        // The side button tries again.
        run(&mut script, "press power; expect pairing dongle");
        run(&mut script, DONGLE_BUTTON);
        run(&mut script, "expect paired on");
    }

    #[test]
    fn unplugging_mid_pairing_fails_it_and_cuts_5v() {
        let mut script = script();
        run(&mut script, PLUG_DONGLE);
        run(
            &mut script,
            "press power; wait 500; set dongle off; expect 5v off; \
             expect pairing pairingfailed; wait 6000; expect pairing none; expect paired off",
        );
    }

    #[test]
    fn unplugging_and_time_cancel_a_pairing_screen() {
        let mut script = script();
        run(&mut script, PLUG_DONGLE);
        assert!(lock(&script.sim.world).link_paused);
        run(
            &mut script,
            "set dongle off; expect 5v off; expect pairing none",
        );
        assert!(!lock(&script.sim.world).link_paused);
        run(&mut script, PLUG_DONGLE);
        run(&mut script, "wait 61000; expect 5v off; expect paired off");
    }

    #[test]
    fn the_side_button_confirms_once_and_cancels_the_exchange() {
        let mut script = script();
        run(&mut script, PLUG_DONGLE);
        // Both ends at once confirm, and do no more than that.
        run(
            &mut script,
            "hold power; hold demo; release power; release demo; expect pairing dongle; \
             expect 5v on; wait 500; press demo; expect 5v off; expect paired off",
        );
    }

    #[test]
    fn a_pairing_that_cannot_be_stored_shows_as_failed() {
        let mut script = script();
        run(&mut script, "set store-fault on");
        run(&mut script, PLUG_DONGLE);
        run(&mut script, "press power; wait 200");
        run(&mut script, DONGLE_BUTTON);
        run(&mut script, "wait 2000; expect pairing pairingfailed");
    }

    #[test]
    fn nothing_is_powered_for_pairing_with_a_cable_in() {
        run(
            &mut script(),
            "set dongle on; set cable on; press power; wait 2000; expect 5v off; \
             expect text REFUSED; expect pairing none",
        );
    }

    /// Scrolls the device screen to its last row and holds the confirmation.
    const TO_FORGET: &str = "tap 111 240; tap 111 81; drag 111 320 111 80; wait 500; \
                             tap 111 393; expect menu FORGET";
    const HOLD_FORGET: &str = "down 111 333; wait 3300; up; wait 1500";

    fn paired() -> Script {
        let mut script = script();
        run(&mut script, PLUG_DONGLE);
        run(&mut script, "press power; wait 200");
        run(&mut script, DONGLE_BUTTON);
        run(
            &mut script,
            "wait 2000; set yubikey on; expect 5v off; wait 500; expect paired on",
        );
        script
    }

    #[test]
    fn forgetting_the_dongle_cuts_the_link_until_paired_again() {
        let mut script = paired();
        run(&mut script, TO_FORGET);
        // A tap is not enough, and cancelling forgets nothing.
        run(&mut script, "tap 111 333; expect menu FORGET; tap 111 417");
        run(&mut script, "expect menu DEVICE; expect paired on");
        run(&mut script, "tap 111 393; expect menu FORGET");
        run(&mut script, HOLD_FORGET);
        run(
            &mut script,
            "expect boots 2; expect paired key off; expect paired dongle on; \
             press power; wait 500; expect 5v on; computer; expect computer error; \
             expect computer nothing; expect relayed 0; press power; expect 5v off",
        );
        // Still forgotten after a restart; pairing by cable brings it back.
        run(&mut script, "reset; wait 500; expect paired key off");
        run(&mut script, PLUG_DONGLE);
        run(&mut script, "press power; wait 200");
        run(&mut script, DONGLE_BUTTON);
        run(&mut script, "wait 2000; expect paired on");
    }

    #[test]
    fn a_pairing_that_cannot_be_forgotten_stays() {
        let mut script = paired();
        run(&mut script, "set store-fault on");
        run(&mut script, TO_FORGET);
        run(&mut script, HOLD_FORGET);
        run(
            &mut script,
            "expect menu DEVICE; expect boots 1; expect paired on; \
             expect text Pairing not forgotten",
        );
        assert!(!lock(&script.sim.world).link_paused);
    }

    #[test]
    fn an_image_on_trial_does_not_forget() {
        let mut script = paired();
        run(
            &mut script,
            "set wifi down; tap 111 240; tap 111 81; tap 111 321; tap 111 387; wait 1000; \
             update; wait 1500; expect image trial",
        );
        run(&mut script, TO_FORGET);
        run(&mut script, HOLD_FORGET);
        run(&mut script, "expect image trial; expect paired on");
    }

    /// 5V on, the YubiKey open to the computer.
    /// The first reply answers the key unit's own `INIT`: broadcasts all go back.
    const RELAYING: &str = "press power; wait 200; expect computer reply; expect computer nothing";
    /// On the YubiKey: what allows a request.
    const TOUCH: &str = "set touch on; wait 300";
    const DENY: &str = "tap 111 430";

    fn relaying() -> Script {
        let mut script = script();
        run(&mut script, RELAYING);
        script
    }

    /// 5V off, then the menu's activity screen.
    const TO_ACTIVITY: &str =
        "press power; expect 5v off; tap 111 240; tap 111 261; expect menu ACTIVITY";

    #[test]
    fn the_activity_log_says_how_each_request_ended() {
        let mut script = relaying();
        run(
            &mut script,
            "expect activity none; computer signin webauthn.io",
        );
        run(&mut script, TOUCH);
        run(&mut script, "computer register github.com");
        run(&mut script, DENY);
        run(
            &mut script,
            "computer register github.com; wait 3000; computer signin example.com; wait 31000; \
             wait 3000; computer preflight webauthn.io; computer signin b.example; \
             computer cancel",
        );
        run(
            &mut script,
            "expect activity signin b.example cancelled / signin example.com timeout / \
             register github.com refused / register github.com denied / \
             signin webauthn.io succeeded",
        );
        run(&mut script, TO_ACTIVITY);
        // Kept until the restart, and no longer.
        run(&mut script, "reset; wait 500; expect activity none");
    }

    #[test]
    fn a_question_cut_off_by_the_power_button_is_logged_as_denied() {
        let mut script = relaying();
        run(
            &mut script,
            "computer signin webauthn.io; press power; expect 5v off; \
             expect activity signin webauthn.io denied",
        );
        let mut script = relaying();
        run(
            &mut script,
            "computer signin webauthn.io; set yubikey off; wait 500; \
             expect activity signin webauthn.io cancelled",
        );
    }

    /// Without a restart, so that the wipe is its own.
    #[test]
    fn forgetting_the_dongle_wipes_the_activity_log() {
        let mut script = paired();
        run(&mut script, RELAYING);
        run(&mut script, "computer signin webauthn.io");
        run(&mut script, TOUCH);
        run(
            &mut script,
            "press power; expect 5v off; expect activity signin webauthn.io succeeded; \
             set store-fault on",
        );
        run(&mut script, TO_FORGET);
        run(&mut script, HOLD_FORGET);
        run(&mut script, "expect boots 1; expect activity none");
    }

    #[test]
    fn a_sign_in_is_shown_until_the_key_is_touched() {
        let mut script = relaying();
        run(&mut script, "expect touch off; computer signin webauthn.io");
        run(
            &mut script,
            "expect prompt signin webauthn.io; expect touch on; expect keepalives; \
             expect computer nothing; expect relayed 1; wait 5000; expect keepalives; \
             expect prompt signin webauthn.io",
        );
        run(&mut script, TOUCH);
        run(
            &mut script,
            "expect prompt none; expect relayed 1; expect computer reply; expect touch off; \
             expect 5v on; expect activity signin webauthn.io succeeded",
        );
    }

    #[test]
    fn deny_stops_the_key_and_silence_times_out() {
        let mut script = relaying();
        run(&mut script, "computer register github.com");
        run(&mut script, "expect prompt register github.com");
        run(&mut script, DENY);
        // The request and its `CANCEL`.
        run(
            &mut script,
            "expect computer denied; expect computer nothing; expect prompt none; \
             expect relayed 2; expect 5v on",
        );
        run(
            &mut script,
            "expect computer nothing; expect activity register github.com denied",
        );
        run(
            &mut script,
            "wait 3000; computer register github.com; wait 31000; expect computer timeout; \
             expect prompt none; expect computer nothing; expect relayed 4",
        );
    }

    /// The touch lands before the `CANCEL` does: nothing of it reaches the
    /// computer, and the log does not call it denied.
    #[test]
    fn a_touch_as_deny_is_tapped_is_not_passed_on() {
        let mut script = relaying();
        run(
            &mut script,
            "set signs-first on; computer signin webauthn.io",
        );
        run(&mut script, DENY);
        run(
            &mut script,
            "wait 500; expect prompt none; expect activity signin webauthn.io unsent",
        );
        run(
            &mut script,
            "expect computer denied; expect computer nothing",
        );
    }

    #[test]
    fn a_request_does_not_idle_5v_off_while_it_waits() {
        let mut script = relaying();
        run(
            &mut script,
            "wait 115000; computer signin webauthn.io; wait 25000; expect 5v on; \
             expect prompt signin webauthn.io",
        );
        run(&mut script, TOUCH);
        run(&mut script, "expect computer reply; expect 5v on");
    }

    #[test]
    fn nothing_is_asked_for_a_moment_after_a_denial() {
        let mut script = relaying();
        run(&mut script, "computer signin webauthn.io");
        run(&mut script, DENY);
        run(
            &mut script,
            "expect computer denied; computer signin webauthn.io; expect computer denied; \
             expect prompt none; computer reset; expect computer denied; expect relayed 2; \
             wait 3000; computer reset; expect prompt reset",
        );
    }

    #[test]
    fn either_end_of_the_side_button_denies_and_switches_5v_off() {
        for end in ["power", "demo"] {
            let mut script = relaying();
            run(
                &mut script,
                &format!(
                    "computer signin webauthn.io; press {end}; expect computer denied; \
                     expect 5v off; expect computer nothing; expect bus clean"
                ),
            );
        }
    }

    #[test]
    fn requests_that_keep_coming_cannot_keep_5v_on() {
        let mut script = relaying();
        run(
            &mut script,
            "computer signin a.example; computer cancel; computer signin b.example; \
             press power; expect 5v off; expect bus clean",
        );
    }

    #[test]
    fn a_second_request_is_told_busy() {
        let mut script = relaying();
        run(
            &mut script,
            "computer signin webauthn.io; computer signin evil.example; expect computer busy; \
             expect prompt signin webauthn.io; expect relayed 1",
        );
    }

    #[test]
    fn a_key_that_leaves_during_a_question_is_switched_off_with_touch_held() {
        run(
            &mut relaying(),
            "computer signin webauthn.io; expect touch on; set yubikey off; expect 5v off; \
             expect bus clean",
        );
    }

    #[test]
    fn a_silent_pre_flight_does_not_ask() {
        run(
            &mut relaying(),
            "computer preflight webauthn.io; expect prompt none; expect relayed 1; \
             expect computer reply",
        );
    }

    #[test]
    fn the_computer_can_cancel_and_the_key_can_leave() {
        let mut script = relaying();
        run(
            &mut script,
            "computer signin webauthn.io; computer cancel; expect computer cancelled; \
             expect prompt none; computer signin webauthn.io; set yubikey off; \
             expect computer error; expect prompt none; expect 5v off",
        );
    }

    #[test]
    fn nothing_is_asked_with_5v_off() {
        run(
            &mut script(),
            "computer signin webauthn.io; expect computer error; expect prompt none; \
             expect 5v off; expect relayed 0",
        );
    }

    #[test]
    fn approval_can_be_switched_off_in_the_menu_and_stays_off() {
        let mut script = script();
        run(&mut script, "tap 111 240; tap 111 81; tap 111 381; reset");
        run(&mut script, RELAYING);
        run(
            &mut script,
            "computer signin webauthn.io; expect prompt none; expect relayed 1; \
             set touch on; wait 300; expect computer reply",
        );
    }

    /// The range lock switched on in the menu, then 5V on for the computer.
    const RANGE_LOCKED: &str = "tap 111 240; tap 111 81; drag 111 321 111 81; tap 111 327; \
         tap 111 450; tap 111 450; expect menu closed; press power; wait 1000; expect 5v on; \
         expect computer reply";

    #[test]
    fn the_range_lock_refuses_the_computer_until_the_dongle_is_back() {
        let mut script = script();
        run(&mut script, RANGE_LOCKED);
        assert_eq!(lock(&script.sim.world).range_lock, Some(1));
        run(
            &mut script,
            "computer signin webauthn.io; expect prompt signin webauthn.io; \
             set signal -90; wait 2000; expect prompt signin webauthn.io; \
             wait 2000; expect prompt none; expect computer denied; expect 5v on; \
             computer signin webauthn.io; expect computer error; expect prompt none; \
             set signal -75; wait 4000; computer signin webauthn.io; expect computer error; \
             set signal -60; wait 100; computer signin webauthn.io; \
             expect prompt signin webauthn.io; set signal none; wait 100; \
             expect prompt none; expect computer denied; \
             expect log OUT OF RANGE / LINK DOWN / IN RANGE / OUT OF RANGE",
        );
    }

    #[test]
    fn the_range_lock_is_off_unless_switched_on() {
        let mut script = relaying();
        run(
            &mut script,
            "set signal -100; wait 5000; computer signin webauthn.io; \
             expect prompt signin webauthn.io",
        );
    }

    #[test]
    fn diagnostics_say_that_the_dongle_is_out_of_range() {
        run(
            &mut script(),
            "tap 111 240; tap 111 81; drag 111 321 111 81; tap 111 327; tap 111 450; \
             set signal -90; wait 4000; expect diag LINK UP -90 DBM OUT OF RANGE; \
             set signal -60; wait 100; expect diag LINK UP -60 DBM BATTERY",
        );
    }

    #[test]
    fn a_link_that_came_back_unseen_needs_a_strong_signal_again() {
        let mut script = script();
        run(&mut script, RANGE_LOCKED);
        run(
            &mut script,
            "set signal -75; wait 100; drop-link; computer signin webauthn.io; \
             expect computer error; expect prompt none; wait 5000; \
             computer signin webauthn.io; expect computer error; \
             expect log OUT OF RANGE; set signal -60; wait 100; \
             computer signin webauthn.io; expect prompt signin webauthn.io",
        );
    }

    const ASLEEP: &str = "wait 152000; expect sleep asleep";

    #[test]
    fn sleeps_two_minutes_after_the_screen_goes_dark() {
        run(
            &mut script(),
            "wait 1000; expect light active; wait 148000; expect backlight 0; \
             expect sleep awake; expect adc on; wait 3000; expect sleep asleep; \
             expect 5v off; expect adc off; expect light standby; expect touch off; \
             expect boots 1",
        );
    }

    #[test]
    fn use_puts_sleep_off() {
        run(
            &mut script(),
            "wait 100000; press boot; wait 140000; expect sleep awake; wait 15000; \
             expect sleep asleep",
        );
    }

    #[test]
    fn touch_and_boot_do_not_wake() {
        let mut script = script();
        run(&mut script, ASLEEP);
        run(
            &mut script,
            "tap 111 240; expect sleep asleep; press boot; expect sleep asleep; expect boots 1",
        );
    }

    #[test]
    fn either_end_wakes_and_switches_5v_on_and_holding_it_is_not_a_second_click() {
        for end in ["power", "demo"] {
            let mut script = script();
            run(&mut script, ASLEEP);
            run(
                &mut script,
                &format!(
                    "hold {end}; wait 3000; expect sleep awake; expect boots 2; expect 5v on; \
                     release {end}; wait 500; expect 5v on; press {end}; expect 5v off"
                ),
            );
            // And it sleeps again.
            run(&mut script, ASLEEP);
        }
    }

    #[test]
    fn a_wake_by_gpio12_with_the_port_powered_is_refused() {
        let mut script = script();
        run(&mut script, ASLEEP);
        run(
            &mut script,
            "set cable on; expect sleep asleep; press power; wait 2000; expect boots 2; \
             expect 5v off; expect text REFUSED",
        );
    }

    #[test]
    fn a_button_held_through_boot_is_not_a_click() {
        run(
            &mut script(),
            "hold power; reset; wait 1000; expect 5v off; release power; press power; expect 5v on",
        );
    }

    #[test]
    fn the_dongle_refuses_while_the_board_sleeps() {
        let mut script = script();
        run(&mut script, ASLEEP);
        run(
            &mut script,
            "computer; expect computer error; expect sleep asleep; expect relayed 0",
        );
    }

    #[test]
    fn a_touch_or_a_button_stops_the_parking() {
        let mut script = script();
        run(
            &mut script,
            "set park-hang on; wait 151000; expect sleep parking; computer; \
             expect computer error; tap 111 240; expect sleep awake; expect menu closed; \
             expect backlight 70; wait 151000; expect sleep parking; press demo; \
             expect sleep awake; expect 5v on; expect boots 1",
        );
    }

    #[test]
    fn a_link_that_does_not_park_is_slept_through() {
        run(
            &mut script(),
            "set park-hang on; wait 151000; expect sleep parking; wait 55000; \
             expect sleep parking; wait 10000; expect sleep asleep",
        );
    }

    #[test]
    fn a_powered_port_keeps_the_board_awake() {
        let mut script = script();
        run(
            &mut script,
            "set cable on; wait 200000; expect sleep awake; set cable off; wait 3000; \
             expect sleep asleep",
        );
    }

    #[test]
    fn a_cable_or_a_silent_pmu_while_parking_stops_it() {
        for fault in ["cable", "i2c-dead"] {
            let mut script = script();
            run(
                &mut script,
                "set park-hang on; wait 151000; expect sleep parking",
            );
            run(&mut script, &format!("set {fault} on; expect sleep awake"));
            run(&mut script, "wait 200000; expect sleep awake");
        }
    }

    #[test]
    fn unconfirmed_5v_never_sleeps() {
        run(
            &mut script(),
            "press power; set watchdog-dead on; set stuck-on on; press power; wait 400000; \
             expect 5v on; \
             expect sleep awake; set stuck-on off; wait 200000; expect 5v off; \
             expect sleep asleep",
        );
    }

    #[test]
    fn neither_5v_nor_developer_mode_sleeps() {
        run(
            &mut script(),
            "press power; wait 110000; expect 5v on; expect sleep awake",
        );
        run(
            &mut script(),
            "hold boot; wait 4000; release boot; expect dev on; wait 400000; expect sleep awake",
        );
    }

    /// Paired, 5V on and the YubiKey ready.
    fn live() -> Script {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; press power; wait 500; expect 5v on; \
             expect scene idle",
        );
        assert!(script.sim.showing_art());
        script
    }

    #[test]
    fn a_registration_runs_through_the_scenes() {
        let mut script = live();
        run(
            &mut script,
            "computer register webauthn.io; expect prompt register webauthn.io; expect scene none; \
             wait 3000; expect prompt register webauthn.io; set touch on; \
             expect scene done; wait 3000; expect scene idle",
        );
    }

    #[test]
    fn traffic_shows_relaying_and_only_a_touched_success_shows_done() {
        let mut script = live();
        run(
            &mut script,
            "computer preflight webauthn.io; expect scene relaying; wait 2000; expect scene idle; \
             computer signin webauthn.io; tap 111 430; expect scene relaying; wait 2000; \
             expect scene idle",
        );
    }

    #[test]
    fn a_missing_or_distant_dongle_shows_searching() {
        let mut script = live();
        run(
            &mut script,
            "set signal none; expect scene searching; set signal -55; expect scene idle; \
             companion range-lock on; wait 1000; expect question range-lock; down 111 333; wait 3400; up; \
             wait 500; expect question none; expect scene idle; \
             set signal -90; wait 5000; expect scene searching",
        );
    }

    #[test]
    fn whatever_is_wrong_keeps_the_status_text() {
        for wrong in [
            "set battery 3400; wait 4000",
            "set adc-fault on; wait 2000",
            "set store-fault on; companion brightness 50; wait 500",
            "set yubikey off; press side; set boost-fault on; wait 2000; expect text 5V FAULT",
            "set stuck-on on; press side; wait 500; expect text MAY BE ON",
            "set cable on; press side; press side; expect text REFUSED",
            "set yubikey off; press side; wait 31000; expect text no device",
        ] {
            let mut script = live();
            run(&mut script, wrong);
            // The message says which failed.
            assert_eq!(script.sim.live_scene(), None, "{wrong}");
            assert!(!script.sim.showing_art(), "{wrong}");
        }
    }

    #[test]
    fn at_rest_the_home_screen_shows_idle_or_searching() {
        for off in ["press side", "set yubikey off; wait 500"] {
            let mut script = live();
            run(&mut script, off);
            run(&mut script, "expect 5v off; expect scene idle");
            assert!(script.sim.showing_art(), "{off}");
            run(
                &mut script,
                "set signal none; wait 200; expect scene searching; set signal -55; \
                 wait 200; expect scene idle",
            );
        }
    }

    #[test]
    fn the_home_screen_goes_dark_wakes_and_opens_the_menu() {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; wait 500; expect scene idle; wait 31000; \
             expect backlight 0; expect scene none; tap 111 240; expect backlight 70; \
             expect menu closed; expect scene idle; tap 111 240; expect menu MENU; \
             expect scene none",
        );
        run(&mut script, "wait 160000; expect sleep asleep");
    }

    #[test]
    fn developer_mode_that_could_not_start_is_not_hidden_by_the_art() {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; set wifi off; press boot 3500; wait 2000; \
             expect text Dev mode failed; expect scene none",
        );
        assert!(!script.sim.showing_art());
    }

    #[test]
    fn an_unpaired_key_unit_says_how_to_pair() {
        let mut script = script();
        run(
            &mut script,
            "wait 500; expect scene none; expect text Pair: side button, then plug in the dongle",
        );
        assert!(!script.sim.showing_art());
    }

    #[test]
    fn no_scene_without_a_pairing_or_a_yubikey_that_answers() {
        for setup in [
            "press power",
            "set paired on; reset; set yubikey-mute on; press power",
            "set paired on; reset; set yubikey off; press power",
        ] {
            let mut script = script();
            run(&mut script, setup);
            run(&mut script, "wait 1000; expect 5v on; expect scene none");
            assert!(!script.sim.showing_art(), "{setup}");
        }
    }

    #[test]
    fn no_scene_while_an_update_is_on_trial() {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; press boot 3500; wait 2000; update; wait 2000; \
             expect image trial; press power; wait 500; expect 5v on; expect scene none; \
             wait 15000; expect image confirmed; expect scene idle",
        );
    }

    #[test]
    fn developer_modes_address_is_on_the_device_screen() {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; press boot 3500; wait 2000; expect scene idle; \
             tap 111 240; tap 111 81",
        );
        assert_eq!(
            script.sim.info().address,
            Some(std::net::Ipv4Addr::new(192, 168, 1, 42))
        );
    }

    #[test]
    fn a_dongle_in_the_port_shows_pairing_not_a_scene() {
        let mut script = script();
        run(
            &mut script,
            "set paired on; reset; set dongle on; press power; wait 500; \
             expect pairing confirm; expect scene none",
        );
    }
}
