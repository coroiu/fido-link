//! The parts of the dongle that need no hardware, so they are tested on the PC.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

#[cfg(any(feature = "dev", test))]
pub mod console;
pub mod fido;
pub mod timing;
pub mod vendor;
