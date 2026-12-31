//! The test key, seen as a platform and a relying party see it: responses are
//! decoded, and every signature is checked against the registered public key.
//! The PIN/UV protocols' platform side is written here from the specification,
//! and `getInfo` is also read by `bridge-core`'s client.

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use ble_peer::authenticator::{status, AAGUID, TEST_RP};
use ble_peer::{Authenticator, Verification};
use bridge_core::ctap2::{Client, Transport};
use bridge_core::link::{Entropy, EntropyUnavailable};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use minicbor::{Decoder, Encoder};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

type Enc = Encoder<Vec<u8>>;

const UP: u8 = 0x01;
const UV: u8 = 0x04;
const AT: u8 = 0x40;

/// Different every time, the same every run.
struct Counter(u64);

impl Entropy for Counter {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        for chunk in out.chunks_mut(32) {
            self.0 += 1;
            let block = Sha256::digest(self.0.to_be_bytes());
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        Ok(())
    }
}

fn key(verification: Verification) -> Authenticator {
    Authenticator::new(Box::new(Counter(0)), verification)
}

fn request(command: u8, params: impl FnOnce(&mut Enc)) -> Vec<u8> {
    let mut e = Enc::new(vec![command]);
    params(&mut e);
    e.into_writer()
}

fn ok(key: &mut Authenticator, request: &[u8]) -> Vec<u8> {
    let response = key.handle(request).response;
    assert_eq!(response[0], status::OK, "refused {:#04x}", response[0]);
    response[1..].to_vec()
}

fn refused(key: &mut Authenticator, request: &[u8]) -> u8 {
    let response = key.handle(request).response;
    assert_eq!(response.len(), 1, "not refused");
    response[0]
}

#[derive(Default)]
struct Make<'a> {
    rp: &'a str,
    user: &'a str,
    rk: bool,
    uv: bool,
    exclude: Vec<Vec<u8>>,
    auth: Option<(Vec<u8>, u8)>,
}

fn descriptors(e: &mut Enc, ids: &[Vec<u8>]) {
    e.array(ids.len() as u64).unwrap();
    for id in ids {
        e.map(2).unwrap();
        e.str("id").unwrap().bytes(id).unwrap();
        e.str("type").unwrap().str("public-key").unwrap();
    }
}

fn make_request(m: &Make, client_data_hash: &[u8; 32]) -> Vec<u8> {
    let options = u64::from(m.rk) + u64::from(m.uv);
    request(0x01, |e| {
        e.map(5 + u64::from(options > 0) + u64::from(m.auth.is_some()) * 2)
            .unwrap();
        e.u8(1).unwrap().bytes(client_data_hash).unwrap();
        e.u8(2).unwrap().map(2).unwrap();
        e.str("id").unwrap().str(m.rp).unwrap();
        e.str("name").unwrap().str("A site").unwrap();
        e.u8(3).unwrap().map(3).unwrap();
        e.str("id").unwrap().bytes(m.user.as_bytes()).unwrap();
        e.str("name").unwrap().str(m.user).unwrap();
        e.str("displayName").unwrap().str(m.user).unwrap();
        e.u8(4).unwrap().array(2).unwrap();
        for alg in [-257, -7] {
            e.map(2).unwrap();
            e.str("alg").unwrap().i64(alg).unwrap();
            e.str("type").unwrap().str("public-key").unwrap();
        }
        e.u8(5).unwrap();
        descriptors(e, &m.exclude);
        if options > 0 {
            e.u8(7).unwrap().map(options).unwrap();
            if m.rk {
                e.str("rk").unwrap().bool(true).unwrap();
            }
            if m.uv {
                e.str("uv").unwrap().bool(true).unwrap();
            }
        }
        if let Some((auth, protocol)) = &m.auth {
            e.u8(8).unwrap().bytes(auth).unwrap();
            e.u8(9).unwrap().u8(*protocol).unwrap();
        }
    })
}

struct Registered {
    id: Vec<u8>,
    public: VerifyingKey,
    flags: u8,
}

fn signed(auth_data: &[u8], client_data_hash: &[u8; 32]) -> Vec<u8> {
    [auth_data, client_data_hash].concat()
}

/// Checks the attestation and takes the public key.
fn register(key: &mut Authenticator, m: &Make, client_data_hash: &[u8; 32]) -> Registered {
    let body = ok(key, &make_request(m, client_data_hash));
    let mut d = Decoder::new(&body);
    assert_eq!(d.map().unwrap(), Some(3));
    assert_eq!(d.u8().unwrap(), 1);
    assert_eq!(d.str().unwrap(), "packed");
    assert_eq!(d.u8().unwrap(), 2);
    let auth_data = d.bytes().unwrap();
    assert_eq!(d.u8().unwrap(), 3);
    assert_eq!(d.map().unwrap(), Some(2));
    assert_eq!(d.str().unwrap(), "alg");
    assert_eq!(d.i64().unwrap(), -7);
    assert_eq!(d.str().unwrap(), "sig");
    let signature = Signature::from_der(d.bytes().unwrap()).unwrap();
    assert_eq!(d.position(), body.len());

    assert_eq!(auth_data[..32], Sha256::digest(m.rp.as_bytes())[..]);
    let flags = auth_data[32];
    assert_eq!(flags & (UP | AT), UP | AT);
    assert_eq!(auth_data[37..53], AAGUID);
    assert_eq!(auth_data[53..55], [0, 32]);
    let id = auth_data[55..87].to_vec();
    let mut cose = Decoder::new(&auth_data[87..]);
    assert_eq!(cose.map().unwrap(), Some(5));
    for (label, value) in [(1, 2), (3, -7), (-1, 1)] {
        assert_eq!(cose.i64().unwrap(), label);
        assert_eq!(cose.i64().unwrap(), value);
    }
    let mut point = vec![4];
    for label in [-2, -3] {
        assert_eq!(cose.i64().unwrap(), label);
        point.extend(cose.bytes().unwrap());
    }
    let public = VerifyingKey::from_sec1_bytes(&point).unwrap();
    public
        .verify(&signed(auth_data, client_data_hash), &signature)
        .expect("attestation signature");
    Registered { id, public, flags }
}

#[derive(Default)]
struct Get {
    allow: Vec<Vec<u8>>,
    silent: bool,
    auth: Option<(Vec<u8>, u8)>,
}

fn get(rp: &str, g: &Get, client_data_hash: &[u8; 32]) -> Vec<u8> {
    request(0x02, |e| {
        e.map(3 + u64::from(g.silent) + u64::from(g.auth.is_some()) * 2)
            .unwrap();
        e.u8(1).unwrap().str(rp).unwrap();
        e.u8(2).unwrap().bytes(client_data_hash).unwrap();
        e.u8(3).unwrap();
        descriptors(e, &g.allow);
        if g.silent {
            e.u8(5).unwrap().map(1).unwrap();
            e.str("up").unwrap().bool(false).unwrap();
        }
        if let Some((auth, protocol)) = &g.auth {
            e.u8(6).unwrap().bytes(auth).unwrap();
            e.u8(7).unwrap().u8(*protocol).unwrap();
        }
    })
}

struct Assertion {
    id: Vec<u8>,
    auth_data: Vec<u8>,
    signature: Signature,
    user_id: Option<Vec<u8>>,
    user_name: Option<String>,
    count: u64,
}

impl Assertion {
    fn parse(body: &[u8]) -> Self {
        let mut d = Decoder::new(body);
        let entries = d.map().unwrap().unwrap();
        let (mut id, mut auth_data, mut signature) = (None, None, None);
        let (mut user_id, mut user_name, mut count) = (None, None, 1);
        for _ in 0..entries {
            match d.u8().unwrap() {
                1 => {
                    assert_eq!(d.map().unwrap(), Some(2));
                    assert_eq!(d.str().unwrap(), "id");
                    id = Some(d.bytes().unwrap().to_vec());
                    d.skip().unwrap();
                    d.skip().unwrap();
                }
                2 => auth_data = Some(d.bytes().unwrap().to_vec()),
                3 => signature = Some(Signature::from_der(d.bytes().unwrap()).unwrap()),
                4 => {
                    for _ in 0..d.map().unwrap().unwrap() {
                        match d.str().unwrap() {
                            "id" => user_id = Some(d.bytes().unwrap().to_vec()),
                            "name" => user_name = Some(d.str().unwrap().into()),
                            _ => d.skip().unwrap(),
                        }
                    }
                }
                5 => count = d.u64().unwrap(),
                other => panic!("member {other}"),
            }
        }
        assert_eq!(d.position(), body.len());
        Self {
            id: id.unwrap(),
            auth_data: auth_data.unwrap(),
            signature: signature.unwrap(),
            user_id,
            user_name,
            count,
        }
    }

    fn verify(&self, rp: &str, registered: &Registered, client_data_hash: &[u8; 32]) {
        assert_eq!(self.id, registered.id);
        assert_eq!(self.auth_data[..32], Sha256::digest(rp.as_bytes())[..]);
        registered
            .public
            .verify(&signed(&self.auth_data, client_data_hash), &self.signature)
            .expect("assertion signature");
    }

    fn flags(&self) -> u8 {
        self.auth_data[32]
    }

    fn counter(&self) -> u32 {
        u32::from_be_bytes(self.auth_data[33..37].try_into().unwrap())
    }
}

fn account<'a>(user: &'a str) -> Make<'a> {
    Make {
        rp: TEST_RP,
        user,
        rk: true,
        ..Make::default()
    }
}

#[test]
fn registers_and_signs_in() {
    let mut key = key(Verification::None);
    let registered = register(&mut key, &account("throwaway"), &[1; 32]);
    assert_eq!(registered.flags, UP | AT);

    let mut counter = 0;
    for allow in [vec![], vec![vec![0; 32], registered.id.clone()]] {
        let g = Get {
            allow,
            ..Get::default()
        };
        let body = ok(&mut key, &get(TEST_RP, &g, &[2; 32]));
        let assertion = Assertion::parse(&body);
        assertion.verify(TEST_RP, &registered, &[2; 32]);
        assert_eq!(assertion.flags(), UP);
        assert_eq!(assertion.user_id.as_deref(), Some(&b"throwaway"[..]));
        // No names without user verification.
        assert_eq!(assertion.user_name, None);
        assert!(assertion.counter() > counter);
        counter = assertion.counter();
    }
}

#[test]
fn lists_every_account_newest_first() {
    let mut key = key(Verification::None);
    let first = register(&mut key, &account("one"), &[1; 32]);
    let second = register(&mut key, &account("two"), &[1; 32]);
    let body = ok(&mut key, &get(TEST_RP, &Get::default(), &[3; 32]));
    let assertion = Assertion::parse(&body);
    assert_eq!(assertion.count, 2);
    assertion.verify(TEST_RP, &second, &[3; 32]);
    let next = Assertion::parse(&ok(&mut key, &[0x08]));
    next.verify(TEST_RP, &first, &[3; 32]);
    assert_eq!(refused(&mut key, &[0x08]), status::NOT_ALLOWED);
}

#[test]
fn replaces_the_credential_of_the_same_account() {
    let mut key = key(Verification::None);
    register(&mut key, &account("one"), &[1; 32]);
    let newer = register(&mut key, &account("one"), &[1; 32]);
    let assertion = Assertion::parse(&ok(&mut key, &get(TEST_RP, &Get::default(), &[3; 32])));
    assert_eq!(assertion.count, 1);
    assertion.verify(TEST_RP, &newer, &[3; 32]);
}

#[test]
fn a_credential_that_is_not_discoverable_needs_a_list() {
    let mut key = key(Verification::None);
    let m = Make {
        rk: false,
        ..account("one")
    };
    let registered = register(&mut key, &m, &[1; 32]);
    assert_eq!(
        refused(&mut key, &get(TEST_RP, &Get::default(), &[3; 32])),
        status::NO_CREDENTIALS
    );
    let g = Get {
        allow: vec![registered.id.clone()],
        silent: true,
        ..Get::default()
    };
    // The browser's question whether a credential is here: no user presence.
    let assertion = Assertion::parse(&ok(&mut key, &get(TEST_RP, &g, &[3; 32])));
    assertion.verify(TEST_RP, &registered, &[3; 32]);
    assert_eq!(assertion.flags(), 0);
    assert_eq!(assertion.user_id, None);
}

#[test]
fn honours_the_exclude_list() {
    let mut key = key(Verification::None);
    let registered = register(&mut key, &account("one"), &[1; 32]);
    let m = Make {
        exclude: vec![registered.id],
        ..account("two")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &[1; 32])),
        status::CREDENTIAL_EXCLUDED
    );
}

#[test]
fn serves_only_test_sites() {
    let mut key = key(Verification::None);
    for rp in ["github.com", "evil.webauthn.io", "webauthn.io.example"] {
        let m = Make {
            rp,
            ..account("one")
        };
        assert_eq!(
            refused(&mut key, &make_request(&m, &[1; 32])),
            status::OPERATION_DENIED
        );
        assert_eq!(
            refused(&mut key, &get(rp, &Get::default(), &[1; 32])),
            status::OPERATION_DENIED
        );
    }
    key.allow_rp("demo.example");
    let m = Make {
        rp: "demo.example",
        ..account("one")
    };
    register(&mut key, &m, &[1; 32]);
}

#[test]
fn without_uv_there_is_no_verification_to_ask_for() {
    let mut key = key(Verification::None);
    let m = Make {
        uv: true,
        ..account("one")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &[1; 32])),
        status::INVALID_OPTION
    );
    let get_uv_retries = request(0x06, |e| {
        e.map(1).unwrap().u8(2).unwrap().u8(7).unwrap();
    });
    assert_eq!(refused(&mut key, &get_uv_retries), status::INVALID_COMMAND);
}

struct Direct(Authenticator);

impl Transport for Direct {
    type Error = ();

    fn transact<O>(&mut self, request: &[u8], read: impl FnOnce(&[u8]) -> O) -> Result<O, ()> {
        Ok(read(&self.0.handle(request).response))
    }
}

#[test]
fn get_info_says_what_it_offers() {
    for (verification, uv, pin) in [
        (Verification::None, None, None),
        (Verification::Uv, Some(true), None),
        (Verification::UvAndPin, Some(true), Some(true)),
    ] {
        let mut client = Client::new(Direct(key(verification)), Counter(0));
        let info = client.get_info().expect("a getInfo the client can read");
        assert!(info.versions.fido_2_1);
        assert_eq!(info.aaguid, AAGUID);
        assert_eq!(info.uv, uv);
        assert_eq!(info.client_pin, pin);
        assert_eq!(info.pin_uv_auth_token, uv.is_some());
        assert_eq!(info.max_msg_size, 2048);
    }
}

fn hmac(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap();
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

/// The platform's half of `getPinUvAuthTokenUsingUvWithPermissions`.
fn token(key: &mut Authenticator, protocol: u8, permissions: u8, rp: &str) -> Vec<u8> {
    let agreement = request(0x06, |e| {
        e.map(2).unwrap();
        e.u8(1).unwrap().u8(protocol).unwrap();
        e.u8(2).unwrap().u8(2).unwrap();
    });
    let body = ok(key, &agreement);
    let mut d = Decoder::new(&body);
    assert_eq!(d.map().unwrap(), Some(1));
    assert_eq!(d.u8().unwrap(), 1);
    assert_eq!(d.map().unwrap(), Some(5));
    let mut point = vec![4];
    for label in [1, 3, -1, -2, -3] {
        assert_eq!(d.i64().unwrap(), label);
        if label < -1 {
            point.extend(d.bytes().unwrap());
        } else {
            d.skip().unwrap();
        }
    }
    let theirs = PublicKey::from_sec1_bytes(&point).unwrap();
    let ours = SecretKey::from_slice(&[0x33; 32]).unwrap();
    let public = ours.public_key().to_encoded_point(false);
    let z = p256::ecdh::diffie_hellman(ours.to_nonzero_scalar(), theirs.as_affine());

    let get_token = request(0x06, |e| {
        e.map(5).unwrap();
        e.u8(1).unwrap().u8(protocol).unwrap();
        e.u8(2).unwrap().u8(6).unwrap();
        e.u8(3).unwrap().map(5).unwrap();
        e.u8(1).unwrap().u8(2).unwrap();
        e.u8(3).unwrap().i8(-25).unwrap();
        e.i8(-1).unwrap().u8(1).unwrap();
        e.i8(-2).unwrap().bytes(public.x().unwrap()).unwrap();
        e.i8(-3).unwrap().bytes(public.y().unwrap()).unwrap();
        e.u8(9).unwrap().u8(permissions).unwrap();
        e.u8(10).unwrap().str(rp).unwrap();
    });
    let body = ok(key, &get_token);
    let mut d = Decoder::new(&body);
    assert_eq!(d.map().unwrap(), Some(1));
    assert_eq!(d.u8().unwrap(), 2);
    let encrypted = d.bytes().unwrap();

    let z = z.raw_secret_bytes();
    let mut aes_key: [u8; 32] = Sha256::digest(z).into();
    let (mut iv, mut data) = ([0; 16], encrypted);
    if protocol == 2 {
        Hkdf::<Sha256>::new(Some(&[0; 32]), z)
            .expand(b"CTAP2 AES key", &mut aes_key)
            .unwrap();
        iv.copy_from_slice(&encrypted[..16]);
        data = &encrypted[16..];
    }
    cbc::Decryptor::<aes::Aes256>::new(&aes_key.into(), &iv.into())
        .decrypt_padded_vec_mut::<NoPadding>(data)
        .unwrap()
}

fn auth(token: &[u8], protocol: u8, client_data_hash: &[u8; 32]) -> Option<(Vec<u8>, u8)> {
    let mut tag = hmac(token, client_data_hash);
    if protocol == 1 {
        tag.truncate(16);
    }
    Some((tag, protocol))
}

#[test]
fn registers_and_signs_in_with_built_in_uv() {
    for protocol in [1, 2] {
        let mut key = key(Verification::Uv);
        let (mc, ga) = ([1; 32], [2; 32]);
        let bytes = token(&mut key, protocol, 0x01, TEST_RP);
        assert_eq!(bytes.len(), 32);
        let m = Make {
            auth: auth(&bytes, protocol, &mc),
            ..account("throwaway")
        };
        let registered = register(&mut key, &m, &mc);
        assert_eq!(registered.flags, UP | UV | AT);

        let bytes = token(&mut key, protocol, 0x02, TEST_RP);
        let g = Get {
            auth: auth(&bytes, protocol, &ga),
            ..Get::default()
        };
        let assertion = Assertion::parse(&ok(&mut key, &get(TEST_RP, &g, &ga)));
        assertion.verify(TEST_RP, &registered, &ga);
        assert_eq!(assertion.flags(), UP | UV);
        assert_eq!(assertion.user_name.as_deref(), Some("throwaway"));
    }
}

#[test]
fn takes_the_uv_option() {
    let mut key = key(Verification::Uv);
    let m = Make {
        uv: true,
        ..account("one")
    };
    assert_eq!(register(&mut key, &m, &[1; 32]).flags, UP | UV | AT);
}

#[test]
fn a_token_is_only_good_for_what_it_was_asked_for() {
    let mut key = key(Verification::Uv);
    let hash = [1; 32];
    // A discoverable credential needs user verification.
    assert_eq!(
        refused(&mut key, &make_request(&account("one"), &hash)),
        status::PUAT_REQUIRED
    );
    let bytes = token(&mut key, 2, 0x02, TEST_RP);
    let m = Make {
        auth: auth(&bytes, 2, &hash),
        ..account("one")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &hash)),
        status::PIN_AUTH_INVALID,
        "no permission"
    );
    let bytes = token(&mut key, 2, 0x01, TEST_RP);
    let m = Make {
        auth: auth(&bytes, 2, &[9; 32]),
        ..account("one")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &hash)),
        status::PIN_AUTH_INVALID,
        "another request's signature"
    );
    key.allow_rp("demo.example");
    let m = Make {
        rp: "demo.example",
        auth: auth(&bytes, 2, &hash),
        ..account("one")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &hash)),
        status::PIN_AUTH_INVALID,
        "another site"
    );
}

#[test]
fn every_pin_is_refused() {
    let mut key = key(Verification::UvAndPin);
    for sub_command in [5, 9] {
        let pin_token = request(0x06, |e| {
            e.map(2).unwrap();
            e.u8(1).unwrap().u8(2).unwrap();
            e.u8(2).unwrap().u8(sub_command).unwrap();
        });
        assert_eq!(refused(&mut key, &pin_token), status::PIN_INVALID);
    }
}

#[test]
fn logs_names_and_survives_junk() {
    let mut key = key(Verification::Uv);
    let handled = key.handle(&[0x06, 0xa1, 0x02, 0x06]);
    assert_eq!(
        handled.name,
        "clientPIN/getPinUvAuthTokenUsingUvWithPermissions"
    );
    assert_eq!(handled.response, [status::MISSING_PARAMETER]);
    let valid = make_request(&account("one"), &[1; 32]);
    for len in 0..valid.len() {
        let response = key.handle(&valid[..len]).response;
        assert_ne!(response[0], status::OK, "cut at {len}");
    }
    // Huge and indefinite lengths.
    for junk in [
        &[0x01, 0xbb, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..],
        &[0x02, 0xbf, 0xff],
        &[0x02, 0xa1, 0x03, 0x9b, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0],
        &[0xee],
    ] {
        assert_ne!(key.handle(junk).response[0], status::OK);
    }
}

#[test]
fn blocked_uv_gives_no_token() {
    let mut key = key(Verification::UvAndPin);
    key.block_uv();
    let token = request(0x06, |e| {
        e.map(2).unwrap();
        e.u8(1).unwrap().u8(2).unwrap();
        e.u8(2).unwrap().u8(6).unwrap();
    });
    assert_eq!(refused(&mut key, &token), status::UV_BLOCKED);
    let m = Make {
        uv: true,
        ..account("one")
    };
    assert_eq!(
        refused(&mut key, &make_request(&m, &[1; 32])),
        status::UV_BLOCKED
    );
}

/// `makeCredential` with `extensions: {hmac-secret: true}`.
fn make_with_hmac_secret() -> Vec<u8> {
    let mut bytes = make_request(&account("one"), &[1; 32]);
    // One more entry in the map.
    bytes[1] += 1;
    let mut e = Enc::new(bytes);
    e.u8(6).unwrap().map(1).unwrap();
    e.str("hmac-secret").unwrap().bool(true).unwrap();
    e.into_writer()
}

#[test]
fn prf_is_offered_and_seen_only_when_asked_for() {
    for prf in [false, true] {
        let mut key = key(Verification::None);
        if prf {
            key.offer_prf();
        }
        let info = key.handle(&[0x04]).response;
        assert_eq!(
            info.windows(11).any(|w| w == b"hmac-secret"),
            prf,
            "getInfo"
        );
        let mut client = Client::new(Direct(key), Counter(0));
        client.get_info().expect("a getInfo the client can read");
    }
    let mut key = key(Verification::None);
    key.offer_prf();
    let handled = key.handle(&make_with_hmac_secret());
    assert_eq!(handled.name, "makeCredential with hmac-secret (PRF)");
    assert_eq!(handled.response[0], status::OK);
    let mut d = Decoder::new(&handled.response[1..]);
    d.map().unwrap();
    d.u8().unwrap();
    d.str().unwrap();
    d.u8().unwrap();
    let auth_data = d.bytes().unwrap();
    assert_eq!(auth_data[32] & 0x80, 0x80);
    assert!(auth_data.ends_with(b"\xa1\x6bhmac-secret\xf5"));

    let get = request(0x02, |e| {
        e.map(3).unwrap();
        e.u8(1).unwrap().str(TEST_RP).unwrap();
        e.u8(2).unwrap().bytes(&[2; 32]).unwrap();
        e.u8(4).unwrap().map(1).unwrap();
        e.str("hmac-secret").unwrap().map(0).unwrap();
    });
    assert_eq!(key.handle(&get).name, "getAssertion with hmac-secret (PRF)");
}

/// `ble-peer serve --no-token` (profile A), or with `--with-pin` (profile B).
fn no_token_key(verification: Verification) -> Authenticator {
    let mut key = key(verification);
    key.withdraw_token();
    key
}

#[test]
fn no_token_profiles_offer_uv_alone() {
    for (verification, pin) in [
        (Verification::Uv, None),
        (Verification::UvAndPin, Some(true)),
    ] {
        let response = no_token_key(verification).handle(&[0x04]).response;
        for absent in ["FIDO_2_1", "pinUvAuthToken"] {
            assert!(
                !response
                    .windows(absent.len())
                    .any(|w| w == absent.as_bytes()),
                "{absent}"
            );
        }
        let mut client = Client::new(Direct(no_token_key(verification)), Counter(0));
        let info = client.get_info().expect("a getInfo the client can read");
        assert!(info.versions.fido_2_0 && !info.versions.fido_2_1);
        assert_eq!(info.uv, Some(true));
        assert_eq!(info.client_pin, pin);
        assert!(!info.pin_uv_auth_token);
    }
}

#[test]
fn no_token_profiles_verify_on_the_uv_option() {
    for verification in [Verification::Uv, Verification::UvAndPin] {
        let mut key = no_token_key(verification);
        let m = Make {
            uv: true,
            ..account("one")
        };
        let handled = key.handle(&make_request(&m, &[1; 32]));
        assert!(handled.asked_uv);
        assert_eq!(handled.response[0], status::OK);
        let registered = register(&mut key, &m, &[1; 32]);
        assert_eq!(registered.flags, UP | UV | AT);

        let with_uv = request(0x02, |e| {
            e.map(3).unwrap();
            e.u8(1).unwrap().str(TEST_RP).unwrap();
            e.u8(2).unwrap().bytes(&[2; 32]).unwrap();
            e.u8(5).unwrap().map(1).unwrap();
            e.str("uv").unwrap().bool(true).unwrap();
        });
        assert!(key.handle(&with_uv).asked_uv);
        let assertion = Assertion::parse(&ok(&mut key, &with_uv));
        assertion.verify(TEST_RP, &registered, &[2; 32]);
        assert_eq!(assertion.flags(), UP | UV);

        // Without it a sign-in is not verified.
        let without = get(TEST_RP, &Get::default(), &[2; 32]);
        assert!(!key.handle(&without).asked_uv);
        let assertion = Assertion::parse(&ok(&mut key, &without));
        assert_eq!(assertion.flags(), UP);
    }
}

#[test]
fn no_token_profiles_verify_what_the_key_behind_would_refuse() {
    let mut key = no_token_key(Verification::Uv);
    // Discoverable, no `uv`: the bridge verifies unasked.
    let registered = register(&mut key, &account("one"), &[1; 32]);
    assert_eq!(registered.flags, UP | UV | AT);
    let m = Make {
        rk: false,
        ..account("two")
    };
    assert_eq!(register(&mut key, &m, &[1; 32]).flags, UP | AT);
}

#[test]
fn no_token_profiles_hand_out_no_token() {
    for verification in [Verification::Uv, Verification::UvAndPin] {
        let mut key = no_token_key(verification);
        let pin = |sub_command| {
            request(0x06, |e| {
                e.map(2).unwrap();
                e.u8(1).unwrap().u8(2).unwrap();
                e.u8(2).unwrap().u8(sub_command).unwrap();
            })
        };
        assert_eq!(refused(&mut key, &pin(6)), status::INVALID_COMMAND);
        assert_eq!(refused(&mut key, &pin(7)), status::INVALID_COMMAND);
        // What passes through to the key behind, which has a PIN.
        ok(&mut key, &pin(1));
        ok(&mut key, &pin(2));
        assert_eq!(refused(&mut key, &pin(5)), status::PIN_INVALID);
        assert_eq!(refused(&mut key, &pin(9)), status::PIN_INVALID);
        let m = Make {
            auth: Some((Vec::new(), 2)),
            ..account("one")
        };
        assert_eq!(
            refused(&mut key, &make_request(&m, &[1; 32])),
            status::PIN_INVALID
        );
    }
}
