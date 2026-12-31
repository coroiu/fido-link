//! The developer update protocol: one TCP connection per request.
//!
//! 1. The board sends [`Hello`]. A client that only wants the status closes.
//! 2. The client sends an [`Offer`]: image length, SHA-256 and an Ed25519
//!    signature over both and the nonce of this connection.
//! 3. The board answers with one [`Reply`] byte. Flash is not touched unless it
//!    is [`Reply::Ok`].
//! 4. The client sends the image; the board writes it, checks the hash, makes
//!    it the boot image and answers with a second [`Reply`].
//!
//! The board holds only the public key, so reading its flash does not allow
//! pushing to it. The nonce makes a recorded offer useless later. Nothing is
//! encrypted, and the client does not authenticate the board.

use ed25519_dalek::Signature;
pub use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};

pub const PORT: u16 = 3232;
pub const VERSION: u8 = 1;
/// Size of each OTA partition in `key-unit/partitions.csv`.
pub const SLOT_SIZE: u32 = 0x60_0000;

pub const NONCE_LEN: usize = 32;
pub const HASH_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;
pub const KEY_LEN: usize = 32;
pub const HELLO_LEN: usize = 4 + 1 + 1 + 1 + 4 + NONCE_LEN;
pub const OFFER_LEN: usize = 4 + 4 + HASH_LEN + SIGNATURE_LEN;
pub const MESSAGE_LEN: usize = DOMAIN.len() + NONCE_LEN + 4 + HASH_LEN;

const HELLO_MAGIC: &[u8; 4] = b"FLDV";
const OFFER_MAGIC: &[u8; 4] = b"FLUP";
const DOMAIN: &[u8] = b"fido-link-dev-update-v1";
const FLAG_TRIAL: u8 = 1;

/// What the board says first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    /// The OTA slot that is running, 0 or 1.
    pub slot: u8,
    /// The running image is not confirmed yet, so no update is accepted.
    pub trial: bool,
    /// Random per boot, so a client can tell that the board has rebooted.
    pub boot_id: [u8; 4],
    /// Random per connection.
    pub nonce: [u8; NONCE_LEN],
}

impl Hello {
    pub fn encode(&self) -> [u8; HELLO_LEN] {
        let mut out = [0; HELLO_LEN];
        out[..4].copy_from_slice(HELLO_MAGIC);
        out[4] = VERSION;
        out[5] = self.slot;
        out[6] = if self.trial { FLAG_TRIAL } else { 0 };
        out[7..11].copy_from_slice(&self.boot_id);
        out[11..].copy_from_slice(&self.nonce);
        out
    }

    /// `None` if this is not a board speaking this version.
    pub fn decode(data: &[u8; HELLO_LEN]) -> Option<Self> {
        if &data[..4] != HELLO_MAGIC || data[4] != VERSION {
            return None;
        }
        Some(Self {
            slot: data[5],
            trial: data[6] & FLAG_TRIAL != 0,
            boot_id: data[7..11].try_into().ok()?,
            nonce: data[11..].try_into().ok()?,
        })
    }
}

/// An image the client wants to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub len: u32,
    pub hash: [u8; HASH_LEN],
    pub signature: [u8; SIGNATURE_LEN],
}

impl Offer {
    pub fn encode(&self) -> [u8; OFFER_LEN] {
        let mut out = [0; OFFER_LEN];
        out[..4].copy_from_slice(OFFER_MAGIC);
        out[4..8].copy_from_slice(&self.len.to_le_bytes());
        out[8..40].copy_from_slice(&self.hash);
        out[40..].copy_from_slice(&self.signature);
        out
    }

    pub fn decode(data: &[u8; OFFER_LEN]) -> Option<Self> {
        if &data[..4] != OFFER_MAGIC {
            return None;
        }
        Some(Self {
            len: u32::from_le_bytes(data[4..8].try_into().ok()?),
            hash: data[8..40].try_into().ok()?,
            signature: data[40..].try_into().ok()?,
        })
    }
}

/// The bytes the signature covers.
pub fn signed_message(
    nonce: &[u8; NONCE_LEN],
    len: u32,
    hash: &[u8; HASH_LEN],
) -> [u8; MESSAGE_LEN] {
    let mut out = [0; MESSAGE_LEN];
    let (domain, rest) = out.split_at_mut(DOMAIN.len());
    domain.copy_from_slice(DOMAIN);
    rest[..NONCE_LEN].copy_from_slice(nonce);
    rest[NONCE_LEN..NONCE_LEN + 4].copy_from_slice(&len.to_le_bytes());
    rest[NONCE_LEN + 4..].copy_from_slice(hash);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reply {
    Ok = 0,
    BadRequest = 1,
    BadSignature = 2,
    BadSize = 3,
    /// The running image is on trial, or an update already awaits its reboot.
    Busy = 4,
    Flash = 5,
    HashMismatch = 6,
}

impl Reply {
    pub fn decode(byte: u8) -> Option<Self> {
        [
            Reply::Ok,
            Reply::BadRequest,
            Reply::BadSignature,
            Reply::BadSize,
            Reply::Busy,
            Reply::Flash,
            Reply::HashMismatch,
        ]
        .into_iter()
        .find(|&reply| reply as u8 == byte)
    }
}

/// 64 hex digits to a key.
pub fn parse_key(hex: &str) -> Option<[u8; KEY_LEN]> {
    let hex = hex.trim().as_bytes();
    if hex.len() != 2 * KEY_LEN {
        return None;
    }
    let mut key = [0; KEY_LEN];
    for (byte, pair) in key.iter_mut().zip(hex.as_chunks::<2>().0) {
        let high = char::from(pair[0]).to_digit(16)?;
        let low = char::from(pair[1]).to_digit(16)?;
        *byte = (high * 16 + low) as u8;
    }
    Some(key)
}

/// The connection. Reads and writes must time out by themselves.
pub trait Stream {
    type Error;
    /// `Ok(0)` means the other end has closed.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error>;
    fn write_all(&mut self, data: &[u8]) -> Result<(), Self::Error>;
}

/// Where an image goes.
pub trait Target {
    type Error;
    type Image<'a>: Image<Error = Self::Error>
    where
        Self: 'a;
    /// Prepares the inactive slot for `len` bytes.
    fn begin(&mut self, len: u32) -> Result<Self::Image<'_>, Self::Error>;
}

/// An image being written. Dropping it abandons it.
pub trait Image {
    type Error;
    fn write(&mut self, data: &[u8]) -> Result<(), Self::Error>;
    /// Validates the image and makes it the one to boot.
    fn commit(self) -> Result<(), Self::Error>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// The client only wanted the status.
    Status,
    /// An image was installed: reboot.
    Installed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error<S, T> {
    Stream(S),
    Flash(T),
    /// The client closed in the middle of a request.
    Closed,
    /// `tick` said stop.
    Timeout,
    /// Refused, and the client has been told why.
    Rejected(Reply),
}

/// Serves one connection.
///
/// `tick` is called before every read; it returns false once the connection has
/// taken too long. `buf` holds the image on its way to flash.
pub fn serve<S: Stream, T: Target>(
    stream: &mut S,
    target: &mut T,
    key: &VerifyingKey,
    hello: &Hello,
    busy: bool,
    buf: &mut [u8],
    tick: &mut dyn FnMut() -> bool,
) -> Result<Served, Error<S::Error, T::Error>> {
    stream.write_all(&hello.encode()).map_err(Error::Stream)?;

    let mut raw = [0; OFFER_LEN];
    match fill(stream, &mut raw, tick) {
        Ok(()) => {}
        Err(Short::Closed(0)) => return Ok(Served::Status),
        Err(e) => return Err(e.into()),
    }
    let Some(offer) = Offer::decode(&raw) else {
        return Err(reject(stream, Reply::BadRequest));
    };
    let message = signed_message(&hello.nonce, offer.len, &offer.hash);
    if key
        .verify_strict(&message, &Signature::from_bytes(&offer.signature))
        .is_err()
    {
        return Err(reject(stream, Reply::BadSignature));
    }
    if offer.len == 0 || offer.len > SLOT_SIZE || buf.is_empty() {
        return Err(reject(stream, Reply::BadSize));
    }
    if busy || hello.trial {
        return Err(reject(stream, Reply::Busy));
    }

    let mut image = match target.begin(offer.len) {
        Ok(image) => image,
        Err(e) => {
            let _ = stream.write_all(&[Reply::Flash as u8]);
            return Err(Error::Flash(e));
        }
    };
    stream
        .write_all(&[Reply::Ok as u8])
        .map_err(Error::Stream)?;

    let mut hasher = Sha256::new();
    let mut left = offer.len as usize;
    while left > 0 {
        let want = left.min(buf.len());
        let chunk = &mut buf[..want];
        fill(stream, chunk, tick)?;
        hasher.update(&*chunk);
        if let Err(e) = image.write(chunk) {
            let _ = stream.write_all(&[Reply::Flash as u8]);
            return Err(Error::Flash(e));
        }
        left -= want;
    }
    if hasher.finalize()[..] != offer.hash {
        return Err(reject(stream, Reply::HashMismatch));
    }
    if let Err(e) = image.commit() {
        let _ = stream.write_all(&[Reply::Flash as u8]);
        return Err(Error::Flash(e));
    }
    // The boot image has changed: a reboot is due even if this does not arrive.
    let _ = stream.write_all(&[Reply::Ok as u8]);
    Ok(Served::Installed)
}

enum Short<E> {
    /// Closed after this many bytes.
    Closed(usize),
    Timeout,
    Stream(E),
}

impl<S, T> From<Short<S>> for Error<S, T> {
    fn from(short: Short<S>) -> Self {
        match short {
            Short::Closed(_) => Error::Closed,
            Short::Timeout => Error::Timeout,
            Short::Stream(e) => Error::Stream(e),
        }
    }
}

fn fill<S: Stream>(
    stream: &mut S,
    buf: &mut [u8],
    tick: &mut dyn FnMut() -> bool,
) -> Result<(), Short<S::Error>> {
    let mut done = 0;
    while done < buf.len() {
        if !tick() {
            return Err(Short::Timeout);
        }
        match stream.read(&mut buf[done..]).map_err(Short::Stream)? {
            0 => return Err(Short::Closed(done)),
            // Never past the end, whatever the stream claims.
            n => done += n.min(buf.len() - done),
        }
    }
    Ok(())
}

/// Tells the client, if it still listens.
fn reject<S: Stream, E>(stream: &mut S, reply: Reply) -> Error<S::Error, E> {
    let _ = stream.write_all(&[reply as u8]);
    Error::Rejected(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use ed25519_dalek::{Signer, SigningKey};

    const NONCE: [u8; NONCE_LEN] = [7; NONCE_LEN];

    struct Pipe {
        input: Vec<u8>,
        read: usize,
        output: Vec<u8>,
    }

    impl Stream for Pipe {
        type Error = ();
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
            // Short reads, as TCP may do.
            let n = buf.len().min(self.input.len() - self.read).min(13);
            buf[..n].copy_from_slice(&self.input[self.read..self.read + n]);
            self.read += n;
            Ok(n)
        }
        fn write_all(&mut self, data: &[u8]) -> Result<(), ()> {
            self.output.extend_from_slice(data);
            Ok(())
        }
    }

    #[derive(Default)]
    struct Flash {
        begun: Option<u32>,
        written: Vec<u8>,
        committed: bool,
        fail_write: bool,
    }

    struct Writer<'a>(&'a mut Flash);

    impl Target for Flash {
        type Error = ();
        type Image<'a> = Writer<'a>;
        fn begin(&mut self, len: u32) -> Result<Writer<'_>, ()> {
            self.begun = Some(len);
            Ok(Writer(self))
        }
    }

    impl Image for Writer<'_> {
        type Error = ();
        fn write(&mut self, data: &[u8]) -> Result<(), ()> {
            if self.0.fail_write {
                return Err(());
            }
            self.0.written.extend_from_slice(data);
            Ok(())
        }
        fn commit(self) -> Result<(), ()> {
            self.0.committed = true;
            Ok(())
        }
    }

    fn signer() -> SigningKey {
        SigningKey::from_bytes(&[1; KEY_LEN])
    }

    fn image() -> Vec<u8> {
        (0..1000u32).map(|i| i as u8).collect()
    }

    fn request(key: &SigningKey, nonce: [u8; NONCE_LEN], data: &[u8]) -> Vec<u8> {
        let len = data.len() as u32;
        let hash: [u8; HASH_LEN] = Sha256::digest(data).into();
        let signature = key.sign(&signed_message(&nonce, len, &hash)).to_bytes();
        let mut out = Offer {
            len,
            hash,
            signature,
        }
        .encode()
        .to_vec();
        out.extend_from_slice(data);
        out
    }

    fn hello(trial: bool) -> Hello {
        Hello {
            slot: 1,
            trial,
            boot_id: [1, 2, 3, 4],
            nonce: NONCE,
        }
    }

    type Outcome = Result<Served, Error<(), ()>>;

    fn run(input: Vec<u8>, flash: &mut Flash, trial: bool, busy: bool) -> (Outcome, Vec<u8>) {
        let mut pipe = Pipe {
            input,
            read: 0,
            output: Vec::new(),
        };
        let mut buf = [0; 64];
        let result = serve(
            &mut pipe,
            flash,
            &signer().verifying_key(),
            &hello(trial),
            busy,
            &mut buf,
            &mut || true,
        );
        assert_eq!(pipe.output[..HELLO_LEN], hello(trial).encode());
        (result, pipe.output[HELLO_LEN..].to_vec())
    }

    fn assert_refused(input: Vec<u8>, trial: bool, busy: bool, reply: Reply) {
        let mut flash = Flash::default();
        let (result, replies) = run(input, &mut flash, trial, busy);
        assert_eq!(result, Err(Error::Rejected(reply)));
        assert_eq!(replies, [reply as u8]);
        assert_eq!(flash.begun, None, "flash touched");
    }

    #[test]
    fn installs_a_signed_image() {
        let mut flash = Flash::default();
        let (result, replies) = run(
            request(&signer(), NONCE, &image()),
            &mut flash,
            false,
            false,
        );
        assert_eq!(result, Ok(Served::Installed));
        assert_eq!(replies, [0, 0]);
        assert_eq!(flash.begun, Some(1000));
        assert_eq!(flash.written, image());
        assert!(flash.committed);
    }

    #[test]
    fn closing_after_the_hello_is_a_status_request() {
        let (result, replies) = run(Vec::new(), &mut Flash::default(), false, false);
        assert_eq!(result, Ok(Served::Status));
        assert!(replies.is_empty());
    }

    #[test]
    fn refuses_another_key() {
        let other = SigningKey::from_bytes(&[2; KEY_LEN]);
        let input = request(&other, NONCE, &image());
        assert_refused(input, false, false, Reply::BadSignature);
    }

    #[test]
    fn refuses_a_replayed_offer() {
        let input = request(&signer(), [8; NONCE_LEN], &image());
        assert_refused(input, false, false, Reply::BadSignature);
    }

    #[test]
    fn refuses_a_changed_length_or_hash() {
        for at in [4, 8] {
            let mut input = request(&signer(), NONCE, &image());
            input[at] ^= 1;
            assert_refused(input, false, false, Reply::BadSignature);
        }
    }

    #[test]
    fn refuses_sizes_that_do_not_fit() {
        for len in [0, SLOT_SIZE + 1, u32::MAX] {
            let hash = [0; HASH_LEN];
            let signature = signer()
                .sign(&signed_message(&NONCE, len, &hash))
                .to_bytes();
            let offer = Offer {
                len,
                hash,
                signature,
            };
            assert_refused(offer.encode().to_vec(), false, false, Reply::BadSize);
        }
    }

    #[test]
    fn refuses_rubbish() {
        let input = alloc::vec![0x55; OFFER_LEN];
        assert_refused(input, false, false, Reply::BadRequest);
    }

    #[test]
    fn refuses_while_on_trial_or_busy() {
        for (trial, busy) in [(true, false), (false, true)] {
            let input = request(&signer(), NONCE, &image());
            assert_refused(input, trial, busy, Reply::Busy);
        }
    }

    #[test]
    fn a_changed_image_is_not_committed() {
        let mut input = request(&signer(), NONCE, &image());
        *input.last_mut().unwrap() ^= 1;
        let mut flash = Flash::default();
        let (result, replies) = run(input, &mut flash, false, false);
        assert_eq!(result, Err(Error::Rejected(Reply::HashMismatch)));
        assert_eq!(replies, [0, Reply::HashMismatch as u8]);
        assert!(!flash.committed);
    }

    #[test]
    fn a_cut_off_transfer_is_not_committed() {
        for keep in [OFFER_LEN - 1, OFFER_LEN + 500] {
            let mut input = request(&signer(), NONCE, &image());
            input.truncate(keep);
            let mut flash = Flash::default();
            let (result, _) = run(input, &mut flash, false, false);
            assert_eq!(result, Err(Error::Closed));
            assert!(!flash.committed);
        }
    }

    #[test]
    fn a_failed_write_is_reported() {
        let mut flash = Flash {
            fail_write: true,
            ..Flash::default()
        };
        let (result, replies) = run(
            request(&signer(), NONCE, &image()),
            &mut flash,
            false,
            false,
        );
        assert_eq!(result, Err(Error::Flash(())));
        assert_eq!(replies, [0, Reply::Flash as u8]);
        assert!(!flash.committed);
    }

    #[test]
    fn gives_up_when_the_time_is_over() {
        let mut pipe = Pipe {
            input: request(&signer(), NONCE, &image()),
            read: 0,
            output: Vec::new(),
        };
        let mut flash = Flash::default();
        let mut reads = 0;
        let result = serve(
            &mut pipe,
            &mut flash,
            &signer().verifying_key(),
            &hello(false),
            false,
            &mut [0; 64],
            &mut || {
                reads += 1;
                reads < 20
            },
        );
        assert_eq!(result, Err(Error::Timeout));
        assert!(!flash.committed);
    }

    #[test]
    fn messages_round_trip() {
        let hello = hello(true);
        assert_eq!(Hello::decode(&hello.encode()), Some(hello));
        let mut other_version = hello.encode();
        other_version[4] += 1;
        assert_eq!(Hello::decode(&other_version), None);
        for byte in 0..=6 {
            assert_eq!(Reply::decode(byte).map(|r| r as u8), Some(byte));
        }
        assert_eq!(Reply::decode(7), None);
    }

    #[test]
    fn parses_a_key() {
        let hex = "00ff".repeat(16);
        assert_eq!(parse_key(&hex).unwrap()[..2], [0, 0xFF]);
        assert_eq!(parse_key("00"), None);
        assert_eq!(parse_key(&"0g".repeat(32)), None);
        assert_eq!(parse_key(&"é".repeat(32)), None);
    }
}
