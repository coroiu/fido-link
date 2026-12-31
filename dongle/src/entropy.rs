//! Random numbers for keys. The hardware generator is only truly random with an
//! entropy source running, here the radio: `esp-radio` registers it with
//! `esp-hal` while the Bluetooth controller is enabled, and withdraws it when
//! the controller is dropped.

use bridge_core::link::{Entropy, EntropyUnavailable};
use esp_hal::rng::Trng;

pub struct Radio;

impl Entropy for Radio {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        // Not kept: the source cannot be withdrawn while a `Trng` exists.
        let trng = Trng::try_new().map_err(|_| EntropyUnavailable)?;
        trng.read(out);
        Ok(())
    }
}
