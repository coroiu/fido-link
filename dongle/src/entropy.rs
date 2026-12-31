//! Random numbers for keys. The hardware generator is only truly random with a
//! radio (or the SAR ADC source) running; here that is Bluetooth.

use core::sync::atomic::{AtomicBool, Ordering};

use bridge_core::link::{Entropy, EntropyUnavailable};
use esp_hal::rng::Rng;

static RADIO_UP: AtomicBool = AtomicBool::new(false);

/// Call once the Bluetooth controller is enabled. It stays enabled.
pub fn radio_up() {
    RADIO_UP.store(true, Ordering::Release);
}

pub struct Radio;

impl Entropy for Radio {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        if !RADIO_UP.load(Ordering::Acquire) {
            return Err(EntropyUnavailable);
        }
        Rng::new().read(out);
        Ok(())
    }
}
