//! Transport encryption after the handshake.

use noise_protocol::{Cipher as _, U8Array};
use noise_rust_crypto::sensitive::Sensitive;

use super::{suite::Cipher, LinkError, MessageType, COUNTER_LEN, DATA_OVERHEAD, TYPE_LEN};

type Key = Sensitive<[u8; 32]>;

const HEADER_LEN: usize = TYPE_LEN + COUNTER_LEN;

/// Keys and counters of one connection. Cannot be cloned or stored, so a
/// counter is never reused.
pub struct Session {
    send_key: Key,
    recv_key: Key,
    /// Counter of the next message sent.
    send_next: u64,
    /// Lowest counter still accepted.
    recv_next: u64,
}

impl Session {
    pub(super) fn new(send_key: Key, recv_key: Key) -> Self {
        Self {
            send_key,
            recv_key,
            send_next: 0,
            recv_next: 0,
        }
    }

    /// Encrypts `plaintext` into a data message and returns its length,
    /// `plaintext.len() + DATA_OVERHEAD`.
    pub fn seal(&mut self, plaintext: &[u8], out: &mut [u8]) -> Result<usize, LinkError> {
        self.seal_as(MessageType::Data, plaintext, out)
    }

    /// Decrypts a data message and returns the plaintext length. A rejected
    /// message leaves the session usable.
    pub fn open(&mut self, message: &[u8], out: &mut [u8]) -> Result<usize, LinkError> {
        self.open_as(MessageType::Data, message, out)
    }

    pub(super) fn seal_as(
        &mut self,
        kind: MessageType,
        plaintext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, LinkError> {
        let len = plaintext
            .len()
            .checked_add(DATA_OVERHEAD)
            .ok_or(LinkError::BufferTooSmall)?;
        let out = out.get_mut(..len).ok_or(LinkError::BufferTooSmall)?;
        // The last value is reserved by Noise.
        if self.send_next == u64::MAX {
            return Err(LinkError::Exhausted);
        }
        let (header, body) = out.split_at_mut(HEADER_LEN);
        header[0] = kind as u8;
        header[TYPE_LEN..].copy_from_slice(&self.send_next.to_le_bytes());
        // The counter is authenticated as the nonce, the type as data.
        Cipher::encrypt(
            &self.send_key,
            self.send_next,
            &header[..TYPE_LEN],
            plaintext,
            body,
        );
        self.send_next += 1;
        Ok(len)
    }

    pub(super) fn open_as(
        &mut self,
        kind: MessageType,
        message: &[u8],
        out: &mut [u8],
    ) -> Result<usize, LinkError> {
        if message.len() < DATA_OVERHEAD || message[0] != kind as u8 {
            return Err(LinkError::Malformed);
        }
        let (header, body) = message.split_at(HEADER_LEN);
        let mut counter = [0; COUNTER_LEN];
        counter.copy_from_slice(&header[TYPE_LEN..]);
        let counter = u64::from_le_bytes(counter);
        if counter == u64::MAX {
            return Err(LinkError::Malformed);
        }
        if counter < self.recv_next {
            return Err(LinkError::Replay);
        }
        let len = message.len() - DATA_OVERHEAD;
        let out = out.get_mut(..len).ok_or(LinkError::BufferTooSmall)?;
        Cipher::decrypt(&self.recv_key, counter, &header[..TYPE_LEN], body, out)
            .map_err(|()| LinkError::Rejected)?;
        self.recv_next = counter + 1;
        Ok(len)
    }

    /// Splits the two handshake ciphers into a session for one side.
    pub(super) fn from_handshake(noise: &super::suite::Noise, initiator: bool) -> Self {
        let (to_responder, to_initiator) = noise.get_ciphers();
        let key = |c: noise_protocol::CipherState<Cipher>| {
            let (key, _) = c.extract();
            Key::from_slice(key.as_slice())
        };
        let (to_responder, to_initiator) = (key(to_responder), key(to_initiator));
        if initiator {
            Self::new(to_responder, to_initiator)
        } else {
            Self::new(to_initiator, to_responder)
        }
    }
}
