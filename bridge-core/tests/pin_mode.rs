//! PIN on key's rewriting, the host tests 1 to 5 of
//! `.planning/decisions/2026-12-31-pin-on-key-amendment.md`. Test 6 is in
//! `fuzz.rs`. The `getInfo` replies are written after the CTAP 2.1 text and
//! what a YubiKey 5 lists, not captured from one.

#[allow(dead_code)]
mod fake_authenticator;

use bridge_core::approval::Operation;
use bridge_core::ctap2::pin_mode::{
    rewrite_get_info, Check, Need, PinMode, Profile, RewriteError, PROFILE,
};
use bridge_core::ctap2::{Client, Permissions, Pin, Token};
use bridge_core::link::{Entropy, EntropyUnavailable};
use fake_authenticator::{hmac, Fake, Secret};
use minicbor::{Decoder, Encoder};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::SecretKey;

const RP: &str = "a.example";
const HASH: [u8; 32] = [0xcd; 32];

type Enc = Encoder<Vec<u8>>;

struct Counter(u8);

impl Entropy for Counter {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        self.0 = self.0.wrapping_add(1);
        out.fill(self.0);
        Ok(())
    }
}

type TestClient = Client<Fake, Counter>;

fn build(write: impl FnOnce(&mut Enc)) -> Vec<u8> {
    let mut e = Enc::new(Vec::new());
    write(&mut e);
    e.into_writer()
}

fn flags(e: &mut Enc, entries: &[(&str, bool)]) {
    e.map(entries.len() as u64).unwrap();
    for (name, value) in entries {
        e.str(name).unwrap().bool(*value).unwrap();
    }
}

// --- getInfo ---

struct GetInfo<'a> {
    versions: &'a [&'a str],
    options: &'a [(&'a str, bool)],
    max_msg_size: Option<u64>,
    protocols: &'a [u8],
    force_pin_change: Option<bool>,
}

impl GetInfo<'_> {
    /// The response, status byte first.
    fn response(&self) -> Vec<u8> {
        let mut body = build(|e| {
            let optional =
                u64::from(self.max_msg_size.is_some()) + u64::from(self.force_pin_change.is_some());
            e.map(8 + optional).unwrap();
            e.u8(1).unwrap().array(self.versions.len() as u64).unwrap();
            for version in self.versions {
                e.str(version).unwrap();
            }
            e.u8(2).unwrap().array(2).unwrap();
            e.str("credProtect").unwrap().str("hmac-secret").unwrap();
            e.u8(3).unwrap().bytes(&[0xaa; 16]).unwrap();
            e.u8(4).unwrap();
            flags(e, self.options);
            if let Some(size) = self.max_msg_size {
                e.u8(5).unwrap().u64(size).unwrap();
            }
            e.u8(6).unwrap().array(self.protocols.len() as u64).unwrap();
            for &protocol in self.protocols {
                e.u8(protocol).unwrap();
            }
            e.u8(7).unwrap().u8(8).unwrap();
            e.u8(8).unwrap().u8(128).unwrap();
            if let Some(force) = self.force_pin_change {
                e.u8(0x0c).unwrap().bool(force).unwrap();
            }
            e.u8(0x0e).unwrap().u32(0x0005_0403).unwrap();
        });
        body.insert(0, 0);
        body
    }
}

const OPTIONS_2_1: &[(&str, bool)] = &[
    ("rk", true),
    ("up", true),
    ("plat", false),
    ("alwaysUv", false),
    ("credMgmt", true),
    ("authnrCfg", true),
    ("clientPin", true),
    ("largeBlobs", true),
    ("pinUvAuthToken", true),
    ("setMinPINLength", true),
    ("makeCredUvNotRqd", true),
    ("credentialMgmtPreview", true),
];

const KEY_2_1: GetInfo<'static> = GetInfo {
    versions: &["U2F_V2", "FIDO_2_0", "FIDO_2_1_PRE", "FIDO_2_1"],
    options: OPTIONS_2_1,
    max_msg_size: Some(1200),
    protocols: &[2, 1],
    force_pin_change: Some(false),
};

const KEY_PREVIEW: GetInfo<'static> = GetInfo {
    versions: &["U2F_V2", "FIDO_2_0", "FIDO_2_1_PRE"],
    options: &[
        ("rk", true),
        ("up", true),
        ("plat", false),
        ("clientPin", true),
        ("credentialMgmtPreview", true),
    ],
    max_msg_size: Some(1200),
    protocols: &[1],
    force_pin_change: None,
};

fn rewritten(profile: Profile, response: &[u8]) -> Option<(PinMode, Vec<u8>)> {
    let mut out = vec![0; response.len() + 4];
    let (mode, len) = rewrite_get_info(profile, response, &mut out)?;
    out.truncate(len);
    Some((mode, out))
}

#[test]
fn get_info_of_a_2_1_key() {
    assert_eq!(PROFILE, Profile::A);
    let mut expected = GetInfo {
        versions: &["U2F_V2", "FIDO_2_0", "FIDO_2_1_PRE"],
        options: &[
            ("rk", true),
            ("up", true),
            ("uv", true),
            ("plat", false),
            ("alwaysUv", false),
            ("largeBlobs", true),
            ("makeCredUvNotRqd", true),
        ],
        max_msg_size: Some(1160),
        ..KEY_2_1
    };
    let (mode, out) = rewritten(Profile::A, &KEY_2_1.response()).unwrap();
    assert_eq!(out, expected.response());
    // What a token is asked for with is the YubiKey's own.
    assert!(mode.info().pin_uv_auth_token);
    assert_eq!(mode.info().max_msg_size, 1200);

    expected.options = &[
        ("rk", true),
        ("up", true),
        ("uv", true),
        ("plat", false),
        ("alwaysUv", false),
        ("clientPin", true),
        ("largeBlobs", true),
        ("makeCredUvNotRqd", true),
    ];
    let (_, out) = rewritten(Profile::B, &KEY_2_1.response()).unwrap();
    assert_eq!(out, expected.response());
}

#[test]
fn get_info_of_a_preview_key() {
    let expected = GetInfo {
        options: &[("rk", true), ("up", true), ("uv", true), ("plat", false)],
        max_msg_size: Some(1160),
        ..KEY_PREVIEW
    };
    let (mode, out) = rewritten(Profile::A, &KEY_PREVIEW.response()).unwrap();
    assert_eq!(out, expected.response());
    assert!(!mode.info().pin_uv_auth_token);
}

#[test]
fn uv_goes_last_among_short_options() {
    let key = GetInfo {
        options: &[("rk", true), ("up", true), ("clientPin", true)],
        ..KEY_PREVIEW
    };
    let expected = GetInfo {
        options: &[("rk", true), ("up", true), ("uv", true)],
        max_msg_size: Some(1160),
        ..KEY_PREVIEW
    };
    let (_, out) = rewritten(Profile::A, &key.response()).unwrap();
    assert_eq!(out, expected.response());
}

#[test]
fn max_msg_size_stays_at_1024_or_more() {
    for (size, told) in [
        (Some(2048), Some(2008)),
        (Some(1064), Some(1024)),
        (Some(1063), Some(1063)),
        (Some(1024), Some(1024)),
        (None, None),
    ] {
        let key = GetInfo {
            max_msg_size: size,
            ..KEY_PREVIEW
        };
        let (_, out) = rewritten(Profile::A, &key.response()).unwrap();
        let expected = GetInfo {
            options: &[("rk", true), ("up", true), ("uv", true), ("plat", false)],
            max_msg_size: told,
            ..KEY_PREVIEW
        };
        assert_eq!(out, expected.response(), "{size:?}");
    }
}

#[test]
fn get_info_is_left_alone() {
    let with = |options| GetInfo { options, ..KEY_2_1 }.response();
    let good = KEY_2_1.response();
    let mut status = good.clone();
    status[0] = 0x01;
    let mut unordered = good.clone();
    // The key of the last member, before that of the one ahead of it.
    let at = unordered.len() - 6;
    assert_eq!(unordered[at], 0x0e);
    unordered[at] = 0x0b;
    for (what, response) in [
        ("no PIN set", with(&[("rk", true), ("clientPin", false)])),
        ("no PIN support", with(&[("rk", true)])),
        ("own uv", with(&[("uv", true), ("clientPin", true)])),
        (
            "own uv, not set up",
            with(&[("uv", false), ("clientPin", true)]),
        ),
        (
            "forced PIN change",
            GetInfo {
                force_pin_change: Some(true),
                ..KEY_2_1
            }
            .response(),
        ),
        (
            "no known protocol",
            GetInfo {
                protocols: &[9],
                ..KEY_2_1
            }
            .response(),
        ),
        (
            "an option twice, once in a longer form",
            [
                &[0, 0xa3, 0x01, 0x80, 0x03, 0x50][..],
                &[0xaa; 16],
                &[0x04, 0xa2, 0x69],
                b"clientPin",
                &[0xf5, 0x78, 0x09],
                b"clientPin",
                &[0xf5],
            ]
            .concat(),
        ),
        (
            "options out of order",
            with(&[("clientPin", true), ("rk", true)]),
        ),
        ("members out of order", unordered),
        ("an error", status),
        ("cut short", good[..good.len() - 1].to_vec()),
        ("bytes after it", [&good[..], &[0]].concat()),
        ("not a map", vec![0, 0x80]),
        ("empty", Vec::new()),
    ] {
        assert!(rewritten(Profile::A, &response).is_none(), "{what}");
    }
    let mut small = vec![0; good.len() / 2];
    assert!(rewrite_get_info(Profile::A, &good, &mut small).is_none());
}

// --- requests ---

const MC: u8 = 0x01;
const GA: u8 = 0x02;

/// A request as a browser writes it, with members this code knows nothing of.
#[derive(Clone)]
struct Request<'a> {
    command: u8,
    options: &'a [(&'a str, bool)],
    /// `pinUvAuthParam` and the protocol.
    auth: (Option<&'a [u8]>, Option<u8>),
    /// The `hmac-secret` extension input, already encoded.
    hmac_secret: Option<&'a [u8]>,
    rp_id: &'a str,
}

impl<'a> Request<'a> {
    fn new(command: u8, options: &'a [(&'a str, bool)]) -> Self {
        Self {
            command,
            options,
            auth: (None, None),
            hmac_secret: None,
            rp_id: RP,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let make = self.command == MC;
        let extensions = build(|e| match self.hmac_secret {
            Some(input) => {
                e.map(1).unwrap().str("hmac-secret").unwrap();
                e.writer_mut().extend_from_slice(input);
            }
            None => {
                e.map(1).unwrap().str("credProtect").unwrap().u8(2).unwrap();
            }
        });
        let (param, protocol) = self.auth;
        let mut body = build(|e| {
            let members = if make { 6 } else { 4 }
                + u64::from(!self.options.is_empty())
                + u64::from(param.is_some())
                + u64::from(protocol.is_some());
            // And one member from a later version.
            e.map(members).unwrap();
            if make {
                e.u8(1).unwrap().bytes(&HASH).unwrap();
                e.u8(2).unwrap().map(2).unwrap();
                e.str("id").unwrap().str(self.rp_id).unwrap();
                e.str("name").unwrap().str("A site").unwrap();
                e.u8(3).unwrap().map(1).unwrap();
                e.str("id").unwrap().bytes(b"ann").unwrap();
                e.u8(4).unwrap().array(1).unwrap().map(2).unwrap();
                e.str("alg").unwrap().i8(-7).unwrap();
                e.str("type").unwrap().str("public-key").unwrap();
                e.u8(6).unwrap();
            } else {
                e.u8(1).unwrap().str(self.rp_id).unwrap();
                e.u8(2).unwrap().bytes(&HASH).unwrap();
                e.u8(4).unwrap();
            }
            e.writer_mut().extend_from_slice(&extensions);
            if !self.options.is_empty() {
                e.u8(if make { 7 } else { 5 }).unwrap();
                flags(e, self.options);
            }
            if let Some(param) = param {
                e.u8(if make { 8 } else { 6 }).unwrap();
                e.bytes(param).unwrap();
            }
            if let Some(protocol) = protocol {
                e.u8(if make { 9 } else { 7 }).unwrap();
                e.u8(protocol).unwrap();
            }
            e.u8(0x14).unwrap().str("later").unwrap();
        });
        body.insert(0, self.command);
        body
    }
}

/// A client for the fake and what PIN mode makes of its `getInfo`.
fn mode(fake: Fake) -> (TestClient, PinMode) {
    let mut client = Client::new(fake, Counter(0));
    let response = client.transport().handle(&[0x04]);
    let (mode, _) = rewritten(Profile::A, &response).expect("PIN mode applies");
    (client, mode)
}

fn fake(protocol: u8) -> Fake {
    Fake {
        protocols: vec![protocol],
        ..Fake::with_pin("1234")
    }
}

/// What the key unit does between the PIN and the request.
fn token(client: &mut TestClient, mode: &PinMode, need: &Need<'_>) -> Token {
    let pin = Pin::new("1234").unwrap().hash();
    client
        .pin_token(mode.info(), &pin, need.permissions(), Some(need.rp_id))
        .unwrap()
}

fn need<'a>(mode: &PinMode, request: &'a [u8]) -> Need<'a> {
    match mode.check(request) {
        Check::Verify(need) => need,
        other => panic!("expected to verify, got {other:?}"),
    }
}

fn rewrite(mode: &PinMode, request: &[u8], token: &Token) -> Vec<u8> {
    let mut out = [0; 2048];
    let len = mode.rewrite(request, token, &mut out).unwrap();
    out[..len].to_vec()
}

#[test]
fn which_requests_need_verification() {
    let uv_not_rqd = |make_cred_uv_not_rqd| Fake {
        make_cred_uv_not_rqd,
        ..fake(2)
    };
    let (_, lenient) = mode(uv_not_rqd(true));
    let (_, strict) = mode(uv_not_rqd(false));
    let uv: &[(&str, bool)] = &[("uv", true)];
    let no_uv: &[(&str, bool)] = &[("uv", false)];
    let rk: &[(&str, bool)] = &[("rk", true)];
    let with_param = |command, options, param| Request {
        auth: (Some(param), Some(2)),
        ..Request::new(command, options)
    };
    let param: &[u8] = &[7; 32];

    // Row by row of section 5: what, and whether each key verifies.
    for (what, request, expected) in [
        ("param, mc", with_param(MC, rk, param), (false, false)),
        ("param and uv", with_param(GA, uv, param), (false, false)),
        ("empty param", with_param(MC, uv, &[]), (false, false)),
        ("uv, mc", Request::new(MC, uv), (true, true)),
        ("uv, ga", Request::new(GA, uv), (true, true)),
        ("mc, no uv", Request::new(MC, &[]), (false, true)),
        ("mc, uv false", Request::new(MC, no_uv), (false, true)),
        ("mc, rk", Request::new(MC, rk), (true, true)),
        ("ga, no uv", Request::new(GA, &[]), (false, false)),
        ("ga, uv false", Request::new(GA, no_uv), (false, false)),
    ] {
        let bytes = request.bytes();
        for (mode, verify) in [(&lenient, expected.0), (&strict, expected.1)] {
            let check = mode.check(&bytes);
            assert_eq!(matches!(check, Check::Verify(_)), verify, "{what}");
            assert!(verify || check == Check::Forward, "{what}: {check:?}");
        }
    }
    for command in [0x04, 0x06, 0x07, 0x08, 0x0a, 0x0b, 0x41] {
        assert_eq!(strict.check(&[command, 0xff]), Check::Forward);
    }

    for (command, operation, permissions) in [
        (MC, Operation::Register, Permissions::MAKE_CREDENTIAL),
        (GA, Operation::SignIn, Permissions::GET_ASSERTION),
    ] {
        let bytes = Request::new(command, uv).bytes();
        let need = need(&strict, &bytes);
        assert_eq!(need.operation, operation);
        assert_eq!(need.rp_id, RP);
        assert_eq!(need.client_data_hash, HASH);
        assert_eq!(need.permissions(), permissions);
    }
}

#[test]
fn rewritten_requests_byte_for_byte() {
    for (protocol, tag_len, growth) in [(1, 16, 20), (2, 32, 37)] {
        let (mut client, mode) = mode(fake(protocol));
        for command in [MC, GA] {
            // `options` with only `uv` goes; with more, the rest stays.
            for (before, after) in [
                (&[("uv", true)][..], &[][..]),
                (
                    &[("rk", true), ("up", true), ("uv", true)],
                    &[("rk", true), ("up", true)],
                ),
            ] {
                let request = Request::new(command, before).bytes();
                let token = token(&mut client, &mode, &need(&mode, &request));
                let out = rewrite(&mode, &request, &token);
                let tag = hmac(&client.transport().token_bytes().unwrap(), &HASH);
                let expected = Request {
                    auth: (Some(&tag[..tag_len]), Some(protocol)),
                    ..Request::new(command, after)
                };
                assert_eq!(out, expected.bytes());
                assert!(out.len() <= request.len() + growth);
                assert_eq!(mode.check(&out), Check::Forward);
            }
        }
        // Nothing to drop: the most it grows.
        let request = Request::new(MC, &[("rk", true)]).bytes();
        let token = token(&mut client, &mode, &need(&mode, &request));
        let out = rewrite(&mode, &request, &token);
        assert_eq!(out.len(), request.len() + growth);

        // A protocol number that came without a parameter is replaced.
        let stray = Request {
            auth: (None, Some(9)),
            ..Request::new(GA, &[("uv", true)])
        }
        .bytes();
        let token = self::token(&mut client, &mode, &need(&mode, &stray));
        let tag = hmac(&client.transport().token_bytes().unwrap(), &HASH);
        let expected = Request {
            auth: (Some(&tag[..tag_len]), Some(protocol)),
            ..Request::new(GA, &[])
        };
        assert_eq!(rewrite(&mode, &stray, &token), expected.bytes());
    }
}

#[test]
fn what_cannot_be_rewritten() {
    let (mut client, mode) = mode(fake(2));
    let request = Request::new(GA, &[("uv", true)]).bytes();
    let token = token(&mut client, &mode, &need(&mode, &request));
    let mut out = [0; 2048];

    // The YubiKey takes 1024 bytes, whatever the computer was told.
    let sized = |rp_len: usize| {
        let rp_id = "x".repeat(rp_len);
        Request {
            rp_id: &rp_id,
            ..Request::new(GA, &[("uv", true)])
        }
        .bytes()
    };
    let fits = 300 + 1024 - rewrite(&mode, &sized(300), &token).len();
    assert_eq!(rewrite(&mode, &sized(fits), &token).len(), 1024);
    assert_eq!(
        mode.rewrite(&sized(fits + 1), &token, &mut out),
        Err(RewriteError::TooLarge)
    );
    assert_eq!(
        mode.rewrite(&request, &token, &mut out[..request.len()]),
        Err(RewriteError::TooLarge)
    );
    assert_eq!(
        mode.rewrite(&request, &token, &mut []),
        Err(RewriteError::TooLarge)
    );

    let cut = request[..request.len() - 1].to_vec();
    let trailing = [&request[..], &[0]].concat();
    let twice = Request::new(GA, &[("uv", false), ("uv", true)]).bytes();
    let unordered = Request::new(GA, &[("uv", true), ("rk", true)]).bytes();
    let not_a_bool = vec![
        GA, 0xa3, 1, 0x61, b'a', 2, 0x40, 5, 0xa1, 0x62, b'u', b'v', 1,
    ];
    for (what, bad) in [
        ("empty", Vec::new()),
        ("no parameters", vec![MC]),
        ("no members", vec![GA, 0xa0]),
        ("indefinite map", vec![GA, 0xbf, 0xff]),
        ("cut short", cut),
        ("bytes after it", trailing),
        ("uv twice", twice),
        ("options out of order", unordered),
        ("uv not a bool", not_a_bool),
    ] {
        assert_eq!(mode.check(&bad), Check::Invalid, "{what}");
        assert_eq!(
            mode.rewrite(&bad, &token, &mut out),
            Err(RewriteError::NotToBeVerified),
            "{what}"
        );
    }
    let forwarded = Request::new(GA, &[]).bytes();
    assert_eq!(
        mode.rewrite(&forwarded, &token, &mut out),
        Err(RewriteError::NotToBeVerified)
    );
}

// --- against the fake authenticator ---

/// The four ways a key written twice, once in a longer form, got through
/// `check` before: two `options`, two `rpId`, two `rp.id` and two `uv`.
#[test]
fn a_key_twice_in_a_longer_form_is_refused() {
    let (mut client, mode) = mode(fake(2));
    let good = Request::new(GA, &[("uv", true)]).bytes();
    let token = token(&mut client, &mode, &need(&mode, &good));
    let hash = [&[0x58, 0x20][..], &HASH].concat();
    // `options` {"uv": true}, and the same under the key `18 05`.
    let options = [0xa1, 0x62, b'u', b'v', 0xf5];
    let two_options = [
        &[GA, 0xa4, 0x01, 0x61, b'a', 0x02][..],
        &hash,
        &[0x05],
        &options,
        &[0x18, 0x05],
        &options,
    ]
    .concat();
    let two_rp_ids = [
        &[GA, 0xa4, 0x01, 0x61, b'a', 0x18, 0x01, 0x61, b'b', 0x02][..],
        &hash,
        &[0x05],
        &options,
    ]
    .concat();
    let two_ids_in_rp = [
        &[MC, 0xa3, 0x01][..],
        &hash,
        &[0x02, 0xa2, 0x62, b'i', b'd', 0x61, b'a'],
        &[0x78, 0x02, b'i', b'd', 0x61, b'b', 0x07],
        &options,
    ]
    .concat();
    let two_uv = [
        &[GA, 0xa3, 0x01, 0x61, b'a', 0x02][..],
        &hash,
        &[
            0x05, 0xa2, 0x62, b'u', b'v', 0xf4, 0x78, 0x02, b'u', b'v', 0xf5,
        ],
    ]
    .concat();
    for (what, request) in [
        ("options", two_options),
        ("rpId", two_rp_ids),
        ("rp.id", two_ids_in_rp),
        ("uv", two_uv),
    ] {
        assert_eq!(mode.check(&request), Check::Invalid, "{what}");
        assert_eq!(
            mode.rewrite(&request, &token, &mut [0; 512]),
            Err(RewriteError::NotToBeVerified),
            "{what}"
        );
    }
}

#[test]
fn values_that_are_not_well_formed_are_refused() {
    let (_, mode) = mode(fake(2));
    let hash = [&[0x58, 0x20][..], &HASH].concat();
    // The value of `allowList`, which is only copied.
    let with = |value: &[u8]| {
        [
            &[GA, 0xa4, 0x01, 0x61, b'a', 0x02][..],
            &hash,
            &[0x03],
            value,
            &[0x05, 0xa1, 0x62, b'u', b'v', 0xf5],
        ]
        .concat()
    };
    assert!(matches!(mode.check(&with(&[0x80])), Check::Verify(_)));
    for value in [
        &[0xff][..],
        &[0x81, 0xff],
        &[0xa1, 0x01, 0xff],
        &[0x9f, 0xff],
        &[0x5f, 0xff],
        &[0xc0, 0x00],
        &[0x1c],
        // Text that is not UTF-8, as a value and as a key further down.
        &[0x62, 0x80, 0x76],
        &[0x81, 0xa1, 0x62, 0x80, 0x76, 0x00],
    ] {
        assert_eq!(mode.check(&with(value)), Check::Invalid, "{value:02x?}");
    }
}

/// Two members more take the map from 23 to 25, and its header a byte more.
#[test]
fn a_longer_map_header_makes_it_38() {
    let (mut client, mode) = mode(fake(2));
    let hash = [&[0x58, 0x20][..], &HASH].concat();
    // `rpId`, the hash and `options` {"rk", "uv"}, then 20 unknown members.
    let mut request = [&[GA, 0xb7, 0x01, 0x61, b'a', 0x02][..], &hash].concat();
    request.extend([0x05, 0xa2, 0x62, b'r', b'k', 0xf4, 0x62, b'u', b'v', 0xf5]);
    for key in 0x0a..0x1e_u8 {
        let head: &[u8] = if key < 24 { &[] } else { &[0x18] };
        request.extend([head, &[key, 0x00]].concat());
    }
    let token = token(&mut client, &mode, &need(&mode, &request));
    let out = rewrite(&mode, &request, &token);
    assert_eq!(out[1..3], [0xb8, 25]);
    // `uv` took 4 bytes.
    assert_eq!(out.len(), request.len() + 38 - 4);
}

/// `authData` of a response, status byte first, after its signature has been
/// checked with `key` over it and the request's `clientDataHash`.
fn signed(response: &[u8], key: Option<&VerifyingKey>) -> (Vec<u8>, VerifyingKey) {
    assert_eq!(response[0], 0, "the authenticator refused");
    let mut d = Decoder::new(&response[1..]);
    let (mut data, mut signature) = (Vec::new(), Vec::new());
    for _ in 0..d.map().unwrap().unwrap() {
        match d.u8().unwrap() {
            2 => data = d.bytes().unwrap().to_vec(),
            3 if key.is_some() => signature = d.bytes().unwrap().to_vec(),
            3 => {
                for _ in 0..d.map().unwrap().unwrap() {
                    if d.str().unwrap() == "sig" {
                        signature = d.bytes().unwrap().to_vec();
                    } else {
                        d.skip().unwrap();
                    }
                }
            }
            _ => d.skip().unwrap(),
        }
    }
    let key = key.copied().unwrap_or_else(|| {
        // The COSE key after the hash, flags, counter, AAGUID and ID.
        let mut d = Decoder::new(&data[37 + 16 + 2 + 32..]);
        let mut point = vec![4];
        for _ in 0..d.map().unwrap().unwrap() {
            match d.i8().unwrap() {
                -2 | -3 => point.extend(d.bytes().unwrap()),
                _ => d.skip().unwrap(),
            }
        }
        VerifyingKey::from_sec1_bytes(&point).unwrap()
    });
    let signature = Signature::from_der(&signature).unwrap();
    key.verify(&[&data[..], &HASH].concat(), &signature)
        .expect("signature over the reply as passed on");
    (data, key)
}

const UP: u8 = 0x01;
const UV: u8 = 0x04;

/// Registers through the bridge and returns the credential's public key.
fn register(client: &mut TestClient, mode: &PinMode) -> VerifyingKey {
    let request = Request::new(MC, &[("rk", true), ("uv", true)]).bytes();
    let token = token(client, mode, &need(mode, &request));
    let request = rewrite(mode, &request, &token);
    let response = client.transport().handle(&request);
    let (data, key) = signed(&response, None);
    assert_eq!(data[32] & (UP | UV), UP | UV);
    key
}

#[test]
fn the_authenticator_accepts_rewritten_requests() {
    for (protocol, preview) in [(1, false), (2, false), (1, true)] {
        let (mut client, mode) = mode(Fake {
            preview,
            ..fake(protocol)
        });
        // As the computer sends it, the YubiKey has no use for it.
        let unverified = Request::new(MC, &[("rk", true), ("uv", true)]).bytes();
        assert_eq!(client.transport().handle(&unverified), [0x2c]);

        let key = register(&mut client, &mode);
        let request = Request::new(GA, &[("uv", true)]).bytes();
        let token = token(&mut client, &mode, &need(&mode, &request));
        let request = rewrite(&mode, &request, &token);
        let response = client.transport().handle(&request);
        let (data, _) = signed(&response, Some(&key));
        assert_eq!(data[32] & (UP | UV), UP | UV);
    }
}

/// The computer's side of `hmac-secret` (CTAP 2.1 section 12.5): the extension
/// input for `salts` and the secret its output is read with.
fn hmac_secret_input(client: &mut TestClient, protocol: u8, salts: &[u8]) -> (Secret, Vec<u8>) {
    // `getKeyAgreement`, which passes through: the key is the YubiKey's.
    let ask = [0x06, 0xa2, 1, protocol, 2, 2];
    let response = client.transport().handle(&ask);
    let mut d = Decoder::new(&response[1..]);
    d.map().unwrap();
    d.u8().unwrap();
    let mut peer = vec![4];
    for _ in 0..d.map().unwrap().unwrap() {
        match d.i8().unwrap() {
            -2 | -3 => peer.extend(d.bytes().unwrap()),
            _ => d.skip().unwrap(),
        }
    }
    let own = SecretKey::from_slice(&[0x77; 32]).unwrap();
    let secret = Secret::new(protocol, &own, &peer.try_into().unwrap());
    let salt_enc = secret.encrypt(salts);
    let tag = secret.authenticate(&salt_enc);
    let point = own.public_key().to_encoded_point(false);
    let input = build(|e| {
        e.map(4).unwrap();
        e.u8(1).unwrap().map(5).unwrap();
        e.u8(1).unwrap().u8(2).unwrap();
        e.u8(3).unwrap().i8(-25).unwrap();
        e.i8(-1).unwrap().u8(1).unwrap();
        e.i8(-2).unwrap().bytes(point.x().unwrap()).unwrap();
        e.i8(-3).unwrap().bytes(point.y().unwrap()).unwrap();
        e.u8(2).unwrap().bytes(&salt_enc).unwrap();
        e.u8(3).unwrap().bytes(&tag).unwrap();
        e.u8(4).unwrap().u8(protocol).unwrap();
    });
    (secret, input)
}

/// The `hmac-secret` output in `authData`, decrypted.
fn prf_output(secret: &Secret, data: &[u8]) -> Vec<u8> {
    let mut d = Decoder::new(&data[37..]);
    assert_eq!(d.map().unwrap(), Some(1));
    assert_eq!(d.str().unwrap(), "hmac-secret");
    secret.decrypt(d.bytes().unwrap()).unwrap()
}

#[test]
fn hmac_secret_through_the_bridge() {
    for protocol in [1, 2] {
        let (mut client, mode) = mode(fake(protocol));
        let key = register(&mut client, &mode);
        let salts = [[0x01; 32], [0x02; 32]].concat();

        // Through the bridge.
        let (secret, input) = hmac_secret_input(&mut client, protocol, &salts);
        let request = Request {
            hmac_secret: Some(&input),
            ..Request::new(GA, &[("uv", true)])
        }
        .bytes();
        let token = token(&mut client, &mode, &need(&mode, &request));
        let out = rewrite(&mode, &request, &token);
        let response = client.transport().handle(&out);
        let (data, _) = signed(&response, Some(&key));
        let bridged = prf_output(&secret, &data);
        assert_eq!(bridged.len(), 64);

        // Without PIN mode: the computer holds a token of its own.
        let tag = hmac(&client.transport().token_bytes().unwrap(), &HASH);
        let direct = Request {
            hmac_secret: Some(&input),
            auth: (
                Some(&tag[..if protocol == 1 { 16 } else { 32 }]),
                Some(protocol),
            ),
            ..Request::new(GA, &[])
        };
        let response = client.transport().handle(&direct.bytes());
        let (data, _) = signed(&response, Some(&key));
        assert_eq!(prf_output(&secret, &data), bridged);

        // An unverified assertion has another output, so the above says
        // something.
        let unverified = Request {
            hmac_secret: Some(&input),
            ..Request::new(GA, &[])
        };
        let response = client.transport().handle(&unverified.bytes());
        let (data, _) = signed(&response, Some(&key));
        assert_ne!(prf_output(&secret, &data), bridged);
    }
}

/// Section 2: a wrong PIN makes the YubiKey replace its agreement key, so a
/// PRF request held through it fails and has to be repeated.
#[test]
fn a_wrong_pin_spoils_a_held_prf_request() {
    let (mut client, mode) = mode(fake(2));
    register(&mut client, &mode);
    let (_, input) = hmac_secret_input(&mut client, 2, &[0x01; 32]);
    let request = Request {
        hmac_secret: Some(&input),
        ..Request::new(GA, &[("uv", true)])
    }
    .bytes();
    let need = need(&mode, &request);
    let wrong = Pin::new("0000").unwrap().hash();
    client
        .pin_token(mode.info(), &wrong, need.permissions(), Some(need.rp_id))
        .unwrap_err();
    let token = token(&mut client, &mode, &need);
    let out = rewrite(&mode, &request, &token);
    assert_eq!(client.transport().handle(&out), [0x33]);
}

#[test]
fn the_token_is_scoped_to_the_request() {
    for (command, permission) in [(MC, 0x01), (GA, 0x02)] {
        let (mut client, mode) = mode(fake(2));
        let request = Request::new(command, &[("uv", true)]).bytes();
        token(&mut client, &mode, &need(&mode, &request));
        assert_eq!(
            client.transport().token_scope(),
            Some((permission, Some(RP)))
        );
        assert_eq!(client.transport().log.last(), Some(&(0x06, 9)));
    }

    // A preview key has only `getPinToken`, without either limit.
    let (mut client, mode) = mode(Fake {
        preview: true,
        ..fake(1)
    });
    let request = Request::new(GA, &[("uv", true)]).bytes();
    token(&mut client, &mode, &need(&mode, &request));
    assert_eq!(client.transport().token_scope(), Some((0x03, None)));
    assert_eq!(client.transport().log.last(), Some(&(0x06, 5)));
}

#[test]
fn a_token_for_another_request_is_refused() {
    let (mut client, mode) = mode(fake(2));
    register(&mut client, &mode);
    let register = Request::new(MC, &[("uv", true)]).bytes();
    let sign_in = Request::new(GA, &[("uv", true)]).bytes();
    let token = token(&mut client, &mode, &need(&mode, &register));
    let out = rewrite(&mode, &sign_in, &token);
    assert_eq!(client.transport().handle(&out), [0x33]);
}
