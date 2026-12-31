//! A [`PairingStore`] that survives a power cut, over anything that can
//! overwrite one of two slots.
//!
//! Each save goes to the slot that does not hold the newest record, so the
//! newest is never touched while its successor is written.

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
}

pub struct SlotStore<S>(S);

impl<S: Slots> SlotStore<S> {
    pub const fn new(slots: S) -> Self {
        Self(slots)
    }

    fn newest(&mut self) -> Result<Option<Found>, S::Error> {
        let mut newest: Option<Found> = None;
        let mut image = Zeroizing::new([0; IMAGE_LEN]);
        for slot in 0..SLOTS {
            self.0.read(slot, &mut image)?;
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
        let newest = self.newest().map_err(SlotError::Slots)?;
        newest.map(|found| found.record).ok_or(SlotError::Empty)
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Self::Error> {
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
        self.0.write(slot, &image).map_err(SlotError::Slots)?;
        let mut back = Zeroizing::new([0; IMAGE_LEN]);
        self.0.read(slot, &mut back).map_err(SlotError::Slots)?;
        if *back != *image {
            return Err(SlotError::Verify);
        }
        Ok(())
    }
}
