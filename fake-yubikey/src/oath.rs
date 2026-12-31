//! A made-up smart card interface with Yubico's OATH applet on it, for tests
//! and the emulator. It answers CCID messages (USB CCID rev 1.1 §6) with the
//! applet's side of the YKOATH protocol.

use std::collections::VecDeque;

use hmac::{Hmac, Mac};
use sha1::Sha1;

/// Answers with more than this come in parts.
const PART: usize = 255;
/// Time extensions before the card gives up on a touch, or gets one.
const EXTENSIONS: usize = 3;
const DEVICE_ID: [u8; 8] = *b"fakeoath";
const CHALLENGE: [u8; 8] = [9, 8, 7, 6, 5, 4, 3, 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    NoApplet,
    /// "Generic error" for every calculation.
    Status,
    /// An answer that is not TLVs.
    Garbled,
    /// No answer at all.
    Silent,
}

#[derive(Clone)]
pub struct Credential {
    name: Vec<u8>,
    seed: Vec<u8>,
    digits: u8,
    hotp: bool,
    pub touch: bool,
}

impl Credential {
    pub fn totp(name: &str, seed: &[u8], digits: u8) -> Self {
        Self {
            name: name.as_bytes().to_vec(),
            seed: seed.to_vec(),
            digits,
            hotp: false,
            touch: false,
        }
    }

    pub fn hotp(name: &str, seed: &[u8], digits: u8) -> Self {
        Self {
            hotp: true,
            ..Self::totp(name, seed, digits)
        }
    }
}

#[derive(Default)]
pub struct Card {
    pub credentials: Vec<Credential>,
    /// The key derived from the password.
    access: Option<[u8; 16]>,
    unlocked: bool,
    /// The next touch credential gets its touch; used up by it.
    pub touched: bool,
    /// The status word of a touch that never came, instead of 0x6985.
    pub missed_touch: Option<[u8; 2]>,
    /// Answers `VALIDATE` without knowing the key.
    pub forge_proof: bool,
    pub fault: Option<Fault>,
    /// CCID messages received.
    pub messages: usize,
    /// `SEND REMAINING` commands received.
    pub parts: usize,
    remaining: Vec<u8>,
    /// Bulk-IN transfers not yet read, one message each.
    out: VecDeque<Vec<u8>>,
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if value.len() > 0x7F {
        out.push(0x81);
    }
    out.push(value.len() as u8);
    out.extend_from_slice(value);
    out
}

fn value_of(mut data: &[u8], tag: u8) -> Option<&[u8]> {
    while let [found, length, rest @ ..] = data {
        let (value, rest) = rest.split_at_checked(usize::from(*length))?;
        if *found == tag {
            return Some(value);
        }
        data = rest;
    }
    None
}

/// The digit count and RFC 4226 §5.3 truncation.
fn truncated(credential: &Credential, challenge: &[u8]) -> Vec<u8> {
    let mac = hmac(&credential.seed, challenge);
    let at = usize::from(mac[mac.len() - 1] & 0x0F);
    let mut out = vec![credential.digits];
    out.extend_from_slice(&mac[at..at + 4]);
    out[1] &= 0x7F;
    out
}

impl Card {
    pub fn new(credentials: Vec<Credential>) -> Self {
        Self {
            credentials,
            ..Self::default()
        }
    }

    pub fn set_password(&mut self, password: Option<&[u8]>) {
        self.access = password.map(|password| {
            let mut key = [0; 16];
            pbkdf2::pbkdf2_hmac::<Sha1>(password, &DEVICE_ID, 1000, &mut key);
            key
        });
    }

    pub fn requires_touch(&self, name: &[u8]) -> bool {
        self.credentials.iter().any(|c| c.name == name && c.touch)
    }

    /// Takes one bulk-OUT message.
    pub fn bulk_out(&mut self, message: &[u8]) {
        self.messages += 1;
        if self.fault == Some(Fault::Silent) || message.len() < 10 {
            return;
        }
        let (kind, seq, data) = (message[0], message[6], &message[10..]);
        match kind {
            // Power on: any answer to reset will do.
            0x62 => {
                self.unlocked = false;
                self.remaining.clear();
                self.answer(0x80, seq, 0, &[0x3B, 0x80, 0x01]);
            }
            0x63 => self.answer(0x81, seq, 1, &[]),
            0x6F => {
                let (response, waits) = self.apdu(data);
                for _ in 0..waits {
                    self.answer(0x80, seq, 2 << 6, &[]);
                }
                self.answer(0x80, seq, 0, &response);
            }
            _ => self.answer(0x81, seq, 1 << 6, &[]),
        }
    }

    /// Gives what is waiting on bulk-IN, at most a packet at a time; `None`
    /// when there is nothing, as a timeout would.
    pub fn bulk_in(&mut self, buf: &mut [u8]) -> Option<usize> {
        let message = self.out.front_mut()?;
        let n = message.len().min(64).min(buf.len());
        buf[..n].copy_from_slice(&message[..n]);
        message.drain(..n);
        if message.is_empty() {
            self.out.pop_front();
        }
        Some(n)
    }

    fn answer(&mut self, kind: u8, seq: u8, status: u8, data: &[u8]) {
        let mut message = vec![kind];
        message.extend((data.len() as u32).to_le_bytes());
        message.extend([0, seq, status, 0, 0]);
        message.extend(data);
        self.out.push_back(message);
    }

    /// The response APDU and how many time extensions precede it.
    fn apdu(&mut self, apdu: &[u8]) -> (Vec<u8>, usize) {
        let [_, ins, p1, _, rest @ ..] = apdu else {
            return (vec![0x67, 0x00], 0);
        };
        let data = rest.get(1..).unwrap_or_default();
        if *ins == 0xA5 {
            self.parts += 1;
            let rest = std::mem::take(&mut self.remaining);
            return (self.part(rest), 0);
        }
        let mut waits = 0;
        let response = match (*ins, *p1) {
            (0xA4, 0x04) => self.select(data),
            (0xA3, _) => self.validate(data),
            _ if self.access.is_some() && !self.unlocked => Err([0x69, 0x82]),
            (0xA1, _) => Ok(self.list()),
            (0xA4, _) => self.calculate_all(data),
            (0xA2, _) => self.calculate(data, &mut waits),
            _ => Err([0x6D, 0x00]),
        };
        let response = match response {
            Ok(body) => self.part(body),
            Err(status) => status.to_vec(),
        };
        (response, waits)
    }

    fn part(&mut self, mut body: Vec<u8>) -> Vec<u8> {
        if body.len() > PART {
            self.remaining = body.split_off(PART);
            body.extend([0x61, self.remaining.len().min(255) as u8]);
        } else {
            body.extend([0x90, 0x00]);
        }
        body
    }

    fn select(&mut self, aid: &[u8]) -> Result<Vec<u8>, [u8; 2]> {
        if self.fault == Some(Fault::NoApplet) || aid != [0xA0, 0, 0, 5, 0x27, 0x21, 1] {
            return Err([0x6A, 0x82]);
        }
        let mut out = tlv(0x79, &[5, 4, 3]);
        out.extend(tlv(0x71, &DEVICE_ID));
        if self.access.is_some() {
            out.extend(tlv(0x74, &CHALLENGE));
            out.extend(tlv(0x7B, &[1]));
        }
        Ok(out)
    }

    fn validate(&mut self, data: &[u8]) -> Result<Vec<u8>, [u8; 2]> {
        let key = self.access.ok_or([0x69, 0x84])?;
        let (Some(response), Some(challenge)) = (value_of(data, 0x75), value_of(data, 0x74)) else {
            return Err([0x6A, 0x80]);
        };
        if response != hmac(&key, &CHALLENGE) {
            return Err([0x6A, 0x80]);
        }
        self.unlocked = true;
        let key = if self.forge_proof { [0; 16] } else { key };
        Ok(tlv(0x75, &hmac(&key, challenge)))
    }

    fn list(&self) -> Vec<u8> {
        self.credentials
            .iter()
            .flat_map(|c| {
                let mut value = vec![if c.hotp { 0x11 } else { 0x21 }];
                value.extend(&c.name);
                tlv(0x72, &value)
            })
            .collect()
    }

    fn calculate_all(&self, data: &[u8]) -> Result<Vec<u8>, [u8; 2]> {
        match self.fault {
            Some(Fault::Status) => return Err([0x65, 0x81]),
            Some(Fault::Garbled) => return Ok(vec![0x71, 0x40, 1]),
            _ => {}
        }
        let challenge = value_of(data, 0x74).ok_or([0x6A, 0x80])?;
        let mut out = Vec::new();
        for c in &self.credentials {
            out.extend(tlv(0x71, &c.name));
            out.extend(match (c.hotp, c.touch) {
                (true, _) => tlv(0x77, &[c.digits]),
                (_, true) => tlv(0x7C, &[c.digits]),
                _ => tlv(0x76, &truncated(c, challenge)),
            });
        }
        Ok(out)
    }

    fn calculate(&mut self, data: &[u8], waits: &mut usize) -> Result<Vec<u8>, [u8; 2]> {
        let (Some(name), Some(challenge)) = (value_of(data, 0x71), value_of(data, 0x74)) else {
            return Err([0x6A, 0x80]);
        };
        let found = self.credentials.iter().find(|c| c.name == name);
        let credential = found.ok_or([0x69, 0x84])?;
        if credential.touch {
            *waits = EXTENSIONS;
            if !std::mem::take(&mut self.touched) {
                // What a YubiKey answers here is not documented.
                return Err(self.missed_touch.unwrap_or([0x69, 0x85]));
            }
        }
        Ok(tlv(0x76, &truncated(credential, challenge)))
    }
}
