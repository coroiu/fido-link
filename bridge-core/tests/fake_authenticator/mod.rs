//! An authenticator written from the CTAP 2.1 text, with its own side of the
//! PIN protocols. It shares no code with the client.

use std::collections::VecDeque;

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use bridge_core::ctap2::{ReportPipe, Transport};
use bridge_core::ctaphid::{
    keepalive_packet, Capabilities, Command, Fragmenter, InitResponse, KeepaliveStatus,
    Reassembler, Report,
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use minicbor::data::Type;
use minicbor::{Decoder, Encoder};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

type Enc = Encoder<Vec<u8>>;

const MAX_RETRIES: u64 = 8;

#[derive(Clone)]
pub struct Cred {
    pub rp_id: String,
    pub id: Vec<u8>,
    pub user_id: Vec<u8>,
    pub user_name: String,
}

pub fn cred(rp_id: &str, user_name: &str, id_len: usize) -> Cred {
    let mut id = sha(format!("{rp_id}/{user_name}").as_bytes()).to_vec();
    id.resize(id_len, 7);
    Cred {
        rp_id: rp_id.into(),
        id,
        user_id: user_name.as_bytes().to_vec(),
        user_name: user_name.into(),
    }
}

pub fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub struct Token {
    bytes: [u8; 32],
    permissions: u8,
    rp_id: Option<String>,
}

/// A credential made with `makeCredential`.
pub struct Passkey {
    pub rp_id: String,
    pub id: [u8; 32],
    pub key: SigningKey,
    /// `CredRandomWithUV` and `CredRandomWithoutUV` of `hmac-secret`.
    pub random: [[u8; 32]; 2],
}

pub enum Cursor {
    None,
    Rps(VecDeque<String>),
    Creds(VecDeque<Cred>),
}

pub struct Fake {
    pub protocols: Vec<u8>,
    /// Offers only `getPinToken` and the 0x41 prototype command.
    pub preview: bool,
    pub cred_mgmt: bool,
    pub min_pin_length: u64,
    pub force_pin_change: bool,
    pub make_cred_uv_not_rqd: bool,
    pub passkeys: Vec<Passkey>,
    pub empty_list_is_ok: bool,
    pub pin: Option<Vec<u8>>,
    pub retries: u64,
    pub mismatches: u8,
    pub key: SecretKey,
    pub token: Option<Token>,
    pub tokens_issued: u8,
    pub cursor: Cursor,
    pub credentials: Vec<Cred>,
    /// Command bytes received, with the sub command for 0x06, 0x0a and 0x41.
    pub log: Vec<(u8, u64)>,
}

impl Fake {
    pub fn new() -> Self {
        Self {
            protocols: vec![2, 1],
            preview: false,
            cred_mgmt: true,
            min_pin_length: 4,
            force_pin_change: false,
            make_cred_uv_not_rqd: false,
            passkeys: Vec::new(),
            empty_list_is_ok: false,
            pin: None,
            retries: MAX_RETRIES,
            mismatches: 0,
            key: SecretKey::from_slice(&[0x11; 32]).unwrap(),
            token: None,
            tokens_issued: 0,
            cursor: Cursor::None,
            credentials: Vec::new(),
            log: Vec::new(),
        }
    }

    pub fn with_pin(pin: &str) -> Self {
        Self {
            pin: Some(sha(pin.as_bytes())[..16].to_vec()),
            ..Self::new()
        }
    }

    pub fn power_cycle(&mut self) {
        self.mismatches = 0;
        self.token = None;
        self.cursor = Cursor::None;
    }

    pub fn token_scope(&self) -> Option<(u8, Option<&str>)> {
        self.token
            .as_ref()
            .map(|t| (t.permissions, t.rp_id.as_deref()))
    }

    pub fn token_bytes(&self) -> Option<[u8; 32]> {
        self.token.as_ref().map(|t| t.bytes)
    }

    /// One request, command byte first, to a response, status byte first.
    pub fn handle(&mut self, request: &[u8]) -> Vec<u8> {
        let (&command, body) = request.split_first().expect("empty request");
        if !body.is_empty() {
            let mut d = Decoder::new(body);
            canonical(&mut d, 1);
            assert_eq!(d.position(), body.len(), "bytes after the parameters");
        }
        let result = match command {
            0x04 => {
                self.log.push((command, 0));
                Ok(self.get_info())
            }
            0x01 | 0x02 => {
                self.log.push((command, 0));
                self.credential(command, body)
            }
            0x06 => self.client_pin(body),
            0x07 => {
                self.log.push((command, 0));
                self.pin = None;
                self.retries = MAX_RETRIES;
                self.credentials.clear();
                self.power_cycle();
                Ok(Vec::new())
            }
            0x0a if self.cred_mgmt && !self.preview => self.manage(command, body),
            0x41 if self.preview => self.manage(command, body),
            _ => Err(0x01),
        };
        match result {
            Ok(body) => [vec![0], body].concat(),
            Err(status) => vec![status],
        }
    }

    fn get_info(&self) -> Vec<u8> {
        let mut e = Enc::new(Vec::new());
        let protocols = !self.protocols.is_empty();
        e.map(7 + u64::from(protocols)).unwrap();
        e.u8(1).unwrap().array(2).unwrap();
        e.str("U2F_V2").unwrap();
        e.str(if self.preview {
            "FIDO_2_1_PRE"
        } else {
            "FIDO_2_1"
        })
        .unwrap();
        // An unknown member, to be skipped.
        e.u8(2)
            .unwrap()
            .array(1)
            .unwrap()
            .str("hmac-secret")
            .unwrap();
        e.u8(3).unwrap().bytes(&[0xaa; 16]).unwrap();
        // Text keys in canonical order: shorter first.
        let cred_mgmt = !self.preview && self.cred_mgmt;
        let options = 3 + u64::from(cred_mgmt) + u64::from(self.make_cred_uv_not_rqd);
        e.u8(4).unwrap().map(options).unwrap();
        e.str("rk").unwrap().bool(true).unwrap();
        if cred_mgmt {
            e.str("credMgmt").unwrap().bool(true).unwrap();
        }
        e.str("clientPin")
            .unwrap()
            .bool(self.pin.is_some())
            .unwrap();
        if !self.preview {
            e.str("pinUvAuthToken").unwrap().bool(true).unwrap();
        }
        if self.make_cred_uv_not_rqd {
            e.str("makeCredUvNotRqd").unwrap().bool(true).unwrap();
        }
        if self.preview {
            e.str("credentialMgmtPreview").unwrap().bool(true).unwrap();
        }
        if protocols {
            e.u8(6).unwrap().array(self.protocols.len() as u64).unwrap();
            for &p in &self.protocols {
                e.u8(p).unwrap();
            }
        }
        e.u8(0x0c).unwrap().bool(self.force_pin_change).unwrap();
        e.u8(0x0d).unwrap().u64(self.min_pin_length).unwrap();
        e.u8(0x0e).unwrap().u32(0x0005_0403).unwrap();
        e.into_writer()
    }

    fn client_pin(&mut self, body: &[u8]) -> Result<Vec<u8>, u8> {
        let p = Params::parse(body);
        let sub = p.sub_command;
        self.log.push((0x06, sub));
        let protocol = p.protocol.ok_or(0x14)?;
        if self.protocols.is_empty() {
            assert_eq!(protocol, 1);
        } else if !self.protocols.contains(&protocol) {
            return Err(0x02);
        }
        let mut e = Enc::new(Vec::new());
        match sub {
            1 => {
                e.map(2).unwrap();
                e.u8(3).unwrap().u64(self.retries).unwrap();
                e.u8(4).unwrap().bool(self.mismatches >= 3).unwrap();
            }
            2 => {
                let point = self.key.public_key().to_encoded_point(false);
                e.map(1).unwrap().u8(1).unwrap().map(5).unwrap();
                e.u8(1).unwrap().u8(2).unwrap();
                e.u8(3).unwrap().i8(-25).unwrap();
                e.i8(-1).unwrap().u8(1).unwrap();
                e.i8(-2).unwrap().bytes(point.x().unwrap()).unwrap();
                e.i8(-3).unwrap().bytes(point.y().unwrap()).unwrap();
            }
            3 => {
                if self.pin.is_some() {
                    return Err(0x33);
                }
                let secret = Secret::new(protocol, &self.key, &p.key.ok_or(0x14)?);
                let new = p.new_pin.ok_or(0x14)?;
                secret.verify(&new, &p.auth.ok_or(0x14)?)?;
                self.store(secret.decrypt(&new)?)?;
            }
            4 => {
                let secret = Secret::new(protocol, &self.key, &p.key.ok_or(0x14)?);
                let new = p.new_pin.ok_or(0x14)?;
                let hash = p.pin_hash.ok_or(0x14)?;
                secret.verify(&[new.clone(), hash.clone()].concat(), &p.auth.ok_or(0x14)?)?;
                self.check_pin(&secret.decrypt(&hash)?)?;
                self.store(secret.decrypt(&new)?)?;
                self.force_pin_change = false;
                self.token = None;
            }
            5 | 9 => {
                if sub == 9 {
                    assert!(!self.preview, "0x09 sent to a CTAP 2.0 key");
                    match p.permissions {
                        None => return Err(0x14),
                        Some(0) => return Err(0x02),
                        Some(x) if x & 0x04 != 0 && !self.cred_mgmt => return Err(0x40),
                        _ => {}
                    }
                } else if p.permissions.is_some() || p.rp_id.is_some() {
                    return Err(0x02);
                }
                if self.pin.is_none() {
                    return Err(0x35);
                }
                let secret = Secret::new(protocol, &self.key, &p.key.ok_or(0x14)?);
                self.check_pin(&secret.decrypt(&p.pin_hash.ok_or(0x14)?)?)?;
                if self.force_pin_change {
                    return Err(0x37);
                }
                self.tokens_issued += 1;
                let bytes = [0x40 + self.tokens_issued; 32];
                self.token = Some(Token {
                    bytes,
                    permissions: p.permissions.unwrap_or(0x03),
                    rp_id: p.rp_id,
                });
                e.map(1).unwrap();
                e.u8(2).unwrap().bytes(&secret.encrypt(&bytes)).unwrap();
            }
            _ => return Err(0x3e),
        }
        Ok(e.into_writer())
    }

    fn check_pin(&mut self, hash: &[u8]) -> Result<(), u8> {
        if self.retries == 0 {
            return Err(0x32);
        }
        if self.mismatches >= 3 {
            return Err(0x34);
        }
        self.retries -= 1;
        if Some(hash) != self.pin.as_deref() {
            self.mismatches += 1;
            // A new agreement key (section 6.5.5.7.2).
            self.key = SecretKey::from_slice(&sha(&self.key.to_bytes())).unwrap();
            return Err(match (self.retries, self.mismatches) {
                (0, _) => 0x32,
                (_, 3) => 0x34,
                _ => 0x31,
            });
        }
        self.retries = MAX_RETRIES;
        self.mismatches = 0;
        Ok(())
    }

    fn store(&mut self, padded: Vec<u8>) -> Result<(), u8> {
        if padded.len() != 64 {
            return Err(0x02);
        }
        let end = padded.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let pin = std::str::from_utf8(&padded[..end]).map_err(|_| 0x37)?;
        if (pin.chars().count() as u64) < self.min_pin_length {
            return Err(0x37);
        }
        self.pin = Some(sha(pin.as_bytes())[..16].to_vec());
        self.retries = MAX_RETRIES;
        Ok(())
    }

    /// `makeCredential` and `getAssertion` with ES256, packed self attestation
    /// and `hmac-secret`.
    fn credential(&mut self, command: u8, body: &[u8]) -> Result<Vec<u8>, u8> {
        let make = command == 0x01;
        let r = Request::parse(make, body);
        let mut verified = false;
        if let Some(auth) = &r.auth {
            let protocol = r.protocol.ok_or(0x14)?;
            let token = self.token.as_ref().ok_or(0x33)?;
            let len = if protocol == 1 { 16 } else { 32 };
            let permission = if make { 0x01 } else { 0x02 };
            if auth[..] != hmac(&token.bytes, &r.client_data_hash)[..len]
                || token.permissions & permission == 0
                || token.rp_id.as_ref().is_some_and(|id| *id != r.rp_id)
            {
                return Err(0x33);
            }
            verified = true;
        } else if r.uv {
            // No built-in user verification here.
            return Err(0x2c);
        } else if make && self.pin.is_some() && (r.rk || !self.make_cred_uv_not_rqd) {
            return Err(0x36);
        }
        let mut flags = 0x01 | if verified { 0x04 } else { 0 };
        let mut extensions = Vec::new();
        let index = if make {
            let seed = sha(&[&[self.passkeys.len() as u8], r.rp_id.as_bytes()].concat());
            self.passkeys.push(Passkey {
                rp_id: r.rp_id.clone(),
                id: seed,
                key: SigningKey::from_slice(&sha(&seed)).unwrap(),
                random: [sha(b"with uv"), sha(b"without uv")],
            });
            if r.hmac_secret_wanted {
                let mut e = Enc::new(Vec::new());
                e.map(1).unwrap();
                e.str("hmac-secret").unwrap().bool(true).unwrap();
                extensions = e.into_writer();
            }
            self.passkeys.len() - 1
        } else {
            let index = self
                .passkeys
                .iter()
                .position(|p| p.rp_id == r.rp_id)
                .ok_or(0x2e)?;
            if let Some(salts) = &r.hmac_secret {
                let secret = Secret::new(salts.protocol, &self.key, &salts.key);
                secret.verify(&salts.encrypted, &salts.auth)?;
                let random = self.passkeys[index].random[usize::from(!verified)];
                let output: Vec<u8> = secret
                    .decrypt(&salts.encrypted)?
                    .chunks(32)
                    .flat_map(|salt| hmac(&random, salt))
                    .collect();
                let mut e = Enc::new(Vec::new());
                e.map(1).unwrap();
                e.str("hmac-secret").unwrap();
                e.bytes(&secret.encrypt(&output)).unwrap();
                extensions = e.into_writer();
            }
            index
        };
        flags |= if extensions.is_empty() { 0 } else { 0x80 };
        flags |= if make { 0x40 } else { 0 };
        let passkey = &self.passkeys[index];
        let mut data = sha(r.rp_id.as_bytes()).to_vec();
        data.push(flags);
        data.extend(1u32.to_be_bytes());
        if make {
            let point = passkey.key.verifying_key().to_encoded_point(false);
            data.extend([0xaa; 16]);
            data.extend(32u16.to_be_bytes());
            data.extend(passkey.id);
            let mut e = Enc::new(Vec::new());
            e.map(5).unwrap();
            e.u8(1).unwrap().u8(2).unwrap();
            e.u8(3).unwrap().i8(-7).unwrap();
            e.i8(-1).unwrap().u8(1).unwrap();
            e.i8(-2).unwrap().bytes(point.x().unwrap()).unwrap();
            e.i8(-3).unwrap().bytes(point.y().unwrap()).unwrap();
            data.extend(e.into_writer());
        }
        data.extend(extensions);
        let signature: Signature = passkey.key.sign(&[&data[..], &r.client_data_hash].concat());
        let signature = signature.to_der();
        let mut e = Enc::new(Vec::new());
        e.map(3).unwrap();
        if make {
            e.u8(1).unwrap().str("packed").unwrap();
            e.u8(2).unwrap().bytes(&data).unwrap();
            e.u8(3).unwrap().map(2).unwrap();
            e.str("alg").unwrap().i8(-7).unwrap();
            e.str("sig").unwrap().bytes(signature.as_bytes()).unwrap();
        } else {
            e.u8(1).unwrap().map(2).unwrap();
            e.str("id").unwrap().bytes(&passkey.id).unwrap();
            e.str("type").unwrap().str("public-key").unwrap();
            e.u8(2).unwrap().bytes(&data).unwrap();
            e.u8(3).unwrap().bytes(signature.as_bytes()).unwrap();
        }
        Ok(e.into_writer())
    }

    fn manage(&mut self, command: u8, body: &[u8]) -> Result<Vec<u8>, u8> {
        let p = Params::parse_management(body);
        let sub = p.sub_command;
        self.log.push((command, sub));
        if matches!(sub, 3 | 5) {
            assert!(p.auth.is_none() && p.protocol.is_none() && p.raw.is_none());
        } else {
            self.cursor = Cursor::None;
            let auth = p.auth.ok_or(0x36)?;
            let protocol = p.protocol.ok_or(0x14)?;
            let token = self.token.as_ref().ok_or(0x33)?;
            let message = [vec![sub as u8], p.raw.clone().unwrap_or_default()].concat();
            let expected = hmac(&token.bytes, &message);
            let len = if protocol == 1 { 16 } else { 32 };
            // Preview keys accept the default permissions.
            let allowed = self.preview || token.permissions & 0x04 != 0;
            if auth != expected[..len] || !allowed || token.rp_id.is_some() {
                return Err(0x33);
            }
        }
        let mut e = Enc::new(Vec::new());
        match sub {
            1 => {
                e.map(2).unwrap();
                e.u8(1).unwrap().u64(self.credentials.len() as u64).unwrap();
                e.u8(2).unwrap().u8(20).unwrap();
            }
            2 | 3 => {
                let mut total = None;
                if sub == 2 {
                    let mut rps: Vec<String> =
                        self.credentials.iter().map(|c| c.rp_id.clone()).collect();
                    rps.dedup();
                    if rps.is_empty() {
                        return if self.empty_list_is_ok {
                            Ok(Vec::new())
                        } else {
                            Err(0x2e)
                        };
                    }
                    total = Some(rps.len());
                    self.cursor = Cursor::Rps(rps.into());
                }
                let Cursor::Rps(rest) = &mut self.cursor else {
                    return Err(0x30);
                };
                let rp = rest.pop_front().ok_or(0x30)?;
                e.map(2 + u64::from(total.is_some())).unwrap();
                e.u8(3).unwrap().map(2).unwrap();
                e.str("id").unwrap().str(&rp).unwrap();
                e.str("name")
                    .unwrap()
                    .str(&format!("Name of {rp}"))
                    .unwrap();
                e.u8(4).unwrap().bytes(&sha(rp.as_bytes())).unwrap();
                if let Some(total) = total {
                    e.u8(5).unwrap().u64(total as u64).unwrap();
                }
            }
            4 | 5 => {
                let mut total = None;
                if sub == 4 {
                    let hash = p.rp_id_hash.ok_or(0x14)?;
                    let found: VecDeque<Cred> = self
                        .credentials
                        .iter()
                        .filter(|c| sha(c.rp_id.as_bytes())[..] == hash[..])
                        .cloned()
                        .collect();
                    if found.is_empty() {
                        return Err(0x2e);
                    }
                    total = Some(found.len());
                    self.cursor = Cursor::Creds(found);
                }
                let Cursor::Creds(rest) = &mut self.cursor else {
                    return Err(0x30);
                };
                let c = rest.pop_front().ok_or(0x30)?;
                e.map(4 + u64::from(total.is_some())).unwrap();
                e.u8(6).unwrap().map(3).unwrap();
                e.str("id").unwrap().bytes(&c.user_id).unwrap();
                e.str("name").unwrap().str(&c.user_name).unwrap();
                e.str("displayName").unwrap().str(&c.user_name).unwrap();
                e.u8(7).unwrap().map(2).unwrap();
                e.str("id").unwrap().bytes(&c.id).unwrap();
                e.str("type").unwrap().str("public-key").unwrap();
                // A public key, which the client skips.
                e.u8(8).unwrap().map(2).unwrap();
                e.u8(1).unwrap().u8(3).unwrap();
                e.i8(-1).unwrap().bytes(&[9; 256]).unwrap();
                if let Some(total) = total {
                    e.u8(9).unwrap().u64(total as u64).unwrap();
                }
                e.u8(10).unwrap().u8(1).unwrap();
            }
            6 => {
                let id = p.credential_id.ok_or(0x14)?;
                let index = self.credentials.iter().position(|c| c.id == id);
                self.credentials.remove(index.ok_or(0x2e)?);
            }
            _ => return Err(0x3e),
        }
        Ok(e.into_writer())
    }
}

/// Checks the CTAP2 canonical form (section 8) of the next item.
fn canonical(d: &mut Decoder<'_>, depth: usize) {
    let start = d.position();
    let head = d.input()[start];
    let (info, argument) = (head & 0x1f, &d.input()[start + 1..]);
    let value = match info {
        0..=23 => u64::from(info),
        24..=27 => argument[..1 << (info - 24)]
            .iter()
            .fold(0, |v, &b| v << 8 | u64::from(b)),
        _ => panic!("indefinite or reserved length"),
    };
    let minimum = [24, 0x100, 0x1_0000, 0x1_0000_0000];
    if (24..=27).contains(&info) && head >> 5 != 7 {
        assert!(value >= minimum[usize::from(info - 24)], "long integer");
    }
    match d.datatype().unwrap() {
        Type::Map | Type::Array => assert!(depth <= 4, "nested too deep"),
        _ => {}
    }
    match head >> 5 {
        4 => {
            for _ in 0..d.array().unwrap().unwrap() {
                canonical(d, depth + 1);
            }
        }
        5 => {
            let mut previous: Option<Vec<u8>> = None;
            for _ in 0..d.map().unwrap().unwrap() {
                let from = d.position();
                canonical(d, depth + 1);
                let key = d.input()[from..d.position()].to_vec();
                if let Some(previous) = &previous {
                    let order = |k: &[u8]| (k[0] >> 5, k.len(), k.to_vec());
                    assert!(order(previous) < order(&key), "map keys out of order");
                }
                previous = Some(key);
                canonical(d, depth + 1);
            }
        }
        _ => d.skip().unwrap(),
    }
}

/// The `hmac-secret` input of a `getAssertion`.
struct Salts {
    key: [u8; 65],
    encrypted: Vec<u8>,
    auth: Vec<u8>,
    protocol: u8,
}

#[derive(Default)]
struct Request {
    client_data_hash: Vec<u8>,
    rp_id: String,
    uv: bool,
    rk: bool,
    auth: Option<Vec<u8>>,
    protocol: Option<u8>,
    hmac_secret_wanted: bool,
    hmac_secret: Option<Salts>,
}

impl Request {
    fn parse(make: bool, body: &[u8]) -> Self {
        let mut d = Decoder::new(body);
        let mut r = Self::default();
        let (hash, extensions, options, auth, protocol) = if make {
            (1, 6, 7, 8, 9)
        } else {
            (2, 4, 5, 6, 7)
        };
        for _ in 0..d.map().unwrap().unwrap() {
            let key = d.u8().unwrap();
            if key == hash {
                r.client_data_hash = d.bytes().unwrap().to_vec();
            } else if make && key == 2 {
                for _ in 0..d.map().unwrap().unwrap() {
                    if d.str().unwrap() == "id" {
                        r.rp_id = d.str().unwrap().into();
                    } else {
                        d.skip().unwrap();
                    }
                }
            } else if !make && key == 1 {
                r.rp_id = d.str().unwrap().into();
            } else if key == extensions {
                for _ in 0..d.map().unwrap().unwrap() {
                    if d.str().unwrap() != "hmac-secret" {
                        d.skip().unwrap();
                    } else if make {
                        r.hmac_secret_wanted = d.bool().unwrap();
                    } else {
                        r.hmac_secret = Some(salts(&mut d));
                    }
                }
            } else if key == options {
                for _ in 0..d.map().unwrap().unwrap() {
                    match d.str().unwrap() {
                        "uv" => r.uv = d.bool().unwrap(),
                        "rk" => r.rk = d.bool().unwrap(),
                        _ => d.skip().unwrap(),
                    }
                }
            } else if key == auth {
                r.auth = Some(d.bytes().unwrap().to_vec());
            } else if key == protocol {
                r.protocol = Some(d.u8().unwrap());
            } else {
                d.skip().unwrap();
            }
        }
        r
    }
}

fn salts(d: &mut Decoder<'_>) -> Salts {
    let len = d.map().unwrap().unwrap();
    assert_eq!(d.u8().unwrap(), 1);
    let key = cose(d);
    assert_eq!(d.u8().unwrap(), 2);
    let encrypted = d.bytes().unwrap().to_vec();
    assert_eq!(d.u8().unwrap(), 3);
    let auth = d.bytes().unwrap().to_vec();
    let mut protocol = 1;
    if len == 4 {
        assert_eq!(d.u8().unwrap(), 4);
        protocol = d.u8().unwrap();
    }
    Salts {
        key,
        encrypted,
        auth,
        protocol,
    }
}

#[derive(Default)]
struct Params {
    protocol: Option<u8>,
    sub_command: u64,
    key: Option<[u8; 65]>,
    auth: Option<Vec<u8>>,
    new_pin: Option<Vec<u8>>,
    pin_hash: Option<Vec<u8>>,
    permissions: Option<u8>,
    rp_id: Option<String>,
    raw: Option<Vec<u8>>,
    rp_id_hash: Option<Vec<u8>>,
    credential_id: Option<Vec<u8>>,
}

impl Params {
    fn parse(body: &[u8]) -> Self {
        let mut d = Decoder::new(body);
        let mut p = Self::default();
        for _ in 0..d.map().unwrap().unwrap() {
            match d.u8().unwrap() {
                1 => p.protocol = Some(d.u8().unwrap()),
                2 => p.sub_command = d.u64().unwrap(),
                3 => p.key = Some(cose(&mut d)),
                4 => p.auth = Some(d.bytes().unwrap().to_vec()),
                5 => p.new_pin = Some(d.bytes().unwrap().to_vec()),
                6 => p.pin_hash = Some(d.bytes().unwrap().to_vec()),
                9 => p.permissions = Some(d.u8().unwrap()),
                10 => p.rp_id = Some(d.str().unwrap().into()),
                key => panic!("unknown clientPIN parameter {key}"),
            }
        }
        p
    }

    fn parse_management(body: &[u8]) -> Self {
        let mut d = Decoder::new(body);
        let mut p = Self::default();
        for _ in 0..d.map().unwrap().unwrap() {
            match d.u8().unwrap() {
                1 => p.sub_command = d.u64().unwrap(),
                2 => {
                    let from = d.position();
                    for _ in 0..d.map().unwrap().unwrap() {
                        match d.u8().unwrap() {
                            1 => p.rp_id_hash = Some(d.bytes().unwrap().to_vec()),
                            2 => {
                                assert_eq!(d.map().unwrap(), Some(2));
                                assert_eq!(d.str().unwrap(), "id");
                                p.credential_id = Some(d.bytes().unwrap().to_vec());
                                assert_eq!(d.str().unwrap(), "type");
                                assert_eq!(d.str().unwrap(), "public-key");
                            }
                            key => panic!("unknown sub parameter {key}"),
                        }
                    }
                    p.raw = Some(body[from..d.position()].to_vec());
                }
                3 => p.protocol = Some(d.u8().unwrap()),
                4 => p.auth = Some(d.bytes().unwrap().to_vec()),
                key => panic!("unknown management parameter {key}"),
            }
        }
        p
    }
}

/// The platform's key, which may hold only these five parameters.
fn cose(d: &mut Decoder<'_>) -> [u8; 65] {
    let mut point = [4; 65];
    assert_eq!(d.map().unwrap(), Some(5));
    for (label, value) in [(1, 2), (3, -25), (-1, 1)] {
        assert_eq!(d.i8().unwrap(), label);
        assert_eq!(d.i8().unwrap(), value);
    }
    assert_eq!(d.i8().unwrap(), -2);
    point[1..33].copy_from_slice(d.bytes().unwrap());
    assert_eq!(d.i8().unwrap(), -3);
    point[33..].copy_from_slice(d.bytes().unwrap());
    point
}

pub fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap();
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// One side of a PIN/UV auth protocol's shared secret. Both sides derive the
/// same, so a test can stand in for the computer with it.
pub struct Secret {
    protocol: u8,
    hmac_key: [u8; 32],
    aes_key: [u8; 32],
}

impl Secret {
    pub fn new(protocol: u8, key: &SecretKey, peer: &[u8; 65]) -> Self {
        let peer = PublicKey::from_sec1_bytes(peer).expect("point off the curve");
        let z = p256::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine());
        let z = z.raw_secret_bytes();
        let (mut hmac_key, mut aes_key) = (sha(z), sha(z));
        if protocol == 2 {
            let hkdf = Hkdf::<Sha256>::new(Some(&[0; 32]), z);
            hkdf.expand(b"CTAP2 HMAC key", &mut hmac_key).unwrap();
            hkdf.expand(b"CTAP2 AES key", &mut aes_key).unwrap();
        }
        Self {
            protocol,
            hmac_key,
            aes_key,
        }
    }

    pub fn authenticate(&self, message: &[u8]) -> Vec<u8> {
        let len = if self.protocol == 1 { 16 } else { 32 };
        hmac(&self.hmac_key, message)[..len].to_vec()
    }

    pub fn verify(&self, message: &[u8], tag: &[u8]) -> Result<(), u8> {
        let len = if self.protocol == 1 { 16 } else { 32 };
        if tag == &hmac(&self.hmac_key, message)[..len] {
            Ok(())
        } else {
            Err(0x33)
        }
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Vec<u8> {
        let iv = if self.protocol == 1 {
            [0; 16]
        } else {
            [0x5c; 16]
        };
        let data = cbc::Encryptor::<aes::Aes256>::new(&self.aes_key.into(), &iv.into())
            .encrypt_padded_vec_mut::<NoPadding>(plaintext);
        if self.protocol == 1 {
            data
        } else {
            [iv.to_vec(), data].concat()
        }
    }

    pub fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, u8> {
        let (iv, data) = if self.protocol == 1 {
            ([0; 16], ciphertext)
        } else {
            let (iv, data) = ciphertext.split_first_chunk::<16>().ok_or(0x33)?;
            (*iv, data)
        };
        cbc::Decryptor::<aes::Aes256>::new(&self.aes_key.into(), &iv.into())
            .decrypt_padded_vec_mut::<NoPadding>(data)
            .map_err(|_| 0x33)
    }
}

/// The fake without a transport underneath.
impl Transport for Fake {
    type Error = ();

    fn transact<O>(&mut self, request: &[u8], read: impl FnOnce(&[u8]) -> O) -> Result<O, ()> {
        Ok(read(&self.handle(request)))
    }
}

/// The fake behind CTAPHID reports.
pub struct Pipe {
    pub fake: Fake,
    pub cid: u32,
    reassembler: Reassembler<1024>,
    pub inbox: VecDeque<Report>,
    /// Keepalives sent before each response.
    pub keepalives: usize,
    /// Never answer.
    pub silent: bool,
    pub cancel_on_keepalive: bool,
    pub cancels: usize,
    held: Vec<Report>,
}

impl Pipe {
    pub fn new(fake: Fake) -> Self {
        Self {
            fake,
            cid: 0x0102_0304,
            reassembler: Reassembler::new(),
            inbox: VecDeque::new(),
            keepalives: 0,
            silent: false,
            cancel_on_keepalive: false,
            cancels: 0,
            held: Vec::new(),
        }
    }

    fn respond(&self, data: &[u8]) -> Vec<Report> {
        Fragmenter::new(self.cid, Command::CBOR, data)
            .unwrap()
            .collect()
    }
}

impl ReportPipe for Pipe {
    type Error = &'static str;

    fn send(&mut self, report: &Report) -> Result<(), Self::Error> {
        let Some(message) = self.reassembler.push(report).map_err(|_| "framing")? else {
            return Ok(());
        };
        assert_eq!(message.cid, self.cid);
        if message.command == Command::CANCEL {
            self.cancels += 1;
            // Only a request that was not answered yet gets a reply.
            if !self.held.is_empty() {
                self.held.clear();
                let reply = self.respond(&[0x2d]);
                self.inbox.extend(reply);
            }
            return Ok(());
        }
        if message.command == Command::INIT {
            self.held.clear();
            let reply = InitResponse {
                nonce: message.data.try_into().unwrap(),
                channel: self.cid,
                protocol_version: 2,
                device_version: [5, 4, 3],
                capabilities: Capabilities(Capabilities::CBOR),
            };
            let reply = Fragmenter::new(self.cid, Command::INIT, &reply.encode())
                .unwrap()
                .collect::<Vec<_>>();
            self.inbox.extend(reply);
            return Ok(());
        }
        assert_eq!(message.command, Command::CBOR);
        let request = message.data.to_vec();
        if self.silent {
            return Ok(());
        }
        let response = self.fake.handle(&request);
        let response = self.respond(&response);
        for _ in 0..self.keepalives {
            self.inbox
                .push_back(keepalive_packet(self.cid, KeepaliveStatus::UP_NEEDED));
        }
        if self.cancel_on_keepalive {
            self.held = response;
        } else {
            self.inbox.extend(response);
        }
        Ok(())
    }

    fn receive(&mut self, _timeout_ms: u32) -> Result<Option<Report>, Self::Error> {
        Ok(self.inbox.pop_front())
    }

    fn keepalive(&mut self, status: KeepaliveStatus) -> bool {
        assert_eq!(status, KeepaliveStatus::UP_NEEDED);
        self.cancel_on_keepalive
    }
}
