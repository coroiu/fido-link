//! What USB pairing leaves on each board.

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{suite, Entropy, EntropyUnavailable, KEY_LEN};

/// Length of [`PairingRecord::to_bytes`].
pub const RECORD_LEN: usize = 2 + 4 * KEY_LEN;

const VERSION: u8 = 1;

/// A board's static X25519 key pair, generated once for pairing.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Identity {
    private: [u8; KEY_LEN],
    #[zeroize(skip)]
    public: [u8; KEY_LEN],
}

impl Identity {
    pub fn generate(entropy: &mut impl Entropy) -> Result<Self, EntropyUnavailable> {
        let mut private = Zeroizing::new([0; KEY_LEN]);
        entropy.fill(&mut *private)?;
        Ok(Self {
            public: suite::public_key(&private),
            private: *private,
        })
    }

    /// The half to send to the other board over USB.
    pub fn public(&self) -> [u8; KEY_LEN] {
        self.public
    }
}

/// One side of a pairing. Holds secrets: store it, never log or export it.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct PairingRecord {
    pub(super) local_private: [u8; KEY_LEN],
    pub(super) peer_public: [u8; KEY_LEN],
    pub(super) current: [u8; KEY_LEN],
    /// Only the responder keeps one.
    pub(super) previous: Option<[u8; KEY_LEN]>,
}

impl PairingRecord {
    /// A fresh pairing. `secret` must be the same 32 random bytes on both
    /// boards, exchanged over USB only.
    pub fn new(identity: &Identity, peer_public: [u8; KEY_LEN], secret: [u8; KEY_LEN]) -> Self {
        Self {
            local_private: identity.private,
            peer_public,
            current: secret,
            previous: None,
        }
    }

    /// Fixed-size form for storage.
    pub fn to_bytes(&self) -> Zeroizing<[u8; RECORD_LEN]> {
        let mut out = Zeroizing::new([0; RECORD_LEN]);
        out[0] = VERSION;
        out[1] = u8::from(self.previous.is_some());
        let previous = self.previous.unwrap_or([0; KEY_LEN]);
        let fields = [
            &self.local_private,
            &self.peer_public,
            &self.current,
            &previous,
        ];
        for (chunk, field) in out[2..].as_chunks_mut::<KEY_LEN>().0.iter_mut().zip(fields) {
            chunk.copy_from_slice(field);
        }
        out
    }

    /// `None` if `bytes` is not a record of this version.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; RECORD_LEN] = bytes.try_into().ok()?;
        let has_previous = match (bytes[0], bytes[1]) {
            (VERSION, 0) => false,
            (VERSION, 1) => true,
            _ => return None,
        };
        let field = |i: usize| {
            let mut key = [0; KEY_LEN];
            key.copy_from_slice(&bytes[2 + i * KEY_LEN..2 + (i + 1) * KEY_LEN]);
            key
        };
        Some(Self {
            local_private: field(0),
            peer_public: field(1),
            current: field(2),
            previous: has_previous.then(|| field(3)),
        })
    }
}

/// Persistent storage for the pairing record.
pub trait PairingStore {
    type Error;

    fn load(&mut self) -> Result<PairingRecord, Self::Error>;

    /// Must be durable: once this returns `Ok`, a power cut must not bring back
    /// the old record. The other board is told to move on right afterwards, so
    /// a write still in a cache or queue can lock the boards out.
    ///
    /// Must also be atomic: after a power cut during the call, the old or the
    /// new record is loaded, never a mix.
    fn save(&mut self, record: &PairingRecord) -> Result<(), Self::Error>;
}
