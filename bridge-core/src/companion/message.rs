//! The messages' bytes.

use core::fmt;

use super::{Message, MAX_LEN, VERSION};

pub const MAX_SSID_LEN: usize = 32;
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 63;
/// Longest firmware version in [`Info`].
pub const MAX_VERSION_LEN: usize = 32;

const GET_INFO: u8 = 0x01;
const SET_BRIGHTNESS: u8 = 0x02;
const SET_SCREEN_OFF: u8 = 0x03;
const APPROVAL_ON: u8 = 0x10;
const RANGE_LOCK_ON: u8 = 0x11;
const SET_WIFI: u8 = 0x12;
const CLEAR_WIFI: u8 = 0x13;
const APPROVAL_OFF: u8 = 0x20;
const RANGE_LOCK_OFF: u8 = 0x21;

const FLAG_APPROVAL: u8 = 1;
const FLAG_RANGE_LOCK: u8 = 2;
const FLAG_WIFI: u8 = 4;
const NO_BATTERY: u8 = 0xff;
const NO_RSSI: i8 = 127;

/// A network name and password that the key unit can show and use: printable
/// ASCII, a name of 1 to [`MAX_SSID_LEN`], and either no password or one of
/// [`MIN_PASSWORD_LEN`] to [`MAX_PASSWORD_LEN`].
///
/// `Debug` leaves the password out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Wifi {
    ssid: [u8; MAX_SSID_LEN],
    ssid_len: usize,
    password: [u8; MAX_PASSWORD_LEN],
    password_len: usize,
}

fn printable(text: &[u8]) -> bool {
    text.iter().all(|b| (b' '..=b'~').contains(b))
}

impl Wifi {
    pub fn new(ssid: &[u8], password: &[u8]) -> Option<Self> {
        let password_ok = password.is_empty() || password.len() >= MIN_PASSWORD_LEN;
        if ssid.is_empty() || !password_ok || !printable(ssid) || !printable(password) {
            return None;
        }
        let mut wifi = Self {
            ssid: [0; MAX_SSID_LEN],
            ssid_len: ssid.len(),
            password: [0; MAX_PASSWORD_LEN],
            password_len: password.len(),
        };
        wifi.ssid.get_mut(..ssid.len())?.copy_from_slice(ssid);
        wifi.password
            .get_mut(..password.len())?
            .copy_from_slice(password);
        Some(wifi)
    }

    pub fn ssid(&self) -> &str {
        // Printable ASCII.
        core::str::from_utf8(&self.ssid[..self.ssid_len]).unwrap_or_default()
    }

    /// Empty for an open network.
    pub fn password(&self) -> &str {
        core::str::from_utf8(&self.password[..self.password_len]).unwrap_or_default()
    }
}

impl fmt::Debug for Wifi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wifi")
            .field("ssid", &self.ssid())
            .finish_non_exhaustive()
    }
}

/// What the page asks. Each operation is a variant of its own: there is no
/// writing of a setting by name.
// No allocator to box the larger variant with.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    GetInfo,
    /// Percent, or 0 for automatic.
    SetBrightness(u8),
    /// Seconds without input before the screen goes dark.
    SetScreenOff(u16),
    ApprovalOn,
    RangeLockOn,
    SetWifi(Wifi),
    ClearWifi,
    /// Only at the key unit: answered [`Status::NotAllowed`].
    ApprovalOff,
    /// Only at the key unit: answered [`Status::NotAllowed`].
    RangeLockOff,
}

impl Request {
    pub fn operation(&self) -> u8 {
        match self {
            Self::GetInfo => GET_INFO,
            Self::SetBrightness(_) => SET_BRIGHTNESS,
            Self::SetScreenOff(_) => SET_SCREEN_OFF,
            Self::ApprovalOn => APPROVAL_ON,
            Self::RangeLockOn => RANGE_LOCK_ON,
            Self::SetWifi(_) => SET_WIFI,
            Self::ClearWifi => CLEAR_WIFI,
            Self::ApprovalOff => APPROVAL_OFF,
            Self::RangeLockOff => RANGE_LOCK_OFF,
        }
    }

    pub fn encode(&self, id: u16) -> Message {
        let mut out = Writer::new();
        out.header(id, self.operation());
        match self {
            Self::SetBrightness(percent) => out.byte(*percent),
            Self::SetScreenOff(seconds) => out.bytes(&seconds.to_be_bytes()),
            Self::SetWifi(wifi) => {
                out.counted(wifi.ssid().as_bytes());
                out.counted(wifi.password().as_bytes());
            }
            _ => {}
        }
        out.0
    }
}

/// Why a request cannot be read, and what to answer it with. The ID and
/// operation are 0 if it was too short to have them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub id: u16,
    pub operation: u8,
    pub status: Status,
}

/// Version, ID, operation and the rest.
pub(super) fn header(message: &[u8]) -> Option<(u8, u16, u8, &[u8])> {
    match message {
        [version, hi, lo, operation, rest @ ..] => {
            Some((*version, u16::from_be_bytes([*hi, *lo]), *operation, rest))
        }
        _ => None,
    }
}

fn counted(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&len, rest) = bytes.split_first()?;
    let len = usize::from(len);
    Some((rest.get(..len)?, &rest[len..]))
}

pub fn decode_request(message: &[u8]) -> Result<(u16, Request), Refused> {
    let Some((version, id, operation, body)) = header(message) else {
        return Err(Refused {
            id: 0,
            operation: 0,
            status: Status::BadRequest,
        });
    };
    let refused = |status| Refused {
        id,
        operation,
        status,
    };
    if version != VERSION {
        return Err(refused(Status::Unsupported));
    }
    let empty = |request| body.is_empty().then_some(request);
    let request = match operation {
        GET_INFO => empty(Request::GetInfo),
        SET_BRIGHTNESS => match body {
            &[percent @ 0..=100] => Some(Request::SetBrightness(percent)),
            _ => None,
        },
        SET_SCREEN_OFF => body
            .try_into()
            .ok()
            .map(|b| Request::SetScreenOff(u16::from_be_bytes(b))),
        APPROVAL_ON => empty(Request::ApprovalOn),
        RANGE_LOCK_ON => empty(Request::RangeLockOn),
        SET_WIFI => counted(body).and_then(|(ssid, rest)| {
            let (password, rest) = counted(rest)?;
            let wifi = Wifi::new(ssid, password)?;
            rest.is_empty().then_some(Request::SetWifi(wifi))
        }),
        CLEAR_WIFI => empty(Request::ClearWifi),
        APPROVAL_OFF => empty(Request::ApprovalOff),
        RANGE_LOCK_OFF => empty(Request::RangeLockOff),
        _ => return Err(refused(Status::Unsupported)),
    };
    match request {
        Some(request) => Ok((id, request)),
        None => Err(refused(Status::BadRequest)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    /// Not the last answer: a question is on the key unit.
    Asking = 1,
    Denied = 2,
    TimedOut = 3,
    Interrupted = 4,
    Busy = 5,
    NotAllowed = 6,
    BadRequest = 7,
    Unsupported = 8,
    StoreFailed = 9,
    NoKeyUnit = 10,
}

impl Status {
    pub const ALL: [Self; 11] = [
        Self::Ok,
        Self::Asking,
        Self::Denied,
        Self::TimedOut,
        Self::Interrupted,
        Self::Busy,
        Self::NotAllowed,
        Self::BadRequest,
        Self::Unsupported,
        Self::StoreFailed,
        Self::NoKeyUnit,
    ];

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.get(usize::from(code)).copied()
    }
}

/// What the key unit says about itself and its settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub approval: bool,
    pub range_lock: bool,
    /// Whether a network is stored. Neither its name nor password can be read.
    pub wifi_set: bool,
    pub battery_percent: Option<u8>,
    pub rssi_dbm: Option<i8>,
    /// Percent, or 0 for automatic.
    pub brightness: u8,
    pub screen_off_s: u16,
    version: [u8; MAX_VERSION_LEN],
    version_len: usize,
}

impl Info {
    /// Everything off and unknown, with the firmware's version, cut at
    /// [`MAX_VERSION_LEN`].
    pub fn new(version: &str) -> Self {
        let mut len = version.len().min(MAX_VERSION_LEN);
        while !version.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0; MAX_VERSION_LEN];
        bytes[..len].copy_from_slice(&version.as_bytes()[..len]);
        Self {
            approval: false,
            range_lock: false,
            wifi_set: false,
            battery_percent: None,
            rssi_dbm: None,
            brightness: 0,
            screen_off_s: 0,
            version: bytes,
            version_len: len,
        }
    }

    pub fn version(&self) -> &str {
        core::str::from_utf8(&self.version[..self.version_len]).unwrap_or_default()
    }

    fn decode(body: &[u8]) -> Option<Self> {
        let [flags, battery, rssi, brightness, hi, lo, rest @ ..] = body else {
            return None;
        };
        let (version, rest) = counted(rest)?;
        if !rest.is_empty() || version.len() > MAX_VERSION_LEN {
            return None;
        }
        let rssi = i8::from_be_bytes([*rssi]);
        Some(Self {
            approval: flags & FLAG_APPROVAL != 0,
            range_lock: flags & FLAG_RANGE_LOCK != 0,
            wifi_set: flags & FLAG_WIFI != 0,
            battery_percent: Some(*battery).filter(|&b| b != NO_BATTERY),
            rssi_dbm: Some(rssi).filter(|&r| r != NO_RSSI),
            brightness: *brightness,
            screen_off_s: u16::from_be_bytes([*hi, *lo]),
            ..Self::new(core::str::from_utf8(version).ok()?)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The request's.
    pub id: u16,
    pub operation: u8,
    pub status: Status,
    /// With the `Ok` to [`Request::GetInfo`], and only then.
    pub info: Option<Info>,
}

impl Answer {
    /// An answer to `request` without a body.
    pub fn new(id: u16, operation: u8, status: Status) -> Self {
        Self {
            id,
            operation,
            status,
            info: None,
        }
    }

    pub fn info(id: u16, info: Info) -> Self {
        Self {
            info: Some(info),
            ..Self::new(id, GET_INFO, Status::Ok)
        }
    }

    pub fn encode(&self) -> Message {
        let mut out = Writer::new();
        out.header(self.id, self.operation);
        out.byte(self.status as u8);
        if let Some(info) = &self.info {
            let flag = |set, flag| if set { flag } else { 0 };
            out.byte(
                flag(info.approval, FLAG_APPROVAL)
                    | flag(info.range_lock, FLAG_RANGE_LOCK)
                    | flag(info.wifi_set, FLAG_WIFI),
            );
            out.byte(info.battery_percent.unwrap_or(NO_BATTERY));
            out.bytes(&info.rssi_dbm.unwrap_or(NO_RSSI).to_be_bytes());
            out.byte(info.brightness);
            out.bytes(&info.screen_off_s.to_be_bytes());
            out.counted(info.version().as_bytes());
        }
        out.0
    }
}

impl From<Refused> for Answer {
    fn from(refused: Refused) -> Self {
        Self::new(refused.id, refused.operation, refused.status)
    }
}

/// `None` if it is not an answer of this version.
pub fn decode_answer(message: &[u8]) -> Option<Answer> {
    let (version, id, operation, rest) = header(message)?;
    let (&status, body) = rest.split_first()?;
    let status = Status::from_code(status)?;
    if version != VERSION {
        return None;
    }
    let info = if operation == GET_INFO && status == Status::Ok {
        Some(Info::decode(body)?)
    } else if body.is_empty() {
        None
    } else {
        return None;
    };
    Some(Answer {
        id,
        operation,
        status,
        info,
    })
}

struct Writer(Message);

// The longest message, a `SetWifi`, is 101 bytes.
const _: () = assert!(4 + 1 + MAX_SSID_LEN + 1 + MAX_PASSWORD_LEN <= MAX_LEN);
const _: () = assert!(5 + 7 + MAX_VERSION_LEN <= MAX_LEN);

impl Writer {
    fn new() -> Self {
        Self(Message {
            bytes: [0; MAX_LEN],
            len: 0,
        })
    }

    fn header(&mut self, id: u16, operation: u8) {
        self.byte(VERSION);
        self.bytes(&id.to_be_bytes());
        self.byte(operation);
    }

    fn byte(&mut self, byte: u8) {
        self.bytes(&[byte]);
    }

    fn counted(&mut self, bytes: &[u8]) {
        // Each is far shorter than 255.
        self.byte(bytes.len() as u8);
        self.bytes(bytes);
    }

    /// The assertions above say that everything fits.
    fn bytes(&mut self, bytes: &[u8]) {
        let end = self.0.len + bytes.len();
        self.0.bytes[self.0.len..end].copy_from_slice(bytes);
        self.0.len = end;
    }
}
