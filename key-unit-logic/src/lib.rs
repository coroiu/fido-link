//! Hardware-independent logic of the key unit, tested on the PC.
#![no_std]

extern crate alloc;

pub mod activity;
pub mod app;
pub mod approval;
pub mod auto_brightness;
pub mod bar;
pub mod battery;
pub mod ccid;
pub mod companion;
pub mod cst226se;
pub mod demo;
pub mod devmode;
pub mod devupdate;
pub mod diagnostics;
pub mod fido;
pub mod health;
pub mod icons;
pub mod input;
mod key_menu;
pub mod live;
pub mod ltr553;
pub mod menu;
pub mod oath;
pub mod pairing;
pub mod prompt;
pub mod range;
pub mod recent;
pub mod relay;
pub mod scene;
pub mod screen;
pub mod session;
pub mod settings;
pub mod sleep;
pub mod status;
pub mod sy6970;
pub mod ui;
pub mod usb_desc;
pub mod wifi;
pub mod yubikey;
