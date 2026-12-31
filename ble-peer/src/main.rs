//! `ble-peer` stands in for the key unit: `pair` pairs with the dongle over
//! USB, `serve` is the key unit over BLE, `check` talks to the dongle as a
//! computer would.

mod check;
mod local;
mod serve;

use std::process::ExitCode;

use ble_peer::Fault;

use crate::serve::Link;

const USAGE: &str = "usage:
  ble-peer pair [--no-press]            pair over USB; BOOT on the dongle
  ble-peer serve [--silent | --drop | --late | --stranger | --plaintext]
                                        be the key unit (BLE)
  ble-peer check [no-key | silent | drop | late]
                                        test the dongle (USB HID)";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["pair"] => check::pair(true),
        ["pair", "--no-press"] => check::pair(false),
        ["serve"] => serve::run(Fault::None, Link::Sealed).await,
        ["serve", "--silent"] => serve::run(Fault::Silent, Link::Sealed).await,
        ["serve", "--drop"] => serve::run(Fault::Drop, Link::Sealed).await,
        ["serve", "--late"] => serve::run(Fault::Late, Link::Sealed).await,
        ["serve", "--stranger"] => serve::run(Fault::None, Link::Stranger).await,
        ["serve", "--plaintext"] => serve::run(Fault::None, Link::Plaintext).await,
        ["check"] => check::run(check::Case::Relay),
        ["check", "no-key"] => check::run(check::Case::NoKey),
        ["check", "silent"] => check::run(check::Case::Silent),
        ["check", "drop"] => check::run(check::Case::Drop),
        ["check", "late"] => check::run(check::Case::Late),
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
