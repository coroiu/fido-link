//! The pairing record in NVS, in two keys of its own namespace. Not encrypted,
//! and no eFuse is touched. NVS commits before [`PairingStore::save`] returns.
//!
//! # Forgetting
//!
//! Removing an NVS key only marks its entries: the bytes, and those of older
//! records, stay in flash. So [`forget`] leaves a mark, removes the keys, and
//! the next boot ([`finish_forget`]) erases the whole NVS partition and writes
//! the settings back, but not the `WiFi` network ([`crate::wifi_store`]). The
//! dongle keeps its record until it is paired again.

use std::sync::{Mutex, MutexGuard};

use bridge_core::link::{PairingRecord, PairingStore};
use bridge_core::pairing::{SlotError, SlotStore, Slots, IMAGE_LEN};
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use esp_idf_svc::sys::{esp, EspError, ESP_ERR_INVALID_STATE};
use log::{info, warn};

use crate::wifi_store;

const NAMESPACE: &str = "pairing";
/// Set while the partition has yet to be erased.
const PURGE: &str = "purge";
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

    fn erase(&mut self, slot: usize) -> Result<(), EspError> {
        let (nvs, key) = self.at(slot)?;
        // Commits; a key that is not there is no error.
        nvs.remove(key).map(|_| ())
    }
}

static PARTITION: Mutex<Option<EspDefaultNvsPartition>> = Mutex::new(None);

static STORE: Mutex<SlotStore<Nvs>> = Mutex::new(SlotStore::new(Nvs(None)));

fn store() -> MutexGuard<'static, SlotStore<Nvs>> {
    // Nothing panics while holding it, and a panic restarts the board.
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call once, before the link starts.
pub fn init(partition: EspDefaultNvsPartition) {
    *PARTITION.lock().unwrap_or_else(|e| e.into_inner()) = Some(partition.clone());
    match EspDefaultNvs::new(partition, NAMESPACE, true) {
        Ok(nvs) => {
            let unfinished = marked(&nvs);
            let mut store = store();
            *store = SlotStore::new(Nvs(Some(nvs)));
            // The erasing failed: the pairing must still not be used.
            if unfinished {
                if let Err(e) = store.forget() {
                    warn!("forgetting the pairing: {e:?}");
                }
            }
        }
        Err(e) => warn!("no storage for the pairing: {e}"),
    }
}

fn marked(nvs: &EspDefaultNvs) -> bool {
    nvs.get_u8(PURGE)
        .map_err(|e| warn!("pairing storage: {e}"))
        .is_ok_and(|mark| mark.is_some())
}

/// Forgets the pairing: from here on nothing loads or saves one. The caller
/// restarts the board, which erases what is left in flash. An error: nothing
/// was forgotten.
pub fn forget() -> Result<(), EspError> {
    let mut store = store();
    // A second handle: the store owns its own.
    let partition = PARTITION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(partition) = partition else {
        return Err(EspError::from_infallible::<ESP_ERR_INVALID_STATE>());
    };
    EspDefaultNvs::new(partition, NAMESPACE, true)?.set_u8(PURGE, 1)?;
    // With the mark set, the next boot completes this whatever happens here.
    if let Err(e) = store.forget() {
        warn!("forgetting the pairing: {e:?}");
    }
    Ok(())
}

/// Erases the NVS partition if a pairing was forgotten, keeping the settings
/// and nothing else: the `WiFi` network goes too.
/// Call before anything else takes the partition. On failure the mark stays,
/// [`init`] still refuses the pairing, and the next boot tries again.
pub fn finish_forget(settings: &str, bytes: &[&str], words: &[&str]) {
    if let Err(e) = purge(settings, bytes, words) {
        warn!("could not erase the forgotten pairing: {e}");
    }
}

fn purge(settings: &str, bytes: &[&str], words: &[&str]) -> Result<(), EspError> {
    let partition = EspDefaultNvsPartition::take()?;
    let pairing = EspDefaultNvs::new(partition.clone(), NAMESPACE, true)?;
    if !marked(&pairing) {
        return Ok(());
    }
    // Gone even if the erase below is cut off.
    for key in KEYS {
        pairing.remove(key)?;
    }
    EspDefaultNvs::new(partition.clone(), wifi_store::NAMESPACE, true)?.remove(wifi_store::KEY)?;
    let kept = EspDefaultNvs::new(partition.clone(), settings, true)?;
    // A setting that cannot be read falls back to its default.
    let bytes: Vec<_> = bytes
        .iter()
        .filter_map(|key| Some((*key, kept.get_u8(key).ok().flatten()?)))
        .collect();
    let words: Vec<_> = words
        .iter()
        .filter_map(|key| Some((*key, kept.get_u16(key).ok().flatten()?)))
        .collect();
    drop((pairing, kept, partition));
    // SAFETY: no preconditions; it deinitializes NVS first. No handle on the
    // partition is left, and nothing else has started that uses it.
    esp!(unsafe { esp_idf_svc::sys::nvs_flash_erase() })?;
    let partition = EspDefaultNvsPartition::take()?;
    let kept = EspDefaultNvs::new(partition, settings, true)?;
    for (key, value) in bytes {
        kept.set_u8(key, value)?;
    }
    for (key, value) in words {
        kept.set_u16(key, value)?;
    }
    info!("forgotten pairing erased from flash");
    Ok(())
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
