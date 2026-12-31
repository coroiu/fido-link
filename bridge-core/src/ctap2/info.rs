//! `authenticatorGetInfo` (section 6.4).

use minicbor::decode::Decoder;

use super::cbor::{self, Invalid};
use super::pin::{Protocol, MIN_PIN_CODE_POINTS};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    pub u2f_v2: bool,
    pub fido_2_0: bool,
    pub fido_2_1_pre: bool,
    pub fido_2_1: bool,
}

/// The parts of the `getInfo` response used for management. Absent members
/// have the specification's defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub versions: Versions,
    pub aaguid: [u8; 16],
    /// `None` without PIN support, `Some(false)` if no PIN is set.
    pub client_pin: Option<bool>,
    /// Built-in user verification, `Some(false)` if not configured.
    pub uv: Option<bool>,
    /// Tokens can be asked for with permissions.
    pub pin_uv_auth_token: bool,
    pub cred_mgmt: bool,
    pub cred_mgmt_preview: bool,
    pub always_uv: Option<bool>,
    pub max_msg_size: u64,
    /// The authenticator's most preferred protocol that is known here.
    pub protocol: Option<Protocol>,
    pub force_pin_change: bool,
    /// Minimum length of a new PIN, in code points.
    pub min_pin_length: u64,
    pub firmware_version: Option<u64>,
    /// Estimate of how many more discoverable credentials fit.
    pub remaining_discoverable_credentials: Option<u64>,
}

impl Info {
    pub(crate) fn parse(body: &[u8]) -> Result<Self, Invalid> {
        let mut info = Self {
            versions: Versions::default(),
            aaguid: [0; 16],
            client_pin: None,
            uv: None,
            pin_uv_auth_token: false,
            cred_mgmt: false,
            cred_mgmt_preview: false,
            always_uv: None,
            max_msg_size: 1024,
            // CTAP 2.0 authenticators may leave the list out.
            protocol: Some(Protocol::One),
            force_pin_change: false,
            min_pin_length: MIN_PIN_CODE_POINTS as u64,
            firmware_version: None,
            remaining_discoverable_credentials: None,
        };
        let mut required = 0;
        cbor::uint_map(&mut Decoder::new(body), |key, d| {
            match key {
                0x01 => {
                    for _ in 0..d.array()?.ok_or(Invalid)? {
                        match d.str()? {
                            "U2F_V2" => info.versions.u2f_v2 = true,
                            "FIDO_2_0" => info.versions.fido_2_0 = true,
                            "FIDO_2_1_PRE" => info.versions.fido_2_1_pre = true,
                            "FIDO_2_1" => info.versions.fido_2_1 = true,
                            _ => {}
                        }
                    }
                    required += 1;
                }
                0x03 => {
                    info.aaguid = cbor::byte_array(d)?;
                    required += 1;
                }
                0x04 => cbor::text_map(d, |name, d| {
                    match name {
                        "clientPin" => info.client_pin = Some(d.bool()?),
                        "uv" => info.uv = Some(d.bool()?),
                        "pinUvAuthToken" => info.pin_uv_auth_token = d.bool()?,
                        "credMgmt" => info.cred_mgmt = d.bool()?,
                        "credentialMgmtPreview" => info.cred_mgmt_preview = d.bool()?,
                        "alwaysUv" => info.always_uv = Some(d.bool()?),
                        _ => return Ok(false),
                    }
                    Ok(true)
                })?,
                0x05 => info.max_msg_size = d.u64()?,
                0x06 => {
                    info.protocol = None;
                    for _ in 0..d.array()?.ok_or(Invalid)? {
                        let known = Protocol::from_number(d.u64()?);
                        info.protocol = info.protocol.or(known);
                    }
                }
                0x0c => info.force_pin_change = d.bool()?,
                0x0d => info.min_pin_length = d.u64()?,
                0x0e => info.firmware_version = Some(d.u64()?),
                0x14 => info.remaining_discoverable_credentials = Some(d.u64()?),
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        if required != 2 {
            return Err(Invalid);
        }
        Ok(info)
    }
}
