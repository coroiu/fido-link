//! `ble-peer serve` plays the key unit for a dongle built with
//! `plaintext-link`; `ble-peer check` talks to that dongle as a computer would.

mod check;
mod serve;

use std::process::ExitCode;

use ble_peer::Fault;

const USAGE: &str = "usage:
  ble-peer serve [--silent | --drop | --late]
                                        be the key unit (BLE)
  ble-peer check [no-key | silent | drop | late]
                                        test the dongle (USB HID)";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["serve"] => serve::run(Fault::None).await,
        ["serve", "--silent"] => serve::run(Fault::Silent).await,
        ["serve", "--drop"] => serve::run(Fault::Drop).await,
        ["serve", "--late"] => serve::run(Fault::Late).await,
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
