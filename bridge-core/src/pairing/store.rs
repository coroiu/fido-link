//! A [`PairingStore`] that survives a power cut, over anything that can
//! overwrite one of two slots.
//!
//! Each save goes to the slot that does not hold the newest record, so the
//! newest is never touched while its successor is written.
//!
//! [`SlotStore::forget`] erases both.

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::link::{PairingRecord, PairingStore, RECORD_LEN};

pub const SLOTS: usize = 2;
const MAGIC: [u8; 4] = *b"FLP1";
const BODY_LEN: usize = 8 + RECORD_LEN;
const CHECK_LEN: usize = 8;
/// Bytes of one slot: magic, sequence number, record, check. A multiple of 4,
/// for flash.
pub const IMAGE_LEN: usize = (BODY_LEN + CHECK_LEN).next_multiple_of(4);

/// Two places for [`IMAGE_LEN`] bytes each.
pub trait Slots {
    type Error;

    /// Fills `out` with the slot's bytes. A slot never written may hold
    /// anything.
    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), Self::Error>;

    /// Replaces the slot's bytes. Must be durable when it returns. A power cut
    /// during the call may leave the slot holding anything, but must not touch
    /// the other one.
    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), Self::Error>;

    /// Removes what the slot holds. Durable, as [`write`](Self::write). The
    /// default overwrites it with zeros, which erases where `write` replaces
    /// the bytes in place.
    fn erase(&mut self, slot: usize) -> Result<(), Self::Error> {
        self.write(slot, &[0; IMAGE_LEN])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError<E> {
    /// Not paired.
    Empty,
    Slots(E),
    /// What was written is not what reads back.
    Verify,
}

struct Found {
    slot: usize,
    sequence: u32,
    record: PairingRecord,
}

impl<S: Slots + ?Sized> Slots for &mut S {
    type Error = S::Error;

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), Self::Error> {
        (**self).read(slot, out)
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), Self::Error> {
        (**self).write(slot, image)
    }

    fn erase(&mut self, slot: usize) -> Result<(), Self::Error> {
        (**self).erase(slot)
    }
}

pub struct SlotStore<S> {
    slots: S,
    /// [`forget`](Self::forget) has been called.
    forgotten: bool,
}

impl<S: Slots> SlotStore<S> {
    pub const fn new(slots: S) -> Self {
        Self {
            slots,
            forgotten: false,
        }
    }

    /// Erases the pairing. From this call on, also if it fails, this store
    /// loads nothing and saves nothing: a handshake that read the record before
    /// must not write it back. Make a new store to pair again.
    pub fn forget(&mut self) -> Result<(), SlotError<S::Error>> {
        // Unreadable slots are erased too.
        let newest = self.newest().ok().flatten().map_or(0, |found| found.slot);
        self.forgotten = true;
        let mut result = Ok(());
        // The newest last: cut off in between, the pairing is still whole
        // rather than an older one brought back.
        for step in 1..=SLOTS {
            let erased = self.slots.erase((newest + step) % SLOTS);
            result = result.and(erased.map_err(SlotError::Slots));
        }
        result?;
        match self.newest().map_err(SlotError::Slots)? {
            Some(_) => Err(SlotError::Verify),
            None => Ok(()),
        }
    }

    fn newest(&mut self) -> Result<Option<Found>, S::Error> {
        let mut newest: Option<Found> = None;
        let mut image = Zeroizing::new([0; IMAGE_LEN]);
        for slot in 0..SLOTS {
            self.slots.read(slot, &mut image)?;
            let Some((sequence, record)) = parse(&image) else {
                continue;
            };
            if newest.as_ref().is_none_or(|n| sequence > n.sequence) {
                newest = Some(Found {
                    slot,
                    sequence,
                    record,
                });
            }
        }
        Ok(newest)
    }
}

fn check(body: &[u8]) -> [u8; CHECK_LEN] {
    let mut out = [0; CHECK_LEN];
    out.copy_from_slice(&Sha256::digest(body)[..CHECK_LEN]);
    out
}

fn parse(image: &[u8; IMAGE_LEN]) -> Option<(u32, PairingRecord)> {
    let (body, rest) = image.split_at(BODY_LEN);
    if body[..4] != MAGIC || rest[..CHECK_LEN] != check(body) {
        return None;
    }
    let sequence = u32::from_le_bytes(body[4..8].try_into().ok()?);
    Some((sequence, PairingRecord::from_bytes(&body[8..])?))
}

impl<S: Slots> PairingStore for SlotStore<S> {
    type Error = SlotError<S::Error>;

    fn load(&mut self) -> Result<PairingRecord, Self::Error> {
        if self.forgotten {
            return Err(SlotError::Empty);
        }
        let newest = self.newest().map_err(SlotError::Slots)?;
        newest.map(|found| found.record).ok_or(SlotError::Empty)
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Self::Error> {
        if self.forgotten {
            return Err(SlotError::Empty);
        }
        let newest = self.newest().map_err(SlotError::Slots)?;
        let (slot, sequence) = newest.map_or((0, 0), |found| {
            // 2^32 saves are beyond any flash.
            ((found.slot + 1) % SLOTS, found.sequence.saturating_add(1))
        });
        let mut image = Zeroizing::new([0; IMAGE_LEN]);
        image[..4].copy_from_slice(&MAGIC);
        image[4..8].copy_from_slice(&sequence.to_le_bytes());
        image[8..BODY_LEN].copy_from_slice(&*record.to_bytes());
        let check = check(&image[..BODY_LEN]);
        image[BODY_LEN..BODY_LEN + CHECK_LEN].copy_from_slice(&check);
        self.slots.write(slot, &image).map_err(SlotError::Slots)?;
        let mut back = Zeroizing::new([0; IMAGE_LEN]);
        self.slots.read(slot, &mut back).map_err(SlotError::Slots)?;
        if *back != *image {
            return Err(SlotError::Verify);
        }
        Ok(())
    }
}
