//! The two OTA slots: which one runs, whether it is on trial, and writing the
//! other one.

use esp_idf_svc::ota::{EspOta, EspOtaUpdate};
use esp_idf_svc::sys::{self, esp, EspError};
use key_unit_logic::devupdate::{Image, Target};
use log::{info, warn};

#[derive(Debug, Clone, Copy)]
pub struct Running {
    pub slot: u8,
    /// Received over WiFi and not confirmed yet: a reset brings back the
    /// previous image.
    pub trial: bool,
}

// Plain partition calls: `EspOta::get_running_slot` also parses the version
// string, and fails on a long one.
pub fn running() -> Result<Running, EspError> {
    // SAFETY: returns a pointer into the partition table kept in memory, or null.
    let Some(partition) = (unsafe { sys::esp_ota_get_running_partition().as_ref() }) else {
        return Err(EspError::from_infallible::<{ sys::ESP_ERR_NOT_FOUND }>());
    };
    let mut state: sys::esp_ota_img_states_t = 0;
    // SAFETY: `partition` is valid for the life of the program and `state` for
    // the call.
    let result = unsafe { sys::esp_ota_get_state_partition(partition, &mut state) };
    // No entry: flashed over USB and never marked.
    if result != sys::ESP_ERR_NOT_FOUND {
        esp!(result)?;
    }
    let running = Running {
        slot: u8::from(
            partition.subtype == sys::esp_partition_subtype_t_ESP_PARTITION_SUBTYPE_APP_OTA_1,
        ),
        trial: result == sys::ESP_OK
            && state == sys::esp_ota_img_states_t_ESP_OTA_IMG_PENDING_VERIFY,
    };
    info!("running ota_{}, trial: {}", running.slot, running.trial);
    // SAFETY: as above.
    if let Some(failed) = unsafe { sys::esp_ota_get_last_invalid_partition().as_ref() } {
        warn!("an image was rolled back, at {:#x}", failed.address);
    }
    Ok(running)
}

/// Keeps the running image.
pub fn confirm() -> Result<(), EspError> {
    EspOta::new()?.mark_running_slot_valid()
}

/// Writes the slot that is not running.
pub struct Updater(pub EspOta);

pub struct Writing<'a>(EspOtaUpdate<'a>);

impl Target for Updater {
    type Error = EspError;
    type Image<'a> = Writing<'a>;

    fn begin(&mut self, len: u32) -> Result<Writing<'_>, EspError> {
        info!("update: erasing for {len} bytes");
        self.0
            .initiate_update_with_known_size(len as usize)
            .map(Writing)
    }
}

impl Image for Writing<'_> {
    type Error = EspError;

    fn write(&mut self, data: &[u8]) -> Result<(), EspError> {
        self.0.write(data)
    }

    fn commit(self) -> Result<(), EspError> {
        // Validates the image before making it the boot one.
        self.0.complete()
    }
}
