//! Random numbers for keys: the pairing, the link's sessions and the PIN
//! protocol.

use bridge_core::link::{Entropy, EntropyUnavailable};
use esp_idf_svc::sys;
use key_unit_logic::yubikey::{self, Bluetooth, EntropySource};

/// The hardware generator. It is only truly random with a radio running or with
/// the SAR ADC source switched on, and the latter must not be done under a
/// running radio.
pub struct Random {
    /// The network task runs.
    pub wifi: bool,
}

/// Every build starts Bluetooth at boot, so anything short of enabled is not a
/// state to make keys in.
fn bluetooth() -> Bluetooth {
    #[cfg(esp_idf_bt_enabled)]
    {
        // SAFETY: no preconditions; reads the controller's state.
        let status = unsafe { sys::esp_bt_controller_get_status() };
        if status == sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_ENABLED {
            Bluetooth::Enabled
        } else {
            Bluetooth::Unready
        }
    }
    #[cfg(not(esp_idf_bt_enabled))]
    Bluetooth::Unused
}

impl Entropy for Random {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        let source = yubikey::entropy_source(self.wifi, bluetooth()).ok_or(EntropyUnavailable)?;
        let enable = source == EntropySource::Adc;
        if enable {
            // SAFETY: no radio is running and nothing here uses the ADC or
            // I2S. Disabled again below, before anything else can start them
            // (radios are only started at boot).
            unsafe { sys::bootloader_random_enable() };
        }
        // SAFETY: fills exactly the given buffer.
        unsafe { sys::esp_fill_random(out.as_mut_ptr().cast(), out.len()) };
        if enable {
            // SAFETY: pairs with the enable above.
            unsafe { sys::bootloader_random_disable() };
        }
        Ok(())
    }
}
