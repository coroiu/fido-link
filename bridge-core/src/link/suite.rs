//! The Noise primitives.

use noise_protocol::{HandshakeState, DH};
use noise_rust_crypto::{sensitive::Sensitive, ChaCha20Poly1305, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use super::KEY_LEN;

/// X25519 without its own randomness.
///
/// `noise-rust-crypto`'s version only builds with `getrandom`.
pub(super) enum X25519 {}

impl DH for X25519 {
    type Key = Sensitive<[u8; KEY_LEN]>;
    type Pubkey = [u8; KEY_LEN];
    type Output = Sensitive<[u8; KEY_LEN]>;

    fn name() -> &'static str {
        "25519"
    }

    fn genkey() -> Self::Key {
        // Only called for a handshake built without an ephemeral key, and
        // `handshake::noise_state` always supplies one.
        unreachable!("ephemeral keys come from link::Entropy")
    }

    fn pubkey(k: &Self::Key) -> Self::Pubkey {
        public_key(k)
    }

    fn dh(k: &Self::Key, pk: &Self::Pubkey) -> Result<Self::Output, ()> {
        let shared = StaticSecret::from(**k).diffie_hellman(&PublicKey::from(*pk));
        if !shared.was_contributory() {
            return Err(());
        }
        Ok(secret(shared.as_bytes()))
    }
}

pub(super) type Cipher = ChaCha20Poly1305;
pub(super) type Noise = HandshakeState<X25519, Cipher, Sha256>;

pub(super) fn public_key(private: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    PublicKey::from(&StaticSecret::from(*private)).to_bytes()
}

pub(super) fn secret(bytes: &[u8; KEY_LEN]) -> Sensitive<[u8; KEY_LEN]> {
    Sensitive::from(Zeroizing::new(*bytes))
}
