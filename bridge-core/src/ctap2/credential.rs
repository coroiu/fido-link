//! The values of `authenticatorCredentialManagement` (section 6.8).

use core::fmt;

use minicbor::decode::Decoder;

use super::cbor::{self, Invalid};

/// Longest credential ID kept. A YubiKey reports a maximum of 128.
pub const MAX_CREDENTIAL_ID_LEN: usize = 256;
/// Longest user handle WebAuthn allows.
pub const MAX_USER_ID_LEN: usize = 64;

/// Text for the screen, cut at a character boundary to fit `N` bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    pub(crate) fn new(text: &str) -> Self {
        let mut len = text.len().min(N);
        while !text.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0; N];
        bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
        Self { bytes, len }
    }

    pub fn as_str(&self) -> &str {
        // Always whole characters, see `new`.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> fmt::Debug for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

macro_rules! bounded_bytes {
    ($(#[$doc:meta])* $name:ident, $max:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct $name {
            bytes: [u8; $max],
            len: usize,
        }

        impl $name {
            /// `None` if `id` is too long.
            pub fn new(id: &[u8]) -> Option<Self> {
                let mut bytes = [0; $max];
                bytes.get_mut(..id.len())?.copy_from_slice(id);
                Some(Self {
                    bytes,
                    len: id.len(),
                })
            }

            pub fn as_bytes(&self) -> &[u8] {
                &self.bytes[..self.len]
            }
        }
    };
}

bounded_bytes!(
    /// Names a credential, for deleting it.
    CredentialId,
    MAX_CREDENTIAL_ID_LEN
);
bounded_bytes!(
    /// The relying party's handle for the user.
    UserId,
    MAX_USER_ID_LEN
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialsMetadata {
    pub existing: u64,
    /// Estimate of how many more fit.
    pub max_remaining: u64,
}

/// A relying party with discoverable credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rp {
    /// Possibly truncated by the authenticator (section 6.8.7), so use
    /// `id_hash` to refer to it.
    pub id: Text<254>,
    pub name: Text<64>,
    pub id_hash: [u8; 32],
}

/// A discoverable credential. The public key is not kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credential {
    pub id: CredentialId,
    pub user_id: UserId,
    pub user_name: Text<64>,
    pub display_name: Text<64>,
    pub cred_protect: Option<u64>,
}

/// One response's `rp`, `rpIDHash` and `totalRPs`.
pub(crate) fn parse_rp(body: &[u8]) -> Result<(Option<Rp>, Option<u64>), Invalid> {
    let (mut id, mut name, mut id_hash, mut total) = (None, Text::new(""), None, None);
    cbor::uint_map(&mut Decoder::new(body), |key, d| {
        match key {
            0x03 => cbor::text_map(d, |field, d| {
                match field {
                    "id" => id = Some(Text::new(d.str()?)),
                    "name" => name = Text::new(d.str()?),
                    _ => return Ok(false),
                }
                Ok(true)
            })?,
            0x04 => id_hash = Some(cbor::byte_array(d)?),
            0x05 => total = Some(d.u64()?),
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    let rp = id_hash.map(|id_hash| Rp {
        id: id.unwrap_or(Text::new("")),
        name,
        id_hash,
    });
    Ok((rp, total))
}

pub(crate) enum CredentialError {
    Invalid,
    TooLong,
}

impl From<Invalid> for CredentialError {
    fn from(_: Invalid) -> Self {
        Self::Invalid
    }
}

/// One response's `user`, `credentialID`, `totalCredentials` and
/// `credProtect`.
pub(crate) fn parse_credential(body: &[u8]) -> Result<(Credential, Option<u64>), CredentialError> {
    let (mut id, mut user_id, mut total, mut cred_protect) = (None, None, None, None);
    let (mut user_name, mut display_name) = (Text::new(""), Text::new(""));
    let mut too_long = false;
    cbor::uint_map(&mut Decoder::new(body), |key, d| {
        match key {
            0x06 => cbor::text_map(d, |field, d| {
                match field {
                    "id" => {
                        user_id = UserId::new(d.bytes()?);
                        too_long |= user_id.is_none();
                    }
                    "name" => user_name = Text::new(d.str()?),
                    "displayName" => display_name = Text::new(d.str()?),
                    _ => return Ok(false),
                }
                Ok(true)
            })?,
            0x07 => cbor::text_map(d, |field, d| {
                if field != "id" {
                    return Ok(false);
                }
                id = CredentialId::new(d.bytes()?);
                too_long |= id.is_none();
                Ok(true)
            })?,
            0x09 => total = Some(d.u64()?),
            0x0a => cred_protect = Some(d.u64()?),
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    if too_long {
        return Err(CredentialError::TooLong);
    }
    let (Some(id), Some(user_id)) = (id, user_id) else {
        return Err(CredentialError::Invalid);
    };
    let credential = Credential {
        id,
        user_id,
        user_name,
        display_name,
        cred_protect,
    };
    Ok((credential, total))
}
