//! The operations.

use minicbor::decode::Decoder;
use zeroize::Zeroize;

use super::cbor::{self, Full, Invalid, Writer};
use super::credential::{self, CredentialError};
use super::pin::{CryptoError, Point, SharedSecret, PADDED_PIN_LEN};
use super::{
    Credential, CredentialId, CredentialsMetadata, Error, Info, Permissions, Pin, PinError,
    PinHash, Protocol, Rp, Status, Token, Transport,
};
use crate::link::Entropy;

/// Buffer for the longest request made here. Within the 1024 bytes every
/// authenticator accepts (section 8).
pub const REQUEST_LEN: usize = 512;

const CLIENT_PIN: u8 = 0x06;
const GET_INFO: u8 = 0x04;
const RESET: u8 = 0x07;
const CREDENTIAL_MANAGEMENT: u8 = 0x0a;
const CREDENTIAL_MANAGEMENT_PREVIEW: u8 = 0x41;

const GET_PIN_RETRIES: u8 = 0x01;
const GET_KEY_AGREEMENT: u8 = 0x02;
const SET_PIN: u8 = 0x03;
const CHANGE_PIN: u8 = 0x04;
const GET_PIN_TOKEN: u8 = 0x05;
const GET_TOKEN_WITH_PERMISSIONS: u8 = 0x09;

const GET_CREDS_METADATA: u8 = 0x01;
const ENUMERATE_RPS_BEGIN: u8 = 0x02;
const ENUMERATE_RPS_NEXT: u8 = 0x03;
const ENUMERATE_CREDENTIALS_BEGIN: u8 = 0x04;
const ENUMERATE_CREDENTIALS_NEXT: u8 = 0x05;
const DELETE_CREDENTIAL: u8 = 0x06;

/// More entries than any authenticator stores: a larger count is nonsense.
const MAX_ENTRIES: u64 = 1024;

/// COSE algorithm identifier of the key agreement keys (section 6.5.6).
const ECDH_ES_HKDF_256: i8 = -25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinRetries {
    pub retries: u64,
    /// No more PINs are accepted until the YubiKey is power cycled.
    pub power_cycle_needed: bool,
}

impl<E> From<Full> for Error<E> {
    fn from(_: Full) -> Self {
        Self::TooLong
    }
}

impl<E> From<Invalid> for Error<E> {
    fn from(_: Invalid) -> Self {
        Self::Malformed
    }
}

impl<E> From<CryptoError> for Error<E> {
    fn from(error: CryptoError) -> Self {
        match error {
            CryptoError::Invalid => Self::Malformed,
            CryptoError::Entropy => Self::EntropyUnavailable,
        }
    }
}

impl<E> From<CredentialError> for Error<E> {
    fn from(error: CredentialError) -> Self {
        match error {
            CredentialError::Invalid => Self::Malformed,
            CredentialError::TooLong => Self::TooLong,
        }
    }
}

/// Writes the command byte and the parameters into `buffer`.
fn request(
    buffer: &mut [u8],
    command: u8,
    parameters: impl FnOnce(&mut Writer<'_>) -> Result<(), Full>,
) -> Result<usize, Full> {
    let (first, rest) = buffer.split_first_mut().ok_or(Full)?;
    *first = command;
    Ok(1 + cbor::encode(rest, parameters)?)
}

fn cose_key(e: &mut Writer<'_>, point: &Point) -> Result<(), Full> {
    e.map(5)?;
    e.u8(1)?.u8(2)?;
    e.u8(3)?.i8(ECDH_ES_HKDF_256)?;
    e.i8(-1)?.u8(1)?;
    e.i8(-2)?.bytes(&point.x)?;
    e.i8(-3)?.bytes(&point.y)?;
    Ok(())
}

fn parse_cose_key(d: &mut Decoder<'_>) -> Result<Point, Invalid> {
    let (mut kty, mut curve, mut x, mut y) = (None, None, None, None);
    for _ in 0..d.map()?.ok_or(Invalid)? {
        match d.i64()? {
            1 => kty = Some(d.i64()?),
            -1 => curve = Some(d.i64()?),
            -2 => x = Some(cbor::byte_array(d)?),
            -3 => y = Some(cbor::byte_array(d)?),
            _ => d.skip()?,
        }
    }
    match (kty, curve, x, y) {
        (Some(2), Some(1), Some(x), Some(y)) => Ok(Point { x, y }),
        _ => Err(Invalid),
    }
}

/// A ciphertext and its length. The longest is a padded PIN after an IV.
struct Encrypted {
    bytes: [u8; 16 + PADDED_PIN_LEN],
    len: usize,
}

impl Encrypted {
    fn new(
        secret: &SharedSecret,
        plaintext: &[u8],
        entropy: &mut impl Entropy,
    ) -> Result<Self, CryptoError> {
        let mut bytes = [0; 16 + PADDED_PIN_LEN];
        let len = secret.encrypt(plaintext, &mut bytes, entropy)?;
        Ok(Self { bytes, len })
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Talks to one authenticator. Every method is one or more transactions.
pub struct Client<T, R> {
    transport: T,
    entropy: R,
    buffer: [u8; REQUEST_LEN],
}

impl<T: Transport, R: Entropy> Client<T, R> {
    pub fn new(transport: T, entropy: R) -> Self {
        Self {
            transport,
            entropy,
            buffer: [0; REQUEST_LEN],
        }
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Sends the first `len` bytes of the buffer and hands the response's CBOR
    /// to `parse`.
    fn send<O>(
        &mut self,
        len: usize,
        parse: impl FnOnce(&[u8]) -> Result<O, Error<T::Error>>,
    ) -> Result<O, Error<T::Error>> {
        let result = self
            .transport
            .transact(&self.buffer[..len], |response| {
                match response.split_first() {
                    Some((0, body)) => parse(body),
                    Some((&status, _)) => Err(Error::Status(Status(status))),
                    None => Err(Error::Malformed),
                }
            })
            .map_err(Error::Transport);
        // Nothing in a request is readable without the shared secret, but
        // there is no reason to keep it.
        self.buffer.zeroize();
        result?
    }

    pub fn get_info(&mut self) -> Result<Info, Error<T::Error>> {
        self.buffer[0] = GET_INFO;
        self.send(1, |body| Ok(Info::parse(body)?))
    }

    /// Back to factory state (section 6.6). Destroys every credential.
    pub fn reset(&mut self) -> Result<(), Error<T::Error>> {
        self.buffer[0] = RESET;
        self.send(1, |_| Ok(()))
    }

    pub fn pin_retries(&mut self, info: &Info) -> Result<PinRetries, Error<T::Error>> {
        let protocol = pin_protocol(info)?;
        let len = request(&mut self.buffer, CLIENT_PIN, |e| {
            // CTAP 2.0 requires the protocol here too.
            e.map(2)?;
            e.u8(1)?.u8(protocol.number())?;
            e.u8(2)?.u8(GET_PIN_RETRIES)?;
            Ok(())
        })?;
        self.send(len, |body| {
            let (mut retries, mut power_cycle_needed) = (None, false);
            cbor::uint_map(&mut Decoder::new(body), |key, d| {
                match key {
                    0x03 => retries = Some(d.u64()?),
                    0x04 => power_cycle_needed = d.bool()?,
                    _ => return Ok(false),
                }
                Ok(true)
            })?;
            Ok(PinRetries {
                retries: retries.ok_or(Error::Malformed)?,
                power_cycle_needed,
            })
        })
    }

    /// Gets the authenticator's key and derives a secret with a new one of
    /// ours.
    fn key_agreement(
        &mut self,
        protocol: Protocol,
    ) -> Result<(Point, SharedSecret), Error<T::Error>> {
        let len = request(&mut self.buffer, CLIENT_PIN, |e| {
            e.map(2)?;
            e.u8(1)?.u8(protocol.number())?;
            e.u8(2)?.u8(GET_KEY_AGREEMENT)?;
            Ok(())
        })?;
        let peer = self.send(len, |body| {
            let mut peer = None;
            cbor::uint_map(&mut Decoder::new(body), |key, d| {
                if key != 0x01 {
                    return Ok(false);
                }
                peer = Some(parse_cose_key(d)?);
                Ok(true)
            })?;
            peer.ok_or(Error::Malformed)
        })?;
        Ok(SharedSecret::encapsulate(
            protocol,
            &peer,
            &mut self.entropy,
        )?)
    }

    /// Sets the first PIN. To replace one, use [`change_pin`](Self::change_pin).
    pub fn set_pin(&mut self, info: &Info, new: Pin<'_>) -> Result<(), Error<T::Error>> {
        check_new_pin(info, &new)?;
        let protocol = pin_protocol(info)?;
        let (public, secret) = self.key_agreement(protocol)?;
        let mut padded = new.padded();
        let new_enc = Encrypted::new(&secret, &padded, &mut self.entropy);
        padded.zeroize();
        let new_enc = new_enc?;
        let tag = secret.authenticate(&[new_enc.as_bytes()]);
        let len = request(&mut self.buffer, CLIENT_PIN, |e| {
            e.map(5)?;
            e.u8(1)?.u8(protocol.number())?;
            e.u8(2)?.u8(SET_PIN)?;
            e.u8(3)?;
            cose_key(e, &public)?;
            e.u8(4)?.bytes(tag.as_bytes())?;
            e.u8(5)?.bytes(new_enc.as_bytes())?;
            Ok(())
        })?;
        self.send(len, |_| Ok(()))
    }

    /// Replaces the PIN. Invalidates all tokens. A wrong `current` uses up a
    /// try.
    pub fn change_pin(
        &mut self,
        info: &Info,
        current: &PinHash,
        new: Pin<'_>,
    ) -> Result<(), Error<T::Error>> {
        check_new_pin(info, &new)?;
        let protocol = pin_protocol(info)?;
        let (public, secret) = self.key_agreement(protocol)?;
        let mut padded = new.padded();
        let new_enc = Encrypted::new(&secret, &padded, &mut self.entropy);
        padded.zeroize();
        let new_enc = new_enc?;
        let hash_enc = Encrypted::new(&secret, &current.0, &mut self.entropy)?;
        let tag = secret.authenticate(&[new_enc.as_bytes(), hash_enc.as_bytes()]);
        let len = request(&mut self.buffer, CLIENT_PIN, |e| {
            e.map(6)?;
            e.u8(1)?.u8(protocol.number())?;
            e.u8(2)?.u8(CHANGE_PIN)?;
            e.u8(3)?;
            cose_key(e, &public)?;
            e.u8(4)?.bytes(tag.as_bytes())?;
            e.u8(5)?.bytes(new_enc.as_bytes())?;
            e.u8(6)?.bytes(hash_enc.as_bytes())?;
            Ok(())
        })?;
        self.send(len, |_| Ok(()))
    }

    /// Proves the PIN and gets a token. A wrong PIN uses up a try.
    ///
    /// Without [`Info::pin_uv_auth_token`] the authenticator only has the
    /// older `getPinToken`, which takes neither permissions nor an RP ID; both
    /// are then left out.
    pub fn pin_token(
        &mut self,
        info: &Info,
        pin: &PinHash,
        permissions: Permissions,
        rp_id: Option<&str>,
    ) -> Result<Token, Error<T::Error>> {
        if info.client_pin.is_none() {
            return Err(Error::Unsupported);
        }
        let protocol = pin_protocol(info)?;
        let (public, secret) = self.key_agreement(protocol)?;
        let hash_enc = Encrypted::new(&secret, &pin.0, &mut self.entropy)?;
        let scoped = info.pin_uv_auth_token;
        let rp_id = rp_id.filter(|_| scoped);
        let len = request(&mut self.buffer, CLIENT_PIN, |e| {
            let sub_command = if scoped {
                GET_TOKEN_WITH_PERMISSIONS
            } else {
                GET_PIN_TOKEN
            };
            e.map(4 + u64::from(scoped) + u64::from(rp_id.is_some()))?;
            e.u8(1)?.u8(protocol.number())?;
            e.u8(2)?.u8(sub_command)?;
            e.u8(3)?;
            cose_key(e, &public)?;
            e.u8(6)?.bytes(hash_enc.as_bytes())?;
            if scoped {
                e.u8(9)?.u8(permissions.0)?;
            }
            if let Some(rp_id) = rp_id {
                e.u8(10)?.str(rp_id)?;
            }
            Ok(())
        })?;
        self.send(len, |body| {
            let mut token = None;
            cbor::uint_map(&mut Decoder::new(body), |key, d| {
                if key != 0x02 {
                    return Ok(false);
                }
                token = secret.decrypt_token(d.bytes()?).ok();
                Ok(true)
            })?;
            token.ok_or(Error::Malformed)
        })
    }

    /// One `authenticatorCredentialManagement` request. With a token it is
    /// authenticated over the subcommand and `parameters` (section 6.5.8); the
    /// `GetNext` subcommands take neither.
    fn manage<O>(
        &mut self,
        info: &Info,
        sub_command: u8,
        parameters: Option<&[u8]>,
        token: Option<&Token>,
        parse: impl FnOnce(&[u8]) -> Result<O, Error<T::Error>>,
    ) -> Result<O, Error<T::Error>> {
        let command = if info.cred_mgmt {
            CREDENTIAL_MANAGEMENT
        } else if info.cred_mgmt_preview {
            CREDENTIAL_MANAGEMENT_PREVIEW
        } else {
            return Err(Error::Unsupported);
        };
        let tag = token
            .map(|token| token.authenticate(&[&[sub_command], parameters.unwrap_or_default()]));
        let len = request(&mut self.buffer, command, |e| {
            e.map(1 + u64::from(parameters.is_some()) + 2 * u64::from(token.is_some()))?;
            e.u8(1)?.u8(sub_command)?;
            if let Some(parameters) = parameters {
                e.u8(2)?;
                cbor::raw(e, parameters)?;
            }
            if let (Some(token), Some(tag)) = (token, &tag) {
                e.u8(3)?.u8(token.protocol().number())?;
                e.u8(4)?.bytes(tag.as_bytes())?;
            }
            Ok(())
        })?;
        self.send(len, parse)
    }

    /// Needs a token with [`Permissions::CREDENTIAL_MANAGEMENT`] and no RP ID,
    /// as do the other credential methods.
    pub fn credentials_metadata(
        &mut self,
        info: &Info,
        token: &Token,
    ) -> Result<CredentialsMetadata, Error<T::Error>> {
        self.manage(info, GET_CREDS_METADATA, None, Some(token), |body| {
            let (mut existing, mut max_remaining) = (None, None);
            cbor::uint_map(&mut Decoder::new(body), |key, d| {
                match key {
                    0x01 => existing = Some(d.u64()?),
                    0x02 => max_remaining = Some(d.u64()?),
                    _ => return Ok(false),
                }
                Ok(true)
            })?;
            match (existing, max_remaining) {
                (Some(existing), Some(max_remaining)) => Ok(CredentialsMetadata {
                    existing,
                    max_remaining,
                }),
                _ => Err(Error::Malformed),
            }
        })
    }

    /// Calls `found` for every relying party with a discoverable credential.
    pub fn enumerate_rps(
        &mut self,
        info: &Info,
        token: &Token,
        mut found: impl FnMut(&Rp),
    ) -> Result<(), Error<T::Error>> {
        let first = self.manage(info, ENUMERATE_RPS_BEGIN, None, Some(token), |body| {
            // Some authenticators answer an empty list with no data.
            if body.is_empty() {
                return Ok(None);
            }
            match credential::parse_rp(body)? {
                (_, Some(0)) => Ok(None),
                (Some(rp), Some(total)) if total <= MAX_ENTRIES => Ok(Some((rp, total))),
                _ => Err(Error::Malformed),
            }
        });
        let Some((rp, total)) = none_if_empty(first)? else {
            return Ok(());
        };
        found(&rp);
        for _ in 1..total {
            let rp = self.manage(info, ENUMERATE_RPS_NEXT, None, None, |body| {
                credential::parse_rp(body)?.0.ok_or(Error::Malformed)
            })?;
            found(&rp);
        }
        Ok(())
    }

    /// Calls `found` for every discoverable credential of one relying party.
    pub fn enumerate_credentials(
        &mut self,
        info: &Info,
        token: &Token,
        rp_id_hash: &[u8; 32],
        mut found: impl FnMut(&Credential),
    ) -> Result<(), Error<T::Error>> {
        let mut parameters = [0; 40];
        let len = cbor::encode(&mut parameters, |e| {
            e.map(1)?.u8(1)?.bytes(rp_id_hash)?;
            Ok(())
        })?;
        let first = self.manage(
            info,
            ENUMERATE_CREDENTIALS_BEGIN,
            Some(&parameters[..len]),
            Some(token),
            |body| {
                if body.is_empty() {
                    return Ok(None);
                }
                match credential::parse_credential(body)? {
                    (credential, Some(total)) if total <= MAX_ENTRIES => {
                        Ok(Some((credential, total)))
                    }
                    _ => Err(Error::Malformed),
                }
            },
        );
        let Some((credential, total)) = none_if_empty(first)? else {
            return Ok(());
        };
        found(&credential);
        for _ in 1..total {
            let credential = self.manage(info, ENUMERATE_CREDENTIALS_NEXT, None, None, |body| {
                Ok(credential::parse_credential(body)?.0)
            })?;
            found(&credential);
        }
        Ok(())
    }

    pub fn delete_credential(
        &mut self,
        info: &Info,
        token: &Token,
        id: &CredentialId,
    ) -> Result<(), Error<T::Error>> {
        let mut parameters = [0; super::MAX_CREDENTIAL_ID_LEN + 32];
        let len = cbor::encode(&mut parameters, |e| {
            e.map(1)?.u8(2)?;
            e.map(2)?;
            e.str("id")?.bytes(id.as_bytes())?;
            e.str("type")?.str("public-key")?;
            Ok(())
        })?;
        self.manage(
            info,
            DELETE_CREDENTIAL,
            Some(&parameters[..len]),
            Some(token),
            |_| Ok(()),
        )
    }
}

fn pin_protocol<E>(info: &Info) -> Result<Protocol, Error<E>> {
    info.protocol.ok_or(Error::Unsupported)
}

fn check_new_pin<E>(info: &Info, pin: &Pin<'_>) -> Result<(), Error<E>> {
    if info.client_pin.is_none() {
        Err(Error::Unsupported)
    } else if (pin.code_points() as u64) < info.min_pin_length {
        Err(Error::Pin(PinError::TooShort))
    } else {
        Ok(())
    }
}

/// `NO_CREDENTIALS` is how an authenticator says the list is empty.
fn none_if_empty<O, E>(result: Result<Option<O>, Error<E>>) -> Result<Option<O>, Error<E>> {
    match result {
        Err(Error::Status(Status::NO_CREDENTIALS)) => Ok(None),
        other => other,
    }
}
