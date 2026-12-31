//! PINs, tokens and the platform side of PIN/UV auth protocols one and two
//! (sections 6.5.4, 6.5.6 and 6.5.7).

use core::fmt;

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hkdf::Hkdf;
use hmac::{Hmac, Mac as _};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::link::{Entropy, EntropyUnavailable};

/// Longest PIN, in UTF-8 bytes (section 6.5.1).
pub const MAX_PIN_LEN: usize = 63;
/// Shortest PIN any authenticator accepts.
pub const MIN_PIN_CODE_POINTS: usize = 4;
/// Length of [`PinHash`].
pub const PIN_HASH_LEN: usize = 16;
pub(crate) const PADDED_PIN_LEN: usize = 64;
const BLOCK: usize = 16;
const SECRET_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinError {
    TooShort,
    TooLong,
    /// A PIN cannot hold a zero byte: it is padded with them.
    Nul,
}

/// A PIN as typed, borrowed from the caller, who has to wipe it.
#[derive(Clone, Copy)]
pub struct Pin<'a>(&'a str);

impl<'a> Pin<'a> {
    pub fn new(pin: &'a str) -> Result<Self, PinError> {
        if pin.len() > MAX_PIN_LEN {
            Err(PinError::TooLong)
        } else if pin.bytes().any(|b| b == 0) {
            Err(PinError::Nul)
        } else if pin.chars().count() < MIN_PIN_CODE_POINTS {
            Err(PinError::TooShort)
        } else {
            Ok(Self(pin))
        }
    }

    pub fn hash(&self) -> PinHash {
        let mut digest = Sha256::digest(self.0.as_bytes());
        let mut hash = [0; PIN_HASH_LEN];
        hash.copy_from_slice(&digest[..PIN_HASH_LEN]);
        digest.as_mut_slice().zeroize();
        PinHash(hash)
    }

    pub(crate) fn code_points(&self) -> usize {
        self.0.chars().count()
    }

    pub(crate) fn padded(&self) -> [u8; PADDED_PIN_LEN] {
        let mut padded = [0; PADDED_PIN_LEN];
        padded[..self.0.len()].copy_from_slice(self.0.as_bytes());
        padded
    }
}

impl fmt::Debug for Pin<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pin(..)")
    }
}

/// `LEFT(SHA-256(pin), 16)`: what proves knowledge of the PIN, and what the
/// PIN cache holds. As secret as the PIN.
pub struct PinHash(pub(crate) [u8; PIN_HASH_LEN]);

impl Drop for PinHash {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for PinHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinHash(..)")
    }
}

/// What a token may be used for (section 6.5.5.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions(pub u8);

impl Permissions {
    pub const MAKE_CREDENTIAL: Self = Self(0x01);
    pub const GET_ASSERTION: Self = Self(0x02);
    pub const CREDENTIAL_MANAGEMENT: Self = Self(0x04);
    pub const BIO_ENROLLMENT: Self = Self(0x08);
    pub const LARGE_BLOB_WRITE: Self = Self(0x10);
    pub const AUTHENTICATOR_CONFIG: Self = Self(0x20);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    One,
    Two,
}

impl Protocol {
    pub fn number(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Two => 2,
        }
    }

    pub(crate) fn from_number(number: u64) -> Option<Self> {
        match number {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            _ => None,
        }
    }
}

/// An output of `authenticate`: 16 bytes in protocol one, 32 in two.
pub(crate) struct Tag {
    bytes: [u8; 32],
    len: usize,
}

impl Tag {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn authenticate(protocol: Protocol, key: &[u8], parts: &[&[u8]]) -> Tag {
    // HMAC takes a key of any length, so this cannot fail.
    let Ok(mut mac) = <Hmac<Sha256> as hmac::Mac>::new_from_slice(key) else {
        unreachable!("HMAC accepts every key length");
    };
    for part in parts {
        mac.update(part);
    }
    Tag {
        bytes: mac.finalize().into_bytes().into(),
        len: match protocol {
            Protocol::One => 16,
            Protocol::Two => 32,
        },
    }
}

/// A `pinUvAuthToken`, decrypted.
pub struct Token {
    protocol: Protocol,
    bytes: [u8; SECRET_LEN],
    len: usize,
}

impl Token {
    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// The token itself, for PIN on key mode to pass to the computer.
    pub fn expose(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub(crate) fn authenticate(&self, parts: &[&[u8]]) -> Tag {
        authenticate(self.protocol, self.expose(), parts)
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// An affine P-256 point, as a `COSE_Key` carries it.
#[derive(Clone, Copy)]
pub(crate) struct Point {
    pub(crate) x: [u8; 32],
    pub(crate) y: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CryptoError {
    /// The authenticator's data is not a valid point or ciphertext.
    Invalid,
    Entropy,
}

impl From<EntropyUnavailable> for CryptoError {
    fn from(_: EntropyUnavailable) -> Self {
        Self::Entropy
    }
}

/// The secret shared with the authenticator for one `clientPIN` exchange.
pub(crate) struct SharedSecret {
    protocol: Protocol,
    hmac_key: [u8; SECRET_LEN],
    aes_key: [u8; SECRET_LEN],
}

impl Drop for SharedSecret {
    fn drop(&mut self) {
        self.hmac_key.zeroize();
        self.aes_key.zeroize();
    }
}

fn ephemeral_key(entropy: &mut impl Entropy) -> Result<SecretKey, CryptoError> {
    let mut bytes = [0; 32];
    // A working source misses the range about once in 2^32 draws.
    for _ in 0..4 {
        entropy.fill(&mut bytes)?;
        let key = SecretKey::from_slice(&bytes);
        bytes.zeroize();
        if let Ok(key) = key {
            return Ok(key);
        }
    }
    Err(CryptoError::Entropy)
}

impl SharedSecret {
    /// `encapsulate`: a fresh key pair, its public half and the secret.
    pub(crate) fn encapsulate(
        protocol: Protocol,
        peer: &Point,
        entropy: &mut impl Entropy,
    ) -> Result<(Point, Self), CryptoError> {
        let mut sec1 = [4; 65];
        sec1[1..33].copy_from_slice(&peer.x);
        sec1[33..].copy_from_slice(&peer.y);
        // Fails for a point that is not on the curve.
        let peer = PublicKey::from_sec1_bytes(&sec1).map_err(|_| CryptoError::Invalid)?;

        let key = ephemeral_key(entropy)?;
        let public = key.public_key().to_encoded_point(false);
        let (Some(x), Some(y)) = (public.x(), public.y()) else {
            return Err(CryptoError::Invalid);
        };
        let public = Point {
            x: (*x).into(),
            y: (*y).into(),
        };

        let z = p256::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine());
        let mut secret = Self {
            protocol,
            hmac_key: [0; SECRET_LEN],
            aes_key: [0; SECRET_LEN],
        };
        match protocol {
            Protocol::One => {
                secret.hmac_key = Sha256::digest(z.raw_secret_bytes()).into();
                secret.aes_key = secret.hmac_key;
            }
            Protocol::Two => {
                let hkdf = Hkdf::<Sha256>::new(Some(&[0; 32]), z.raw_secret_bytes());
                hkdf.expand(b"CTAP2 HMAC key", &mut secret.hmac_key)
                    .and_then(|()| hkdf.expand(b"CTAP2 AES key", &mut secret.aes_key))
                    .map_err(|_| CryptoError::Invalid)?;
            }
        }
        Ok((public, secret))
    }

    pub(crate) fn authenticate(&self, parts: &[&[u8]]) -> Tag {
        authenticate(self.protocol, &self.hmac_key, parts)
    }

    /// Encrypts whole blocks into `out` and returns the ciphertext's length:
    /// the plaintext's, plus the IV in protocol two.
    pub(crate) fn encrypt(
        &self,
        plaintext: &[u8],
        out: &mut [u8],
        entropy: &mut impl Entropy,
    ) -> Result<usize, CryptoError> {
        let mut iv = [0; BLOCK];
        let start = match self.protocol {
            Protocol::One => 0,
            Protocol::Two => {
                entropy.fill(&mut iv)?;
                BLOCK
            }
        };
        let end = start + plaintext.len();
        let out = out.get_mut(..end).ok_or(CryptoError::Invalid)?;
        out[..start].copy_from_slice(&iv[..start]);
        out[start..].copy_from_slice(plaintext);
        let cipher = cbc::Encryptor::<aes::Aes256>::new(&self.aes_key.into(), &iv.into());
        if cipher
            .encrypt_padded_mut::<NoPadding>(&mut out[start..], plaintext.len())
            .is_err()
        {
            out.zeroize();
            return Err(CryptoError::Invalid);
        }
        Ok(end)
    }

    /// Decrypts the token in a `clientPIN` response.
    pub(crate) fn decrypt_token(&self, ciphertext: &[u8]) -> Result<Token, CryptoError> {
        let (iv, data) = match self.protocol {
            Protocol::One => ([0; BLOCK], ciphertext),
            Protocol::Two => {
                let (iv, data) = ciphertext
                    .split_first_chunk::<BLOCK>()
                    .ok_or(CryptoError::Invalid)?;
                (*iv, data)
            }
        };
        let length_ok = match self.protocol {
            Protocol::One => data.len() == 16 || data.len() == 32,
            Protocol::Two => data.len() == 32,
        };
        if !length_ok {
            return Err(CryptoError::Invalid);
        }
        let mut token = Token {
            protocol: self.protocol,
            bytes: [0; SECRET_LEN],
            len: data.len(),
        };
        token.bytes[..data.len()].copy_from_slice(data);
        cbc::Decryptor::<aes::Aes256>::new(&self.aes_key.into(), &iv.into())
            .decrypt_padded_mut::<NoPadding>(&mut token.bytes[..data.len()])
            .map_err(|_| CryptoError::Invalid)?;
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    //! Known answers computed with OpenSSL and Python's `hashlib`/`hmac`, so
    //! independently of the crates used here. The platform's private key is the
    //! bytes 1..=32, the authenticator's 65..=96, the token 0x80..=0x9f, the
    //! PIN "1234" and the IV sixteen 0xa5.

    use super::*;

    const PLATFORM_PUBLIC: [u8; 64] = [
        0x51, 0x5c, 0x3d, 0x6e, 0xb9, 0xe3, 0x96, 0xb9, 0x04, 0xd3, 0xfe, 0xca, 0x7f, 0x54, 0xfd,
        0xcd, 0x0c, 0xc1, 0xe9, 0x97, 0xbf, 0x37, 0x5d, 0xca, 0x51, 0x5a, 0xd0, 0xa6, 0xc3, 0xb4,
        0x03, 0x5f, 0x45, 0x36, 0xbe, 0x3a, 0x50, 0xf3, 0x18, 0xfb, 0xf9, 0xa5, 0x47, 0x59, 0x02,
        0xa2, 0x21, 0x50, 0x2b, 0xef, 0x0d, 0x57, 0xe0, 0x8c, 0x53, 0xb2, 0xcc, 0x0a, 0x56, 0xf1,
        0x7d, 0x9f, 0x93, 0x54,
    ];
    const PEER_PUBLIC: [u8; 64] = [
        0x26, 0x1e, 0xfb, 0xd3, 0x55, 0x0c, 0xf0, 0x68, 0xef, 0x01, 0x3e, 0xd7, 0x36, 0x6b, 0xa3,
        0x2f, 0x5d, 0x6f, 0xe5, 0x57, 0xb4, 0xb2, 0xab, 0xce, 0x8a, 0xde, 0x58, 0xcb, 0xa1, 0x68,
        0xa5, 0x5e, 0x17, 0x88, 0xa0, 0xb2, 0x9a, 0x56, 0xa6, 0xab, 0xec, 0x40, 0x84, 0xc0, 0xc9,
        0x6b, 0xd3, 0xdc, 0xbc, 0xa6, 0xb5, 0x07, 0xf3, 0x5d, 0xbe, 0xa9, 0xe9, 0x85, 0x70, 0x84,
        0x79, 0xd8, 0xbd, 0xc9,
    ];
    const PIN_HASH: [u8; 16] = [
        0x03, 0xac, 0x67, 0x42, 0x16, 0xf3, 0xe1, 0x5c, 0x76, 0x1e, 0xe1, 0xa5, 0xe2, 0x55, 0xf0,
        0x67,
    ];
    const HASH_ENC_1: [u8; 16] = [
        0xc6, 0x89, 0x66, 0xe3, 0x96, 0xc9, 0xc0, 0x20, 0xb5, 0x00, 0xa0, 0xd2, 0x41, 0x58, 0x73,
        0x85,
    ];
    const TAG_1: [u8; 16] = [
        0x5e, 0xbd, 0xee, 0x3e, 0x2b, 0xd8, 0xb7, 0x0c, 0xe2, 0x77, 0x40, 0x88, 0x0f, 0xa7, 0x49,
        0x13,
    ];
    const HASH_ENC_2: [u8; 32] = [
        0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5,
        0xa5, 0xbd, 0x49, 0xa4, 0x63, 0x62, 0xcc, 0xee, 0x93, 0x3c, 0x42, 0x1b, 0x5e, 0x5e, 0xbb,
        0xa6, 0x8a,
    ];
    const TAG_2: [u8; 32] = [
        0x3c, 0x2d, 0x69, 0xd3, 0xde, 0xf5, 0xb3, 0x00, 0x3d, 0x12, 0x57, 0x90, 0x12, 0xdf, 0x99,
        0x94, 0x12, 0x87, 0xbd, 0x99, 0x79, 0x5d, 0x9c, 0xd8, 0x96, 0x61, 0x40, 0xb3, 0x7f, 0x3e,
        0x6a, 0x4b,
    ];
    const TOKEN_ENC_1: [u8; 32] = [
        0x7d, 0xe5, 0x38, 0x41, 0xc2, 0x59, 0xdd, 0x33, 0xbe, 0x18, 0x7f, 0x7d, 0xa3, 0xb2, 0xd8,
        0xac, 0x84, 0xbf, 0x14, 0x8d, 0x6f, 0x20, 0x20, 0xfa, 0x71, 0xd7, 0xe6, 0xe2, 0xc7, 0xf5,
        0x0d, 0xa5,
    ];
    const TOKEN_ENC_2: [u8; 48] = [
        0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5,
        0xa5, 0x0a, 0x0e, 0xc3, 0x4f, 0x92, 0x3b, 0xd4, 0x54, 0x04, 0x2e, 0x12, 0x05, 0xdd, 0x7e,
        0xef, 0xe2, 0x06, 0x1b, 0x9a, 0x11, 0x57, 0x70, 0x3c, 0x2d, 0xba, 0x0a, 0xe6, 0xbe, 0xde,
        0x30, 0x07, 0x3c,
    ];

    /// Hands out the platform key, then the IV.
    struct Scripted(u8);

    impl Entropy for Scripted {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
            if self.0 == 0 {
                out.iter_mut().zip(1..).for_each(|(b, v)| *b = v);
            } else {
                out.fill(0xa5);
            }
            self.0 += 1;
            Ok(())
        }
    }

    fn point(xy: &[u8; 64]) -> Point {
        let (x, y) = xy.split_at(32);
        Point {
            x: x.try_into().unwrap(),
            y: y.try_into().unwrap(),
        }
    }

    fn check(protocol: Protocol, hash_enc: &[u8], tag: &[u8], token_enc: &[u8]) {
        let mut entropy = Scripted(0);
        let (public, secret) =
            SharedSecret::encapsulate(protocol, &point(&PEER_PUBLIC), &mut entropy).unwrap();
        assert_eq!(public.x, PLATFORM_PUBLIC[..32]);
        assert_eq!(public.y, PLATFORM_PUBLIC[32..]);

        let hash = Pin::new("1234").unwrap().hash();
        assert_eq!(hash.0, PIN_HASH);
        let mut out = [0; 48];
        let len = secret.encrypt(&hash.0, &mut out, &mut entropy).unwrap();
        assert_eq!(&out[..len], hash_enc);
        assert_eq!(secret.authenticate(&[&out[..len]]).as_bytes(), tag);

        let token = secret.decrypt_token(token_enc).unwrap();
        assert!(token.expose().iter().copied().eq(0x80..=0x9f));
    }

    #[test]
    fn protocol_one_known_answers() {
        check(Protocol::One, &HASH_ENC_1, &TAG_1, &TOKEN_ENC_1);
    }

    #[test]
    fn protocol_two_known_answers() {
        check(Protocol::Two, &HASH_ENC_2, &TAG_2, &TOKEN_ENC_2);
    }

    #[test]
    fn a_point_off_the_curve_is_rejected() {
        let mut bad = PEER_PUBLIC;
        bad[63] ^= 1;
        let result = SharedSecret::encapsulate(Protocol::Two, &point(&bad), &mut Scripted(0));
        assert!(matches!(result, Err(CryptoError::Invalid)));
    }
}
