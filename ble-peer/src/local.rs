//! This computer standing in for the key unit: random numbers, and the pairing
//! record in two files.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

use bridge_core::link::{Entropy, EntropyUnavailable};
use bridge_core::pairing::{SlotStore, Slots, IMAGE_LEN, SLOTS};

pub struct Urandom;

impl Entropy for Urandom {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(out))
            .map_err(|_| EntropyUnavailable)
    }
}

/// Keys that protect only the test tool's fake authenticator. Still mode 0600.
pub enum Files {
    Dir(PathBuf),
    /// Nothing kept: for a pairing the dongle has never heard of.
    Memory(Box<[[u8; IMAGE_LEN]; SLOTS]>),
}

pub type Store = SlotStore<Files>;

/// `$BLE_PEER_PAIRING`, or `~/.fido-link/ble-peer`.
pub fn dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BLE_PEER_PAIRING") {
        return Ok(dir.into());
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("no HOME"))?;
    Ok(PathBuf::from(home).join(".fido-link/ble-peer"))
}

pub fn open() -> io::Result<Store> {
    Ok(SlotStore::new(Files::Dir(dir()?)))
}

pub fn memory() -> Store {
    SlotStore::new(Files::Memory(Box::new([[0; IMAGE_LEN]; SLOTS])))
}

impl Slots for Files {
    type Error = io::Error;

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> io::Result<()> {
        match self {
            Files::Memory(slots) => *out = slots[slot],
            Files::Dir(dir) => match fs::read(dir.join(format!("slot{slot}"))) {
                Ok(bytes) => {
                    out.fill(0);
                    let len = bytes.len().min(IMAGE_LEN);
                    out[..len].copy_from_slice(&bytes[..len]);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => out.fill(0),
                Err(e) => return Err(e),
            },
        }
        Ok(())
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> io::Result<()> {
        match self {
            Files::Memory(slots) => slots[slot] = *image,
            Files::Dir(dir) => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&*dir)?;
                let new = dir.join("new");
                let mut file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&new)?;
                file.write_all(image)?;
                file.sync_all()?;
                fs::rename(new, dir.join(format!("slot{slot}")))?;
                File::open(&*dir)?.sync_all()?;
            }
        }
        Ok(())
    }
}
