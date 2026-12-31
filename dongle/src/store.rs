//! The pairing record in flash: two sectors at the start of the `nvs`
//! partition, which this firmware uses for nothing else. Not encrypted, and no
//! eFuse is touched. Flashing the app leaves them in place.

use bridge_core::pairing::{SlotStore, Slots, IMAGE_LEN, SLOTS};
use esp_bootloader_esp_idf::partitions::{
    read_partition_table, DataPartitionSubType, PartitionType, PARTITION_TABLE_MAX_LEN,
};
use esp_hal::flash::{Config, Flash};
use esp_hal::peripherals::FLASH;
use esp_hal::Blocking;

const SECTOR: u32 = 4096;
const WORDS: usize = IMAGE_LEN / 4;

pub type Store = SlotStore<FlashSlots>;

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
pub enum Error {
    Flash(esp_hal::flash::Error),
    /// No flash driver, or no partition to use.
    Unavailable,
}

pub struct FlashSlots {
    flash: Option<Flash<'static, Blocking>>,
    /// Flash address of the first slot's sector.
    base: Option<u32>,
}

pub fn open(flash: FLASH<'static>) -> Store {
    let mut flash = Flash::new(flash, Config::default()).ok();
    let base = flash.as_mut().and_then(nvs_partition);
    if base.is_none() {
        log::error!("no flash for the pairing: pairing will fail");
    }
    SlotStore::new(FlashSlots { flash, base })
}

fn nvs_partition(flash: &mut Flash<'static, Blocking>) -> Option<u32> {
    let mut buffer = [0; PARTITION_TABLE_MAX_LEN];
    let table = read_partition_table(flash, &mut buffer).ok()?;
    let nvs = table
        .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))
        .ok()??;
    (nvs.len() >= SECTOR * SLOTS as u32 && nvs.offset() % SECTOR == 0).then(|| nvs.offset())
}

impl FlashSlots {
    fn sector(&mut self, slot: usize) -> Result<(&mut Flash<'static, Blocking>, u32), Error> {
        let (Some(flash), Some(base), true) = (self.flash.as_mut(), self.base, slot < SLOTS) else {
            return Err(Error::Unavailable);
        };
        Ok((flash, base + slot as u32 * SECTOR))
    }
}

impl Slots for FlashSlots {
    type Error = Error;

    fn read(&mut self, slot: usize, out: &mut [u8; IMAGE_LEN]) -> Result<(), Error> {
        let (flash, at) = self.sector(slot)?;
        let mut words = [0u32; WORDS];
        flash.read(at, &mut words).map_err(Error::Flash)?;
        for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *bytes = word.to_le_bytes();
        }
        words.fill(0);
        Ok(())
    }

    #[allow(unsafe_code)]
    fn write(&mut self, slot: usize, image: &[u8; IMAGE_LEN]) -> Result<(), Error> {
        let (flash, at) = self.sector(slot)?;
        let mut words = [0u32; WORDS];
        for (word, bytes) in words.iter_mut().zip(image.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        // SAFETY: the sector lies in the `nvs` data partition, which is neither
        // code nor mapped data.
        let result = unsafe {
            flash
                .erase(at, at + SECTOR)
                .and_then(|()| flash.write(at, &words))
        };
        words.fill(0);
        result.map_err(Error::Flash)
    }
}
