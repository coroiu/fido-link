//! Which requests from the computer the user has to approve before they reach
//! the authenticator, read from a whole, reassembled message.
//!
//! What can make a credential or a signature with the user's presence asks:
//! CTAP2 `authenticatorMakeCredential` and `authenticatorGetAssertion`, and
//! U2F register and authenticate. What cannot passes without asking.
//!
//! One of those requests that cannot be read is [`Class::Invalid`], not passed
//! on: the authenticator might read it differently.

use minicbor::decode::Decoder;

use crate::ctap2::cbor::{text_map, uint_map, Invalid};

/// `authenticatorMakeCredential`, CTAP 2.1 section 6.1.
const MAKE_CREDENTIAL: u8 = 0x01;
/// `authenticatorGetAssertion`, section 6.2.
const GET_ASSERTION: u8 = 0x02;

/// U2F raw message instructions.
const U2F_REGISTER: u8 = 0x01;
const U2F_AUTHENTICATE: u8 = 0x02;
/// `P1` of an authentication: only asks whether the key handle is known.
const CHECK_ONLY: u8 = 0x07;
/// `P1` of an authentication that signs without user presence.
const NO_PRESENCE: u8 = 0x08;
/// Challenge and application parameter.
const APP_ID_END: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Register,
    SignIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site<'a> {
    /// The relying party ID, as the computer sent it.
    RpId(&'a str),
    /// U2F only names the site by the hash of its application ID.
    AppIdHash(&'a [u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class<'a> {
    Forward,
    Ask(Operation, Site<'a>),
    Invalid,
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
        return Class::Forward;
    };
    let read = match command {
        MAKE_CREDENTIAL => make_credential(parameters),
        GET_ASSERTION => get_assertion(parameters),
        _ => return Class::Forward,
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

/// The data of a `CTAPHID_MSG` message: a U2F request APDU. The class byte is
/// not looked at.
pub fn u2f(data: &[u8]) -> Class<'_> {
    let [_, instruction, p1, _, rest @ ..] = data else {
        return Class::Forward;
    };
    let operation = match (*instruction, *p1) {
        (U2F_REGISTER, _) => Operation::Register,
        (U2F_AUTHENTICATE, CHECK_ONLY | NO_PRESENCE) => return Class::Forward,
        (U2F_AUTHENTICATE, _) => Operation::SignIn,
        _ => return Class::Forward,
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
