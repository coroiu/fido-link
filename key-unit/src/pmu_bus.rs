//! I2C bus with a bounded wait. The HAL's `embedded-hal` implementation waits
//! forever.

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation};
use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::i2c::I2cDriver;

const TIMEOUT_MS: u64 = 100;

pub struct PmuBus<'d>(pub I2cDriver<'d>);

impl ErrorType for PmuBus<'_> {
    type Error = ErrorKind;
}

impl I2c for PmuBus<'_> {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let ticks = TickType::new_millis(TIMEOUT_MS).ticks();
        self.0.transaction(address, operations, ticks).map_err(|e| {
            log::warn!("I2C: {e}");
            ErrorKind::Other
        })
    }
}
