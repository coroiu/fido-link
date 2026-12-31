//! The pairing record in NVS, in two keys of its own namespace. Not encrypted,
//! and no eFuse is touched. NVS commits before [`PairingStore::save`] returns.

use std::sync::{Mutex, MutexGuard};

use bridge_core::link::{PairingRecord, PairingStore};
use bridge_core::pairing::{SlotError, SlotStore, Slots, IMAGE_LEN};
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use esp_idf_svc::sys::{EspError, ESP_ERR_INVALID_STATE};
use log::warn;

const NAMESPACE: &str = "pairing";
const KEYS: [&str; 2] = ["slot0", "slot1"];

/// `None` until [`init`], or without NVS.
struct Nvs(Option<EspDefaultNvs>);

impl Nvs {
    fn at(&self, slot: usize) -> Result<(&EspDefaultNvs, &'static str), EspError> {
        match (self.0.as_ref(), KEYS.get(slot)) {
            (Some(nvs), Some(key)) => Ok((nvs, key)),
            _ => Err(EspError::from_infallible::<ESP_ERR_INVALID_STATE>()),
        }
    }
}

impl Slots for Nvs {
    type Error = EspError;

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), EspError> {
        let (nvs, key) = self.at(slot)?;
        out.fill(0);
        nvs.get_blob(key, out)?;
        Ok(())
    }

    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), EspError> {
        let (nvs, key) = self.at(slot)?;
        // Erases the key first, which only this slot can lose.
        nvs.set_blob(key, image)
    }
}

static STORE: Mutex<SlotStore<Nvs>> = Mutex::new(SlotStore::new(Nvs(None)));

fn store() -> MutexGuard<'static, SlotStore<Nvs>> {
    // Nothing panics while holding it, and a panic restarts the board.
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call once, before the link starts.
pub fn init(partition: EspDefaultNvsPartition) {
    match EspDefaultNvs::new(partition, NAMESPACE, true) {
        Ok(nvs) => *store() = SlotStore::new(Nvs(Some(nvs))),
        Err(e) => warn!("no storage for the pairing: {e}"),
    }
}

/// A handle on the one stored pairing.
pub struct Stored;

impl PairingStore for Stored {
    type Error = SlotError<EspError>;

    fn load(&mut self) -> Result<PairingRecord, Self::Error> {
        store().load()
    }

    fn save(&mut self, record: &PairingRecord) -> Result<(), Self::Error> {
        store().save(record)
    }
}
