//! Protocol logic shared by the dongle and the key unit.
#![no_std]
#![forbid(unsafe_code)]

pub mod ctap2;
pub mod ctaphid;
pub mod link;
pub mod relay;
pub mod wire;
