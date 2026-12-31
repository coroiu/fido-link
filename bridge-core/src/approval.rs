//! Which requests from the computer the user has to approve before they reach
//! the authenticator, read from a whole, reassembled message.
//!
//! What can make a credential or a signature with the user's presence, or
//! erase them, asks: CTAP2 `authenticatorMakeCredential`,
//! `authenticatorGetAssertion` and `authenticatorReset`, and U2F register and
//! authenticate. A short list of what cannot passes without asking. Everything
//! else is [`Class::Unsupported`]: a command not known here might do either.
//!
//! One of those requests that cannot be read is [`Class::Invalid`], not passed
//! on: the authenticator might read it differently.

use minicbor::decode::Decoder;

use crate::ctap2::cbor::{text_map, uint_map, Invalid};

/// `authenticatorMakeCredential`, CTAP 2.1 section 6.1.
const MAKE_CREDENTIAL: u8 = 0x01;
/// `authenticatorGetAssertion`, section 6.2.
const GET_ASSERTION: u8 = 0x02;
/// `authenticatorReset`, section 6.6.
const RESET: u8 = 0x07;
/// The commands that pass: `getInfo`, `clientPIN`, `getNextAssertion`,
/// `selection`, and the management commands the PIN protects
/// (`bioEnrollment`, `credentialManagement`, `largeBlobs`, `config`, and the
/// preview forms of the first two).
const PASSED: [u8; 10] = [0x04, 0x06, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x40, 0x41];

/// U2F raw message instructions.
const U2F_REGISTER: u8 = 0x01;
const U2F_AUTHENTICATE: u8 = 0x02;
const U2F_VERSION: u8 = 0x03;
/// `P1` of an authentication: only asks whether the key handle is known.
const CHECK_ONLY: u8 = 0x07;
/// Challenge and application parameter.
const APP_ID_END: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Register,
    SignIn,
    /// Erases every credential.
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site<'a> {
    /// The relying party ID, as the computer sent it.
    RpId(&'a str),
    /// U2F only names the site by the hash of its application ID.
    AppIdHash(&'a [u8; 32]),
    /// The authenticator as a whole.
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class<'a> {
    Forward,
    Ask(Operation, Site<'a>),
    Invalid,
    Unsupported,
}

/// The data of a `CTAPHID_CBOR` message: the command byte and its parameters.
///
/// Two requests with these commands pass: a `getAssertion` with `up` false,
/// which platforms send ahead of the real one and which proves no presence, and
/// either with an empty `pinUvAuthParam`, which only asks for a touch to pick an
/// authenticator and always ends in an error (step 1 of sections 6.1.2 and
/// 6.2.2).
pub fn ctap2(data: &[u8]) -> Class<'_> {
    let Some((&command, parameters)) = data.split_first() else {
        return Class::Invalid;
    };
    let read = match command {
        MAKE_CREDENTIAL => make_credential(parameters),
        GET_ASSERTION => get_assertion(parameters),
        RESET => return Class::Ask(Operation::Reset, Site::Key),
        _ if PASSED.contains(&command) => return Class::Forward,
        _ => return Class::Unsupported,
    };
    read.unwrap_or(Class::Invalid)
}

fn make_credential(parameters: &[u8]) -> Result<Class<'_>, Invalid> {
    let mut rp_id = None;
    let mut probe = false;
    uint_map(&mut Decoder::new(parameters), |key, d| {
        match key {
            0x02 => text_map(d, |name, d| {
                if name != "id" {
                    return Ok(false);
                }
                if rp_id.replace(d.str()?).is_some() {
                    return Err(Invalid);
                }
                Ok(true)
            })?,
            0x08 => probe = d.bytes()?.is_empty(),
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    let rp_id = rp_id.ok_or(Invalid)?;
    Ok(if probe {
        Class::Forward
    } else {
        Class::Ask(Operation::Register, Site::RpId(rp_id))
    })
}

fn get_assertion(parameters: &[u8]) -> Result<Class<'_>, Invalid> {
    let mut rp_id = None;
    let mut up = None;
    let mut probe = false;
    uint_map(&mut Decoder::new(parameters), |key, d| {
        match key {
            0x01 => rp_id = Some(d.str()?),
            0x05 => text_map(d, |name, d| {
                if name != "up" {
                    return Ok(false);
                }
                if up.replace(d.bool()?).is_some() {
                    return Err(Invalid);
                }
                Ok(true)
            })?,
            0x06 => probe = d.bytes()?.is_empty(),
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    let rp_id = rp_id.ok_or(Invalid)?;
    Ok(if probe || up == Some(false) {
        Class::Forward
    } else {
        Class::Ask(Operation::SignIn, Site::RpId(rp_id))
    })
}

/// The data of a `CTAPHID_MSG` message: a U2F request APDU. Only `VERSION`
/// and a check-only authentication pass; registering and every other
/// authentication ask. Anything else, another class byte included, is not U2F
/// and is refused: a YubiKey also takes CTAP2 requests wrapped in APDUs.
pub fn u2f(data: &[u8]) -> Class<'_> {
    let [class, instruction, p1, _, rest @ ..] = data else {
        return Class::Invalid;
    };
    if *class != 0 {
        return Class::Unsupported;
    }
    let operation = match (*instruction, *p1) {
        (U2F_REGISTER, _) => Operation::Register,
        (U2F_AUTHENTICATE, CHECK_ONLY) => return Class::Forward,
        (U2F_AUTHENTICATE, _) => Operation::SignIn,
        (U2F_VERSION, _) => return Class::Forward,
        _ => return Class::Unsupported,
    };
    // Extended length, as CTAPHID uses it, or short.
    let body = match rest {
        [0, high, low, body @ ..] => body.get(..usize::from(u16::from_be_bytes([*high, *low]))),
        [length, body @ ..] => body.get(..usize::from(*length)),
        [] => None,
    };
    let app_id = body
        .and_then(|b| b.get(APP_ID_END - 32..APP_ID_END))
        .and_then(|b| b.try_into().ok());
    match app_id {
        Some(app_id) => Class::Ask(operation, Site::AppIdHash(app_id)),
        None => Class::Invalid,
    }
}
