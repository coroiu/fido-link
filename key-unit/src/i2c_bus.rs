//! The I2C bus the PMU and the touch controller share, each with its own bound
//! on how long a transfer may take. The HAL's `embedded-hal` implementation
//! waits forever.
//!
//! Both users are on the main thread, one transfer at a time.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation};
use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::i2c::I2cDriver;

#[derive(Clone)]
pub struct Bus {
    driver: Rc<RefCell<I2cDriver<'static>>>,
    timeout: Duration,
}

impl Bus {
    pub fn new(driver: I2cDriver<'static>, timeout: Duration) -> Self {
        Self {
            driver: Rc::new(RefCell::new(driver)),
            timeout,
        }
    }

    /// The same bus with another bound.
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        Self {
            driver: self.driver.clone(),
            timeout,
        }
    }
}

impl ErrorType for Bus {
    type Error = ErrorKind;
}

impl I2c for Bus {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let ticks = TickType::from(self.timeout).ticks();
        let mut driver = self.driver.try_borrow_mut().map_err(|_| ErrorKind::Other)?;
        driver.transaction(address, operations, ticks).map_err(|e| {
            // Not louder: a failing touch controller is polled 50 times a
            // second, and both users report their own errors.
            log::debug!("I2C {address:#04x}: {e}");
            ErrorKind::Other
        })
    }
}
