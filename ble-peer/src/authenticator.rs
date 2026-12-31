//! A software CTAP 2.1 authenticator for browser tests. **Not a security key:**
//! user presence and user verification are granted without asking anybody, the
//! credential keys sit in this process's memory, and they are gone when it
//! exits. So that it cannot end up on a real account, it only serves the
//! relying parties on its list ([`TEST_RP`] unless told otherwise).
//!
//! It takes `CTAPHID_CBOR` requests and returns responses. Nothing it is given
//! is printed: [`Handled::name`] is the subcommand name, to be logged.
//!
//! `bridge-core`'s test authenticator is not used here: it has no credentials to
//! sign with, and it panics on anything its own client would not send.

use aes::cipher::{block_padding::NoPadding, BlockEncryptMut, KeyIvInit};
use bridge_core::link::Entropy;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use minicbor::data::Type;
use minicbor::{Decoder, Encoder};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

/// The only relying party served by default.
pub const TEST_RP: &str = "webauthn.io";
/// Says what made a credential, wherever the AAGUID is shown.
pub const AAGUID: [u8; 16] = *b"TEST-ONLY-NOKEY!";
/// Longest request taken, as `getInfo` says.
pub const MAX_MSG_SIZE: u32 = 2048;

const MAX_CREDENTIALS: usize = 64;
const MAX_IN_LIST: u8 = 8;
const RETRIES: u8 = 8;
/// COSE algorithm identifiers.
const ES256: i64 = -7;
const ECDH: i64 = -25;

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;
const FLAG_ED: u8 = 0x80;

const HMAC_SECRET: &str = "hmac-secret";

const PERMISSION_MC: u8 = 0x01;
const PERMISSION_GA: u8 = 0x02;

/// CTAP2 status codes (CTAP 2.1 section 8.2).
pub mod status {
    pub const OK: u8 = 0x00;
    pub const INVALID_COMMAND: u8 = 0x01;
    pub const INVALID_PARAMETER: u8 = 0x02;
    pub const INVALID_LENGTH: u8 = 0x03;
    pub const INVALID_CBOR: u8 = 0x12;
    pub const MISSING_PARAMETER: u8 = 0x14;
    pub const CREDENTIAL_EXCLUDED: u8 = 0x19;
    pub const UNSUPPORTED_ALGORITHM: u8 = 0x26;
    pub const OPERATION_DENIED: u8 = 0x27;
    pub const KEY_STORE_FULL: u8 = 0x28;
    pub const INVALID_OPTION: u8 = 0x2c;
    pub const NO_CREDENTIALS: u8 = 0x2e;
    pub const NOT_ALLOWED: u8 = 0x30;
    pub const PIN_INVALID: u8 = 0x31;
    pub const PIN_AUTH_INVALID: u8 = 0x33;
    pub const PIN_NOT_SET: u8 = 0x35;
    pub const PUAT_REQUIRED: u8 = 0x36;
    pub const UV_BLOCKED: u8 = 0x3c;
    pub const UNAUTHORIZED_PERMISSION: u8 = 0x40;
    pub const OTHER: u8 = 0x7f;
}

/// What it claims to be able to verify the user with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verification {
    /// Neither `uv` nor `clientPin`: user presence only.
    #[default]
    None,
    /// Built-in user verification.
    Uv,
    /// `uv` and `clientPin`, to see which of the two a browser picks. No PIN is
    /// ever accepted.
    UvAndPin,
}

/// One answered request.
#[derive(Debug)]
pub struct Handled {
    /// The subcommand, to log. Never anything from the request.
    pub name: &'static str,
    /// A `makeCredential` or `getAssertion` asked for built-in verification:
    /// `uv:true` and no `pinUvAuthParam`.
    pub asked_uv: bool,
    /// Status byte first.
    pub response: Vec<u8>,
}

/// Status byte of a refusal.
struct Refused(u8);

impl From<minicbor::decode::Error> for Refused {
    fn from(_: minicbor::decode::Error) -> Self {
        Refused(status::INVALID_CBOR)
    }
}

type Answer = Result<Vec<u8>, Refused>;
type Enc = Encoder<Vec<u8>>;
/// Writing to a `Vec` cannot fail; the error is only there for the type.
type Encoded = Result<(), minicbor::encode::Error<core::convert::Infallible>>;

fn cbor(write: impl FnOnce(&mut Enc) -> Encoded) -> Answer {
    let mut e = Enc::new(Vec::new());
    write(&mut e).map_err(|_| Refused(status::OTHER))?;
    Ok(e.into_writer())
}

struct Credential {
    id: [u8; 32],
    rp_id: String,
    user: User,
    discoverable: bool,
    key: SigningKey,
}

#[derive(Clone, Default)]
struct User {
    id: Vec<u8>,
    name: Option<String>,
    display_name: Option<String>,
}

struct Token {
    bytes: [u8; 32],
    protocol: u8,
    permissions: u8,
    rp_id: String,
}

/// The rest of a `getAssertion` that found several accounts.
struct Pending {
    client_data_hash: [u8; 32],
    flags: u8,
    /// Indices into the credentials, next one last.
    left: Vec<usize>,
}

pub struct Authenticator {
    entropy: Box<dyn Entropy + Send>,
    verification: Verification,
    uv_blocked: bool,
    prf: bool,
    no_token: bool,
    rp_ids: Vec<String>,
    credentials: Vec<Credential>,
    token: Option<Token>,
    /// For the PIN/UV protocols' key agreement.
    agreement: Option<SecretKey>,
    pending: Option<Pending>,
    counter: u32,
}

impl Authenticator {
    pub fn new(entropy: Box<dyn Entropy + Send>, verification: Verification) -> Self {
        Self {
            entropy,
            verification,
            uv_blocked: false,
            prf: false,
            no_token: false,
            rp_ids: vec![TEST_RP.into()],
            credentials: Vec::new(),
            token: None,
            agreement: None,
            pending: None,
            counter: 0,
        }
    }

    /// Built-in user verification is still offered, and answers `UV_BLOCKED`.
    pub fn block_uv(&mut self) {
        self.uv_blocked = true;
    }

    /// Offer the `hmac-secret` extension, which browsers need for PRF, so that
    /// what they send can be seen in [`Handled::name`]. A new credential is
    /// said to have it, but **no output is ever returned**.
    pub fn offer_prf(&mut self) {
        self.prf = true;
    }

    /// Act as the bridge in PIN mode would, verifying inside the request
    /// (profiles A and B of the PIN on key amendment): `uv` without
    /// `pinUvAuthToken` and without `FIDO_2_1`, and no token to be had. `uv`
    /// is offered whatever [`Verification`] says, which then only decides
    /// whether `clientPin` is listed: the authenticator behind has a PIN
    /// either way.
    pub fn withdraw_token(&mut self) {
        self.no_token = true;
    }

    /// Another test site to serve.
    pub fn allow_rp(&mut self, rp_id: &str) {
        self.rp_ids.push(rp_id.into());
    }

    pub fn rp_ids(&self) -> &[String] {
        &self.rp_ids
    }

    /// One request, command byte first.
    pub fn handle(&mut self, request: &[u8]) -> Handled {
        let Some((&command, body)) = request.split_first() else {
            return Handled {
                name: "empty request",
                asked_uv: false,
                response: vec![status::INVALID_LENGTH],
            };
        };
        if command != 0x08 {
            self.pending = None;
        }
        let (mut name, answer) = match command {
            0x01 => ("makeCredential", self.make_credential(body)),
            0x02 => ("getAssertion", self.get_assertion(body)),
            0x04 => ("getInfo", self.get_info()),
            0x06 => self.client_pin(body),
            0x08 => ("getNextAssertion", self.next_assertion()),
            // Touched at once, like everything else.
            0x0b => ("authenticatorSelection", Ok(Vec::new())),
            0x07 => ("reset", Err(Refused(status::NOT_ALLOWED))),
            0x09 => ("bioEnrollment", Err(Refused(status::INVALID_COMMAND))),
            0x0a => (
                "credentialManagement",
                Err(Refused(status::INVALID_COMMAND)),
            ),
            0x0c => ("largeBlobs", Err(Refused(status::INVALID_COMMAND))),
            0x0d => ("authenticatorConfig", Err(Refused(status::INVALID_COMMAND))),
            _ => ("unknown command", Err(Refused(status::INVALID_COMMAND))),
        };
        if asks_hmac_secret(command, body) {
            name = match command {
                0x01 => "makeCredential with hmac-secret (PRF)",
                _ => "getAssertion with hmac-secret (PRF)",
            };
        }
        let response = match answer {
            Ok(mut body) => {
                body.insert(0, status::OK);
                body
            }
            Err(Refused(code)) => vec![code],
        };
        Handled {
            name,
            asked_uv: asks_uv(command, body),
            response,
        }
    }

    fn get_info(&self) -> Answer {
        let uv = self.offers_uv();
        let pin = self.verification == Verification::UvAndPin;
        let token = uv && !self.no_token;
        cbor(|e| {
            e.map(8 + u64::from(uv) + u64::from(self.prf))?;
            // FIDO_2_1 requires `pinUvAuthToken` where there is `uv`.
            e.u8(1)?
                .array(1 + u64::from(!self.no_token))?
                .str("FIDO_2_0")?;
            if !self.no_token {
                e.str("FIDO_2_1")?;
            }
            if self.prf {
                e.u8(2)?.array(1)?.str(HMAC_SECRET)?;
            }
            e.u8(3)?.bytes(&AAGUID)?;
            // Text keys in canonical order: shorter first.
            e.u8(4)?
                .map(2 + u64::from(uv) * 2 + u64::from(token) + u64::from(pin))?
                .str("rk")?
                .bool(true)?
                .str("up")?
                .bool(true)?;
            if uv {
                e.str("uv")?.bool(true)?;
                if pin {
                    e.str("clientPin")?.bool(true)?;
                }
                if token {
                    e.str("pinUvAuthToken")?.bool(true)?;
                }
                e.str("makeCredUvNotRqd")?.bool(true)?;
            }
            e.u8(5)?.u32(MAX_MSG_SIZE)?;
            if uv {
                e.u8(6)?.array(2)?.u8(2)?.u8(1)?;
            }
            e.u8(7)?.u8(MAX_IN_LIST)?;
            e.u8(8)?.u8(32)?;
            e.u8(9)?.array(1)?.str("usb")?;
            e.u8(10)?.array(1)?.map(2)?;
            e.str("alg")?.i64(ES256)?.str("type")?.str("public-key")?;
            Ok(())
        })
    }

    fn offers_uv(&self) -> bool {
        self.no_token || self.verification != Verification::None
    }

    /// Whether PINs exist here at all, listed in `getInfo` or not.
    fn has_pin(&self) -> bool {
        self.no_token || self.verification == Verification::UvAndPin
    }

    fn check_rp(&self, rp_id: &str) -> Result<(), Refused> {
        if self.rp_ids.iter().any(|allowed| allowed == rp_id) {
            Ok(())
        } else {
            Err(Refused(status::OPERATION_DENIED))
        }
    }

    /// Whether the user counts as verified for this request.
    fn verify_user(
        &self,
        uv_option: bool,
        auth: Option<&[u8]>,
        protocol: Option<u64>,
        client_data_hash: &[u8],
        rp_id: &str,
        permission: u8,
    ) -> Result<bool, Refused> {
        let uv = self.offers_uv();
        let Some(auth) = auth else {
            return match (uv_option, uv) {
                (false, _) => Ok(false),
                (true, true) if self.uv_blocked => Err(Refused(status::UV_BLOCKED)),
                (true, true) => Ok(true),
                (true, false) => Err(Refused(status::INVALID_OPTION)),
            };
        };
        // A platform asking which key the user means (section 6.1.2).
        if auth.is_empty() {
            return Err(Refused(if self.has_pin() {
                status::PIN_INVALID
            } else {
                status::PIN_NOT_SET
            }));
        }
        let protocol = protocol.ok_or(Refused(status::MISSING_PARAMETER))?;
        let invalid = Refused(status::PIN_AUTH_INVALID);
        let Some(token) = &self.token else {
            return Err(invalid);
        };
        if u64::from(token.protocol) != protocol
            || token.permissions & permission == 0
            || token.rp_id != rp_id
        {
            return Err(invalid);
        }
        let mut mac = hmac(&token.bytes);
        mac.update(client_data_hash);
        let matches = match protocol {
            1 => mac.verify_truncated_left(auth).is_ok() && auth.len() == 16,
            _ => mac.verify_slice(auth).is_ok(),
        };
        if matches {
            Ok(true)
        } else {
            Err(invalid)
        }
    }

    fn random(&mut self) -> Result<[u8; 32], Refused> {
        let mut bytes = [0; 32];
        self.entropy
            .fill(&mut bytes)
            .map_err(|_| Refused(status::OTHER))?;
        Ok(bytes)
    }

    fn new_key(&mut self) -> Result<SecretKey, Refused> {
        // Out of range about once in 2^32 draws.
        for _ in 0..4 {
            if let Ok(key) = SecretKey::from_slice(&self.random()?) {
                return Ok(key);
            }
        }
        Err(Refused(status::OTHER))
    }

    fn auth_data(&mut self, rp_id: &str, flags: u8) -> Vec<u8> {
        self.counter = self.counter.wrapping_add(1);
        let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
        data.push(flags);
        data.extend(self.counter.to_be_bytes());
        data
    }

    fn make_credential(&mut self, body: &[u8]) -> Answer {
        let mut client_data_hash = None;
        let mut rp_id = None;
        let mut user = None;
        let mut es256 = false;
        let mut exclude = Vec::new();
        let mut rk = false;
        let mut uv_option = false;
        let mut auth = None;
        let mut protocol = None;
        for_each(body, |key, d| {
            match key {
                1 => client_data_hash = Some(hash(d)?),
                2 => text_map(d, |name, d| {
                    if name != "id" {
                        return Ok(d.skip()?);
                    }
                    rp_id = Some(d.str()?.to_owned());
                    Ok(())
                })?,
                3 => user = Some(user_entity(d)?),
                4 => {
                    for _ in 0..array(d)? {
                        text_map(d, |name, d| {
                            if name == "alg" {
                                es256 |= d.i64()? == ES256;
                            } else {
                                d.skip()?;
                            }
                            Ok(())
                        })?;
                    }
                }
                5 => exclude = descriptors(d)?,
                7 => text_map(d, |name, d| {
                    match name {
                        "rk" => rk = d.bool()?,
                        "uv" => uv_option = d.bool()?,
                        "up" if !d.bool()? => return Err(Refused(status::INVALID_OPTION)),
                        "up" => {}
                        _ => d.skip()?,
                    }
                    Ok(())
                })?,
                8 => auth = Some(d.bytes()?.to_vec()),
                9 => protocol = Some(d.u64()?),
                _ => d.skip()?,
            }
            Ok(())
        })?;
        let missing = || Refused(status::MISSING_PARAMETER);
        let client_data_hash = client_data_hash.ok_or_else(missing)?;
        let rp_id = rp_id.ok_or_else(missing)?;
        let user = user.ok_or_else(missing)?;
        self.check_rp(&rp_id)?;
        let verified = self.verify_user(
            uv_option,
            auth.as_deref(),
            protocol,
            &client_data_hash,
            &rp_id,
            PERMISSION_MC,
        )?;
        // The bridge verifies a discoverable credential unasked (amendment
        // section 5): the authenticator behind it would refuse it otherwise.
        let verified = verified || (self.no_token && rk && auth.is_none());
        if rk && !verified && self.offers_uv() {
            return Err(Refused(status::PUAT_REQUIRED));
        }
        if !es256 {
            return Err(Refused(status::UNSUPPORTED_ALGORITHM));
        }
        if self
            .credentials
            .iter()
            .any(|c| c.rp_id == rp_id && exclude.iter().any(|id| id[..] == c.id))
        {
            return Err(Refused(status::CREDENTIAL_EXCLUDED));
        }

        let id = self.random()?;
        let secret = self.new_key()?;
        let point = secret.public_key().to_encoded_point(false);
        let (Some(x), Some(y)) = (point.x(), point.y()) else {
            return Err(Refused(status::OTHER));
        };
        let public = cbor(|e| {
            e.map(5)?;
            e.u8(1)?.u8(2)?;
            e.u8(3)?.i64(ES256)?;
            e.i8(-1)?.u8(1)?;
            e.i8(-2)?.bytes(x)?;
            e.i8(-3)?.bytes(y)?;
            Ok(())
        })?;
        let key = SigningKey::from(secret);

        // One discoverable credential for each account.
        if rk {
            self.credentials
                .retain(|c| !(c.discoverable && c.rp_id == rp_id && c.user.id == user.id));
        }
        if self.credentials.len() >= MAX_CREDENTIALS {
            return Err(Refused(status::KEY_STORE_FULL));
        }
        let hmac_secret = self.prf && asks_hmac_secret(0x01, body);
        let flags = FLAG_UP
            | FLAG_AT
            | if verified { FLAG_UV } else { 0 }
            | if hmac_secret { FLAG_ED } else { 0 };
        let mut auth_data = self.auth_data(&rp_id, flags);
        auth_data.extend(AAGUID);
        auth_data.extend((id.len() as u16).to_be_bytes());
        auth_data.extend(id);
        auth_data.extend(public);
        if hmac_secret {
            auth_data.extend(cbor(|e| {
                e.map(1)?.str(HMAC_SECRET)?.bool(true)?;
                Ok(())
            })?);
        }
        let signature = sign(&key, &auth_data, &client_data_hash)?;
        self.credentials.push(Credential {
            id,
            rp_id,
            user,
            discoverable: rk,
            key,
        });
        // Packed self attestation: signed with the new key itself.
        cbor(|e| {
            e.map(3)?;
            e.u8(1)?.str("packed")?;
            e.u8(2)?.bytes(&auth_data)?;
            e.u8(3)?.map(2)?;
            e.str("alg")?.i64(ES256)?.str("sig")?.bytes(&signature)?;
            Ok(())
        })
    }

    fn get_assertion(&mut self, body: &[u8]) -> Answer {
        let mut rp_id = None;
        let mut client_data_hash = None;
        let mut allow = Vec::new();
        let mut up = true;
        let mut uv_option = false;
        let mut auth = None;
        let mut protocol = None;
        for_each(body, |key, d| {
            match key {
                1 => rp_id = Some(d.str()?.to_owned()),
                2 => client_data_hash = Some(hash(d)?),
                3 => allow = descriptors(d)?,
                5 => text_map(d, |name, d| {
                    match name {
                        "up" => up = d.bool()?,
                        "uv" => uv_option = d.bool()?,
                        _ => d.skip()?,
                    }
                    Ok(())
                })?,
                6 => auth = Some(d.bytes()?.to_vec()),
                7 => protocol = Some(d.u64()?),
                _ => d.skip()?,
            }
            Ok(())
        })?;
        let missing = || Refused(status::MISSING_PARAMETER);
        let rp_id = rp_id.ok_or_else(missing)?;
        let client_data_hash = client_data_hash.ok_or_else(missing)?;
        self.check_rp(&rp_id)?;
        let verified = self.verify_user(
            uv_option,
            auth.as_deref(),
            protocol,
            &client_data_hash,
            &rp_id,
            PERMISSION_GA,
        )?;

        // Newest first.
        let mut found: Vec<usize> = (0..self.credentials.len())
            .rev()
            .filter(|&i| {
                let c = &self.credentials[i];
                c.rp_id == rp_id
                    && if allow.is_empty() {
                        c.discoverable
                    } else {
                        allow.iter().any(|id| id[..] == c.id)
                    }
            })
            .collect();
        // With a list, one answer is enough.
        if !allow.is_empty() {
            found.truncate(1);
        }
        found.reverse();
        let count = found.len();
        let first = found.pop().ok_or(Refused(status::NO_CREDENTIALS))?;
        let flags = if up { FLAG_UP } else { 0 } | if verified { FLAG_UV } else { 0 };
        let response = self.assertion(first, &client_data_hash, flags, count)?;
        if count > 1 {
            self.pending = Some(Pending {
                client_data_hash,
                flags,
                left: found,
            });
        }
        Ok(response)
    }

    fn next_assertion(&mut self) -> Answer {
        let not_allowed = || Refused(status::NOT_ALLOWED);
        let pending = self.pending.as_mut().ok_or_else(not_allowed)?;
        let index = pending.left.pop().ok_or_else(not_allowed)?;
        let (client_data_hash, flags) = (pending.client_data_hash, pending.flags);
        self.assertion(index, &client_data_hash, flags, 1)
    }

    /// `count` above one is told to the platform.
    fn assertion(
        &mut self,
        index: usize,
        client_data_hash: &[u8; 32],
        flags: u8,
        count: usize,
    ) -> Answer {
        let rp_id = self.credentials[index].rp_id.clone();
        let auth_data = self.auth_data(&rp_id, flags);
        let credential = &self.credentials[index];
        let signature = sign(&credential.key, &auth_data, client_data_hash)?;
        let user = credential.discoverable.then_some(&credential.user);
        // Names only once the user is verified (section 6.2.2).
        let named = |v: &Option<String>| v.clone().filter(|_| flags & FLAG_UV != 0);
        cbor(|e| {
            e.map(3 + u64::from(user.is_some()) + u64::from(count > 1))?;
            e.u8(1)?.map(2)?;
            e.str("id")?.bytes(&credential.id)?;
            e.str("type")?.str("public-key")?;
            e.u8(2)?.bytes(&auth_data)?;
            e.u8(3)?.bytes(&signature)?;
            if let Some(user) = user {
                let name = named(&user.name);
                let display_name = named(&user.display_name);
                e.u8(4)?
                    .map(1 + u64::from(name.is_some()) + u64::from(display_name.is_some()))?;
                e.str("id")?.bytes(&user.id)?;
                if let Some(name) = name {
                    e.str("name")?.str(&name)?;
                }
                if let Some(display_name) = display_name {
                    e.str("displayName")?.str(&display_name)?;
                }
            }
            if count > 1 {
                e.u8(5)?.u64(count as u64)?;
            }
            Ok(())
        })
    }

    fn client_pin(&mut self, body: &[u8]) -> (&'static str, Answer) {
        let mut request = PinRequest::default();
        let parsed = for_each(body, |key, d| {
            match key {
                1 => request.protocol = Some(d.u64()?),
                2 => request.sub_command = d.u64()?,
                3 => request.key = Some(cose_key(d)?),
                9 => request.permissions = Some(d.u64()?),
                10 => request.rp_id = Some(d.str()?.to_owned()),
                _ => d.skip()?,
            }
            Ok(())
        });
        let name = match request.sub_command {
            1 => "clientPIN/getPINRetries",
            2 => "clientPIN/getKeyAgreement",
            3 => "clientPIN/setPIN",
            4 => "clientPIN/changePIN",
            5 => "clientPIN/getPinToken",
            6 => "clientPIN/getPinUvAuthTokenUsingUvWithPermissions",
            7 => "clientPIN/getUVRetries",
            9 => "clientPIN/getPinUvAuthTokenUsingPinWithPermissions",
            _ => "clientPIN/unknown subcommand",
        };
        (name, parsed.and_then(|()| self.pin_command(request)))
    }

    fn pin_command(&mut self, request: PinRequest) -> Answer {
        // Without user verification there is nothing to get a token with.
        if !self.offers_uv() {
            return Err(Refused(status::INVALID_COMMAND));
        }
        // No token from built-in verification: the authenticator behind the
        // bridge has none.
        if self.no_token && matches!(request.sub_command, 6 | 7) {
            return Err(Refused(status::INVALID_COMMAND));
        }
        let pin = self.has_pin();
        match request.sub_command {
            1 if pin => cbor(|e| {
                e.map(1)?.u8(3)?.u8(RETRIES)?;
                Ok(())
            }),
            2 => {
                let public = self.agreement()?.public_key().to_encoded_point(false);
                let (Some(x), Some(y)) = (public.x(), public.y()) else {
                    return Err(Refused(status::OTHER));
                };
                cbor(|e| {
                    e.map(1)?.u8(1)?.map(5)?;
                    e.u8(1)?.u8(2)?;
                    e.u8(3)?.i64(ECDH)?;
                    e.i8(-1)?.u8(1)?;
                    e.i8(-2)?.bytes(x)?;
                    e.i8(-3)?.bytes(y)?;
                    Ok(())
                })
            }
            // No PIN is right, and none is read.
            5 | 9 if pin => Err(Refused(status::PIN_INVALID)),
            6 if self.uv_blocked => Err(Refused(status::UV_BLOCKED)),
            6 => self.token_using_uv(request),
            7 => cbor(|e| {
                e.map(1)?.u8(5)?.u8(RETRIES)?;
                Ok(())
            }),
            _ => Err(Refused(status::INVALID_COMMAND)),
        }
    }

    fn agreement(&mut self) -> Result<&SecretKey, Refused> {
        if self.agreement.is_none() {
            self.agreement = Some(self.new_key()?);
        }
        self.agreement.as_ref().ok_or(Refused(status::OTHER))
    }

    fn token_using_uv(&mut self, request: PinRequest) -> Answer {
        let missing = || Refused(status::MISSING_PARAMETER);
        let protocol = match request.protocol.ok_or_else(missing)? {
            1 => 1,
            2 => 2,
            _ => return Err(Refused(status::INVALID_PARAMETER)),
        };
        let peer = request.key.ok_or_else(missing)?;
        let permissions = match request.permissions.ok_or_else(missing)? {
            0 => return Err(Refused(status::INVALID_PARAMETER)),
            p if p & !u64::from(PERMISSION_MC | PERMISSION_GA) != 0 => {
                return Err(Refused(status::UNAUTHORIZED_PERMISSION))
            }
            p => p as u8,
        };
        let rp_id = request.rp_id.ok_or_else(missing)?;
        self.check_rp(&rp_id)?;

        let peer =
            PublicKey::from_sec1_bytes(&peer).map_err(|_| Refused(status::INVALID_PARAMETER))?;
        let ours = self.agreement()?;
        let z = p256::ecdh::diffie_hellman(ours.to_nonzero_scalar(), peer.as_affine());
        let z = z.raw_secret_bytes();
        let mut aes_key: [u8; 32] = Sha256::digest(z).into();
        if protocol == 2 {
            Hkdf::<Sha256>::new(Some(&[0; 32]), z)
                .expand(b"CTAP2 AES key", &mut aes_key)
                .map_err(|_| Refused(status::OTHER))?;
        }
        let bytes = self.random()?;
        let mut iv = [0; 16];
        if protocol == 2 {
            iv.copy_from_slice(&self.random()?[..16]);
        }
        let encrypted = cbc::Encryptor::<aes::Aes256>::new(&aes_key.into(), &iv.into())
            .encrypt_padded_vec_mut::<NoPadding>(&bytes);
        let encrypted = match protocol {
            1 => encrypted,
            _ => [iv.to_vec(), encrypted].concat(),
        };
        self.token = Some(Token {
            bytes,
            protocol,
            permissions,
            rp_id,
        });
        cbor(|e| {
            e.map(1)?.u8(2)?.bytes(&encrypted)?;
            Ok(())
        })
    }
}

#[derive(Default)]
struct PinRequest {
    protocol: Option<u64>,
    sub_command: u64,
    /// The platform's key, as an uncompressed point.
    key: Option<[u8; 65]>,
    permissions: Option<u64>,
    rp_id: Option<String>,
}

fn hmac(key: &[u8; 32]) -> Hmac<Sha256> {
    // HMAC takes a key of any length, so this cannot fail.
    let Ok(mac) = <Hmac<Sha256> as Mac>::new_from_slice(key) else {
        unreachable!("HMAC accepts every key length");
    };
    mac
}

/// Over `authData || clientDataHash`, DER encoded.
fn sign(
    key: &SigningKey,
    auth_data: &[u8],
    client_data_hash: &[u8; 32],
) -> Result<Vec<u8>, Refused> {
    let message = [auth_data, client_data_hash].concat();
    let signature: Signature = key.try_sign(&message).map_err(|_| Refused(status::OTHER))?;
    Ok(signature.to_der().as_bytes().to_vec())
}

/// Walks the parameter map, which is all of `body`.
fn for_each(
    body: &[u8],
    mut entry: impl FnMut(u64, &mut Decoder<'_>) -> Result<(), Refused>,
) -> Result<(), Refused> {
    let mut d = Decoder::new(body);
    for _ in 0..map(&mut d)? {
        let key = d.u64()?;
        entry(key, &mut d)?;
    }
    Ok(())
}

/// Whether a `makeCredential` or `getAssertion` names `hmac-secret` among its
/// extensions. What it holds is not read.
fn asks_hmac_secret(command: u8, body: &[u8]) -> bool {
    let extensions = match command {
        0x01 => 6,
        0x02 => 4,
        _ => return false,
    };
    let mut asked = false;
    let parsed = for_each(body, |key, d| {
        if key != extensions {
            return Ok(d.skip()?);
        }
        text_map(d, |name, d| {
            asked |= name == HMAC_SECRET;
            Ok(d.skip()?)
        })
    });
    parsed.is_ok() && asked
}

/// Whether a `makeCredential` or `getAssertion` has `uv:true` in its options
/// and no `pinUvAuthParam`.
fn asks_uv(command: u8, body: &[u8]) -> bool {
    let (options, auth) = match command {
        0x01 => (7, 8),
        0x02 => (5, 6),
        _ => return false,
    };
    let (mut uv, mut token) = (false, false);
    let parsed = for_each(body, |key, d| {
        if key == options {
            return text_map(d, |name, d| {
                if name == "uv" {
                    uv = d.bool()?;
                } else {
                    d.skip()?;
                }
                Ok(())
            });
        }
        token |= key == auth;
        Ok(d.skip()?)
    });
    parsed.is_ok() && uv && !token
}

/// Indefinite lengths are not CTAP2 canonical CBOR.
fn map(d: &mut Decoder<'_>) -> Result<u64, Refused> {
    d.map()?.ok_or(Refused(status::INVALID_CBOR))
}

fn array(d: &mut Decoder<'_>) -> Result<u64, Refused> {
    d.array()?.ok_or(Refused(status::INVALID_CBOR))
}

fn text_map(
    d: &mut Decoder<'_>,
    mut entry: impl FnMut(&str, &mut Decoder<'_>) -> Result<(), Refused>,
) -> Result<(), Refused> {
    for _ in 0..map(d)? {
        let name = d.str()?;
        entry(name, d)?;
    }
    Ok(())
}

fn hash(d: &mut Decoder<'_>) -> Result<[u8; 32], Refused> {
    d.bytes()?
        .try_into()
        .map_err(|_| Refused(status::INVALID_LENGTH))
}

fn user_entity(d: &mut Decoder<'_>) -> Result<User, Refused> {
    let mut user = User::default();
    text_map(d, |name, d| {
        match name {
            "id" => user.id = d.bytes()?.to_vec(),
            "name" if d.datatype()? == Type::String => user.name = Some(d.str()?.into()),
            "displayName" if d.datatype()? == Type::String => {
                user.display_name = Some(d.str()?.into());
            }
            _ => d.skip()?,
        }
        Ok(())
    })?;
    if user.id.is_empty() {
        return Err(Refused(status::MISSING_PARAMETER));
    }
    Ok(user)
}

/// The IDs of a list of `PublicKeyCredentialDescriptor`s.
fn descriptors(d: &mut Decoder<'_>) -> Result<Vec<Vec<u8>>, Refused> {
    let mut ids = Vec::new();
    for _ in 0..array(d)? {
        text_map(d, |name, d| {
            if name == "id" {
                ids.push(d.bytes()?.to_vec());
            } else {
                d.skip()?;
            }
            Ok(())
        })?;
    }
    Ok(ids)
}

fn cose_key(d: &mut Decoder<'_>) -> Result<[u8; 65], Refused> {
    let mut point = [4; 65];
    let mut seen = 0;
    for _ in 0..map(d)? {
        let at = match d.i64()? {
            -2 => 1,
            -3 => 33,
            _ => {
                d.skip()?;
                continue;
            }
        };
        let coordinate: [u8; 32] = hash(d)?;
        point[at..at + 32].copy_from_slice(&coordinate);
        seen += 1;
    }
    if seen == 2 {
        Ok(point)
    } else {
        Err(Refused(status::MISSING_PARAMETER))
    }
}
