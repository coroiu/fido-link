//! Protocol logic shared by the dongle and the key unit.
#![no_std]
#![forbid(unsafe_code)]

pub mod approval;
pub mod companion;
pub mod ctap2;
pub mod ctaphid;
pub mod link;
pub mod pairing;
pub mod relay;
pub mod tunnel;
pub mod wire;
