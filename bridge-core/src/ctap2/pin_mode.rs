//! PIN on key: what the key unit changes between the computer and the YubiKey
//! so that the PIN is typed on the key unit
//! (`.planning/decisions/2026-12-31-pin-on-key-amendment.md`). Section numbers
//! without "CTAP" are that document's.
//!
//! The computer is told that the key verifies its user itself (`uv`) and is
//! offered no token. A request that needs verification gets a
//! `pinUvAuthParam` made with a token that never leaves the key unit.
//! Everything else, `clientPIN` included, passes unchanged, and so does every
//! reply but `getInfo`'s.
//!
//! Pure functions on the data of `CTAPHID_CBOR` messages: a request is command
//! byte first, a response status byte first.
//!
//! - [`rewrite_get_info`] decides whether the mode applies to a YubiKey.
//! - [`PinMode::check`] says whether a request needs verification.
//! - [`PinMode::rewrite`] authenticates it with a [`Token`] from
//!   [`Client::pin_token`](super::Client::pin_token), asked for with
//!   [`PinMode::info`], [`Need::permissions`] and [`Need::rp_id`].
//!
//! Maps that are read have to be canonical (CTAP 2.1 section 8): keys in
//! order, their integers and lengths in the shortest form, which together rule
//! out duplicate keys. Nothing read or copied may be of indefinite length,
//! tagged or a `break` on its own.

use minicbor::decode::Decoder;

use super::cbor::{self, Full, Invalid, Writer};
use super::{Info, Permissions, Token};
use crate::approval::Operation;

/// What `getInfo` offers, sections 4 and 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// `uv` without `clientPin`.
    A,
    /// `uv` and `clientPin`: for a browser that cannot do without it. It can
    /// then fall back to its own PIN box.
    B,
}

/// The profile to build. The browser test (bead fido-link-81j.3) settles it,
/// and this is the one place to change.
pub const PROFILE: Profile = Profile::A;

const MAKE_CREDENTIAL: u8 = 0x01;
const GET_ASSERTION: u8 = 0x02;

const GET_INFO_VERSIONS: u64 = 0x01;
const GET_INFO_OPTIONS: u64 = 0x04;
const GET_INFO_MAX_MSG_SIZE: u64 = 0x05;

/// Options that promise something only a token on the computer could do
/// (section 3).
const NEED_A_TOKEN: [&str; 5] = [
    "pinUvAuthToken",
    "credMgmt",
    "credentialMgmtPreview",
    "authnrCfg",
    "setMinPINLength",
];
/// Taken off `maxMsgSize`: what a rewritten request may grow by, and a little.
const HEADROOM: u64 = 40;
/// What every authenticator accepts (CTAP 2.1 section 6.4).
const MIN_MSG_SIZE: u64 = 1024;

const UNSIGNED: u8 = 0;
const TEXT: u8 = 3;

/// A YubiKey that PIN mode applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinMode {
    info: Info,
    make_cred_uv_not_rqd: bool,
}

/// What a request needs verification for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Need<'a> {
    /// [`Operation::Register`] or [`Operation::SignIn`].
    pub operation: Operation,
    /// The relying party ID, as the computer sent it.
    pub rp_id: &'a str,
    pub client_data_hash: [u8; 32],
}

impl Need<'_> {
    /// What to ask the token for, and nothing more.
    pub fn permissions(&self) -> Permissions {
        match self.operation {
            Operation::Register => Permissions::MAKE_CREDENTIAL,
            _ => Permissions::GET_ASSERTION,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check<'a> {
    /// Nothing to do with PIN mode.
    Forward,
    /// Hold it until the PIN is known, then [`PinMode::rewrite`] it.
    Verify(Need<'a>),
    /// A `makeCredential` or `getAssertion` that cannot be read. Refuse it:
    /// the YubiKey might read it differently.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewriteError {
    /// [`PinMode::check`] does not ask for this request to be verified.
    NotToBeVerified,
    /// It no longer fits the YubiKey or the buffer: answer
    /// [`Status::REQUEST_TOO_LARGE`](super::Status::REQUEST_TOO_LARGE).
    TooLarge,
}

impl From<Invalid> for RewriteError {
    fn from(_: Invalid) -> Self {
        Self::NotToBeVerified
    }
}

impl From<Full> for RewriteError {
    fn from(_: Full) -> Self {
        Self::TooLarge
    }
}

/// Calls `entry` with the encoded key and value of every entry of `map`, which
/// has to be exactly one definite map, with keys of the major type `keys` in
/// canonical order and form.
fn walk<'a, E: From<Invalid>>(
    map: &'a [u8],
    keys: u8,
    mut entry: impl FnMut(&'a [u8], &'a [u8]) -> Result<(), E>,
) -> Result<(), E> {
    let mut d = Decoder::new(map);
    let len = d.map().map_err(Invalid::from)?.ok_or(Invalid)?;
    let mut previous: Option<&[u8]> = None;
    for _ in 0..len {
        let key = item(&mut d)?;
        let value = item(&mut d)?;
        let ordered = previous.is_none_or(|p| (p.len(), p) < (key.len(), key));
        // Only the shortest form makes equal keys equal bytes.
        if key.first().map(|head| head >> 5) != Some(keys) || !shortest(key) || !ordered {
            return Err(Invalid.into());
        }
        previous = Some(key);
        entry(key, value)?;
    }
    if d.position() != map.len() {
        return Err(Invalid.into());
    }
    Ok(())
}

/// The integer or length at the front of `item` is written as short as it can
/// be.
fn shortest(item: &[u8]) -> bool {
    let Some((&head, rest)) = item.split_first() else {
        return false;
    };
    let (bytes, least) = match head & 0x1f {
        0..=23 => return true,
        24 => (1, 24),
        25 => (2, 0x100),
        26 => (4, 0x1_0000),
        27 => (8, 0x1_0000_0000),
        _ => return false,
    };
    rest.get(..bytes)
        .is_some_and(|argument| argument.iter().fold(0u64, |n, &b| n << 8 | u64::from(b)) >= least)
}

/// The next item as it is encoded, all of it well formed. Not `Decoder::skip`,
/// which takes a `break` for an item.
fn item<'a>(d: &mut Decoder<'a>) -> Result<&'a [u8], Invalid> {
    let from = d.position();
    let mut at = from;
    // Items still to pass over: what an array or map holds is added.
    let mut pending = 1u64;
    while pending > 0 {
        pending -= 1;
        let head = *d.input().get(at).ok_or(Invalid)?;
        at += 1;
        let (major, info) = (head >> 5, head & 0x1f);
        let argument = match info {
            0..=23 => u64::from(info),
            24..=27 => {
                let end = at + (1 << (info - 24));
                let bytes = d.input().get(at..end).ok_or(Invalid)?;
                at = end;
                bytes.iter().fold(0, |n, &b| n << 8 | u64::from(b))
            }
            // Reserved, indefinite length, or `break`.
            _ => return Err(Invalid),
        };
        match major {
            // A string's bytes, which have to be UTF-8 in a text string.
            2 | 3 => {
                let len = usize::try_from(argument).map_err(|_| Invalid)?;
                let end = at.checked_add(len).ok_or(Invalid)?;
                let bytes = d.input().get(at..end).ok_or(Invalid)?;
                if major == 3 {
                    core::str::from_utf8(bytes).map_err(|_| Invalid)?;
                }
                at = end;
            }
            4 => pending = pending.checked_add(argument).ok_or(Invalid)?,
            5 => {
                let items = argument.checked_mul(2).ok_or(Invalid)?;
                pending = pending.checked_add(items).ok_or(Invalid)?;
            }
            // CTAP2 has no tags.
            6 => return Err(Invalid),
            _ => {}
        }
    }
    d.set_position(at);
    d.input().get(from..at).ok_or(Invalid)
}

fn uint(item: &[u8]) -> Result<u64, Invalid> {
    Ok(Decoder::new(item).u64()?)
}

fn text(item: &[u8]) -> Result<&str, Invalid> {
    Ok(Decoder::new(item).str()?)
}

fn boolean(item: &[u8]) -> Result<bool, Invalid> {
    Ok(Decoder::new(item).bool()?)
}

/// Writes into `out` what the computer is told instead of the YubiKey's
/// `getInfo` response, and returns its length (section 3). `out` needs room for
/// 4 bytes more than `response`.
///
/// `None` if the mode does not apply: pass the response on unchanged, and every
/// request too. That is a YubiKey without a PIN, with built-in verification of
/// its own or with a forced PIN change, and a response that does not parse.
pub fn rewrite_get_info(
    profile: Profile,
    response: &[u8],
    out: &mut [u8],
) -> Option<(PinMode, usize)> {
    let (&0, body) = response.split_first()? else {
        return None;
    };
    let info = Info::parse(body).ok()?;
    // `uv: false` is built-in verification too, only not set up.
    if info.client_pin != Some(true)
        || info.uv.is_some()
        || info.force_pin_change
        || info.protocol.is_none()
    {
        return None;
    }
    let (status, rest) = out.split_first_mut()?;
    *status = 0;
    let mut mode = PinMode {
        info,
        make_cred_uv_not_rqd: false,
    };
    let len = cbor::encode(rest, |e| {
        let mut members = 0;
        walk::<Invalid>(body, UNSIGNED, |_, _| {
            members += 1;
            Ok(())
        })
        .map_err(|_| Full)?;
        e.map(members)?;
        walk::<Invalid>(body, UNSIGNED, |key, value| {
            cbor::raw(e, key).map_err(|_| Invalid)?;
            match uint(key)? {
                GET_INFO_VERSIONS => write_versions(e, value),
                GET_INFO_OPTIONS => write_options(e, value, profile, &mut mode),
                GET_INFO_MAX_MSG_SIZE => write_max_msg_size(e, value, info.max_msg_size),
                _ => cbor::raw(e, value).map_err(|_| Invalid),
            }
        })
        .map_err(|_| Full)
    })
    .ok()?;
    Some((mode, 1 + len))
}

/// Without `FIDO_2_1`, which requires `pinUvAuthToken` where there is `uv`.
fn write_versions(e: &mut Writer<'_>, versions: &[u8]) -> Result<(), Invalid> {
    let mut d = Decoder::new(versions);
    let len = d.array()?.ok_or(Invalid)?;
    let from = d.position();
    let mut kept = 0;
    for _ in 0..len {
        kept += u64::from(d.str()? != "FIDO_2_1");
    }
    e.array(kept).map_err(|_| Invalid)?;
    d.set_position(from);
    for _ in 0..len {
        let version = item(&mut d)?;
        if text(version)? != "FIDO_2_1" {
            cbor::raw(e, version).map_err(|_| Invalid)?;
        }
    }
    Ok(())
}

fn write_options(
    e: &mut Writer<'_>,
    options: &[u8],
    profile: Profile,
    mode: &mut PinMode,
) -> Result<(), Invalid> {
    let keep = |name: &str| {
        !NEED_A_TOKEN.contains(&name) && (profile == Profile::B || name != "clientPin")
    };
    // `uv` itself, which is not there yet.
    let mut len = 1;
    walk::<Invalid>(options, TEXT, |key, value| {
        let name = text(key)?;
        if name == "makeCredUvNotRqd" {
            mode.make_cred_uv_not_rqd = boolean(value)?;
        }
        len += u64::from(keep(name));
        Ok(())
    })?;
    e.map(len).map_err(|_| Invalid)?;

    let uv = |e: &mut Writer<'_>| -> Result<(), Invalid> {
        e.str("uv")
            .and_then(|e| e.bool(true))
            .map_err(|_| Invalid)?;
        Ok(())
    };
    let mut added = false;
    walk::<Invalid>(options, TEXT, |key, value| {
        let name = text(key)?;
        // Canonical order: shorter first.
        if !added && (name.len(), name) > (2, "uv") {
            uv(e)?;
            added = true;
        }
        if keep(name) {
            cbor::raw(e, key).map_err(|_| Invalid)?;
            cbor::raw(e, value).map_err(|_| Invalid)?;
        }
        Ok(())
    })?;
    if !added {
        uv(e)?;
    }
    Ok(())
}

fn write_max_msg_size(e: &mut Writer<'_>, value: &[u8], size: u64) -> Result<(), Invalid> {
    match size.checked_sub(HEADROOM) {
        Some(less) if less >= MIN_MSG_SIZE => {
            e.u64(less).map_err(|_| Invalid)?;
            Ok(())
        }
        // Left as it is: `rewrite` refuses what no longer fits.
        _ => cbor::raw(e, value).map_err(|_| Invalid),
    }
}

/// Where `makeCredential` and `getAssertion` keep what matters here.
struct Layout {
    client_data_hash: u64,
    options: u64,
    auth_param: u64,
    protocol: u64,
}

const MAKE_CREDENTIAL_LAYOUT: Layout = Layout {
    client_data_hash: 0x01,
    options: 0x07,
    auth_param: 0x08,
    protocol: 0x09,
};

const GET_ASSERTION_LAYOUT: Layout = Layout {
    client_data_hash: 0x02,
    options: 0x05,
    auth_param: 0x06,
    protocol: 0x07,
};

/// What is read from a request.
struct Parsed<'a> {
    operation: Operation,
    layout: Layout,
    parameters: &'a [u8],
    rp_id: &'a str,
    client_data_hash: [u8; 32],
    has_auth_param: bool,
    uv: bool,
    rk: bool,
}

fn parse<'a>(command: u8, parameters: &'a [u8]) -> Result<Parsed<'a>, Invalid> {
    let (operation, layout) = match command {
        MAKE_CREDENTIAL => (Operation::Register, MAKE_CREDENTIAL_LAYOUT),
        _ => (Operation::SignIn, GET_ASSERTION_LAYOUT),
    };
    let mut rp_id = None;
    let mut client_data_hash = None;
    let (mut has_auth_param, mut uv, mut rk) = (false, false, false);
    walk::<Invalid>(parameters, UNSIGNED, |key, value| {
        let key = uint(key)?;
        if key == layout.client_data_hash {
            client_data_hash = Some(cbor::byte_array(&mut Decoder::new(value))?);
        } else if key == layout.auth_param {
            Decoder::new(value).bytes()?;
            has_auth_param = true;
        } else if key == layout.options {
            walk::<Invalid>(value, TEXT, |name, value| {
                match text(name)? {
                    "uv" => uv = boolean(value)?,
                    "rk" => rk = boolean(value)?,
                    _ => {}
                }
                Ok(())
            })?;
        } else if command == MAKE_CREDENTIAL && key == 0x02 {
            // `PublicKeyCredentialRpEntity`.
            walk::<Invalid>(value, TEXT, |name, value| {
                if text(name)? == "id" {
                    rp_id = Some(text(value)?);
                }
                Ok(())
            })?;
        } else if command == GET_ASSERTION && key == 0x01 {
            rp_id = Some(text(value)?);
        }
        Ok(())
    })?;
    Ok(Parsed {
        operation,
        layout,
        parameters,
        rp_id: rp_id.ok_or(Invalid)?,
        client_data_hash: client_data_hash.ok_or(Invalid)?,
        has_auth_param,
        uv,
        rk,
    })
}

impl PinMode {
    /// The YubiKey's own `getInfo`, which a token is asked for with.
    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Whether this request needs verification (section 5). `request` is the
    /// whole reassembled message.
    pub fn check<'a>(&self, request: &'a [u8]) -> Check<'a> {
        match request.split_first() {
            None => Check::Invalid,
            Some((&command @ (MAKE_CREDENTIAL | GET_ASSERTION), parameters)) => {
                match parse(command, parameters) {
                    Err(Invalid) => Check::Invalid,
                    Ok(parsed) if self.needs_verification(&parsed) => Check::Verify(Need {
                        operation: parsed.operation,
                        rp_id: parsed.rp_id,
                        client_data_hash: parsed.client_data_hash,
                    }),
                    Ok(_) => Check::Forward,
                }
            }
            Some(_) => Check::Forward,
        }
    }

    fn needs_verification(&self, request: &Parsed<'_>) -> bool {
        // With a `pinUvAuthParam` the `uv` option does not count (CTAP 2.1
        // sections 6.1.2 and 6.2.2).
        if request.has_auth_param {
            return false;
        }
        // A YubiKey with a PIN refuses these registrations unverified.
        request.uv
            || (request.operation == Operation::Register
                && (request.rk || !self.make_cred_uv_not_rqd))
    }

    /// Writes into `out` the request for the YubiKey and returns its length:
    /// without the `uv` option, with `pinUvAuthParam` and its protocol, and all
    /// else byte for byte. At most 38 bytes longer than `request`: the two
    /// members take 37, and one more if the map then needs a longer header.
    ///
    /// On an error nothing in `out` is to be sent.
    pub fn rewrite(
        &self,
        request: &[u8],
        token: &Token,
        out: &mut [u8],
    ) -> Result<usize, RewriteError> {
        let (&command @ (MAKE_CREDENTIAL | GET_ASSERTION), parameters) =
            request.split_first().ok_or(RewriteError::NotToBeVerified)?
        else {
            return Err(RewriteError::NotToBeVerified);
        };
        let parsed = parse(command, parameters)?;
        if !self.needs_verification(&parsed) {
            return Err(RewriteError::NotToBeVerified);
        }
        let (first, rest) = out.split_first_mut().ok_or(RewriteError::TooLarge)?;
        *first = command;
        let len = 1 + write_request(rest, &parsed, token)?;
        if len as u64 > self.info.max_msg_size {
            return Err(RewriteError::TooLarge);
        }
        Ok(len)
    }
}

fn write_request(
    out: &mut [u8],
    request: &Parsed<'_>,
    token: &Token,
) -> Result<usize, RewriteError> {
    let layout = &request.layout;
    let tag = token.authenticate(&[&request.client_data_hash]);

    // `options` goes if `uv` was all it held. A protocol number without a
    // parameter meant nothing and is replaced.
    let mut len = 2;
    let mut options_len = 0;
    walk::<Invalid>(request.parameters, UNSIGNED, |key, value| {
        let key = uint(key)?;
        if key == layout.options {
            walk::<Invalid>(value, TEXT, |name, _| {
                options_len += u64::from(text(name)? != "uv");
                Ok(())
            })?;
            len += u64::from(options_len > 0);
        } else {
            len += u64::from(key != layout.protocol);
        }
        Ok(())
    })?;

    let written = cbor::encode(out, |e| {
        let auth = |e: &mut Writer<'_>| -> Result<(), Full> {
            e.u64(layout.auth_param)?.bytes(tag.as_bytes())?;
            e.u64(layout.protocol)?.u8(token.protocol().number())?;
            Ok(())
        };
        e.map(len)?;
        let mut added = false;
        walk::<Invalid>(request.parameters, UNSIGNED, |key, value| {
            let number = uint(key)?;
            if !added && number > layout.auth_param {
                auth(e).map_err(|_| Invalid)?;
                added = true;
            }
            if number == layout.protocol {
                return Ok(());
            }
            if number != layout.options {
                cbor::raw(e, key).map_err(|_| Invalid)?;
                return cbor::raw(e, value).map_err(|_| Invalid);
            }
            if options_len == 0 {
                return Ok(());
            }
            cbor::raw(e, key).map_err(|_| Invalid)?;
            e.map(options_len).map_err(|_| Invalid)?;
            walk::<Invalid>(value, TEXT, |name, value| {
                if text(name)? != "uv" {
                    cbor::raw(e, name).map_err(|_| Invalid)?;
                    cbor::raw(e, value).map_err(|_| Invalid)?;
                }
                Ok(())
            })
        })
        // The request was read in full above, so only room can be missing.
        .map_err(|_| Full)?;
        if !added {
            auth(e)?;
        }
        Ok(())
    })?;
    Ok(written)
}
