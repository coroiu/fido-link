//! A CTAP2 client for managing the YubiKey from the key unit: info, PIN,
//! discoverable credentials and reset.
//!
//! Behaviour follows the FIDO "Client to Authenticator Protocol (CTAP)"
//! specification, version 2.1, Proposed Standard 2021-06-15 with the errata of
//! 2022-06-21. Section numbers in this module refer to it.
//!
//! - [`Client`]: one method per operation.
//! - [`Transport`]: one `CTAPHID_CBOR` transaction. [`HidTransport`] does it
//!   over [`Exchange`](crate::ctaphid::Exchange) and a [`ReportPipe`].
//! - [`Pin`], [`PinHash`], [`Token`]: secrets, wiped on drop and never printed.
//! - [`pin_mode`]: what PIN on key changes in the computer's requests.
//!
//! Randomness is injected as [`Entropy`](crate::link::Entropy).
//!
//! Credential management falls back to the `FIDO_2_1_PRE` command (0x41,
//! section 6.13) on keys that only have that.
//!
//! # Caller's part
//!
//! * PINs that are not ASCII must already be in Unicode normalization form C.
//! * A reset only works shortly after the YubiKey is powered, and needs a
//!   touch (section 6.6).
//! * The YubiKey may drop an enumeration if 30 seconds pass between two of its
//!   commands (section 6), so the callbacks must not wait for the user.

pub(crate) mod cbor;
mod client;
mod credential;
mod info;
mod pin;
pub mod pin_mode;
mod transport;

pub use client::{Client, PinRetries, REQUEST_LEN};
pub use credential::{
    Credential, CredentialId, CredentialsMetadata, Rp, Text, UserId, MAX_CREDENTIAL_ID_LEN,
    MAX_USER_ID_LEN,
};
pub use info::{Info, Versions};
pub use pin::{
    Permissions, Pin, PinError, PinHash, Protocol, Token, MAX_PIN_LEN, MIN_PIN_CODE_POINTS,
    PIN_HASH_LEN,
};
pub use transport::{HidError, HidTransport, ReportPipe, Transport, MAX_REPORTS};

/// CTAP2 status byte (section 8.2). Zero, success, never appears in an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(pub u8);

impl Status {
    pub const INVALID_COMMAND: Self = Self(0x01);
    pub const INVALID_PARAMETER: Self = Self(0x02);
    pub const INVALID_CBOR: Self = Self(0x12);
    pub const MISSING_PARAMETER: Self = Self(0x14);
    pub const OPERATION_DENIED: Self = Self(0x27);
    pub const KEEPALIVE_CANCEL: Self = Self(0x2d);
    pub const NO_CREDENTIALS: Self = Self(0x2e);
    pub const USER_ACTION_TIMEOUT: Self = Self(0x2f);
    pub const NOT_ALLOWED: Self = Self(0x30);
    pub const REQUEST_TOO_LARGE: Self = Self(0x39);
    /// Wrong PIN; [`Client::pin_retries`] says how many tries are left.
    pub const PIN_INVALID: Self = Self(0x31);
    /// No tries left: only a reset helps.
    pub const PIN_BLOCKED: Self = Self(0x32);
    pub const PIN_AUTH_INVALID: Self = Self(0x33);
    /// Three wrong PINs in a row: power cycle the YubiKey.
    pub const PIN_AUTH_BLOCKED: Self = Self(0x34);
    pub const PIN_NOT_SET: Self = Self(0x35);
    pub const PUAT_REQUIRED: Self = Self(0x36);
    pub const PIN_POLICY_VIOLATION: Self = Self(0x37);
    pub const ACTION_TIMEOUT: Self = Self(0x3a);
    pub const UNAUTHORIZED_PERMISSION: Self = Self(0x40);
}

/// Why an operation failed. `T` is the transport's error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<T> {
    Transport(T),
    /// The authenticator refused.
    Status(Status),
    /// The response broke the specification.
    Malformed,
    /// The authenticator does not offer the operation.
    Unsupported,
    /// The PIN was rejected before anything was sent.
    Pin(PinError),
    EntropyUnavailable,
    /// A request or a value in a response does not fit its buffer.
    TooLong,
}
