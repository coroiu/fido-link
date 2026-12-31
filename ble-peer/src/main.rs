//! `ble-peer` stands in for the key unit: `pair` pairs with the dongle over
//! USB, `serve` is the key unit over BLE, `check` talks to the dongle as a
//! computer would.

mod check;
mod local;
mod serve;

use std::process::ExitCode;

use ble_peer::{Fault, Verification};

use crate::serve::{Link, Options};

const USAGE: &str = "usage:
  ble-peer pair [--no-press]            pair over USB; BOOT on the dongle
  ble-peer serve [--uv [--with-pin]] [--rp ID]... [--silent | --drop | --late | --stranger | --plaintext]
                                        be the key unit (BLE), with a TEST key
  ble-peer check [no-key | silent | drop | late]
                                        test the dongle (USB HID)";

fn serve_options(args: &[&str]) -> Option<Options> {
    let mut options = Options {
        fault: Fault::None,
        link: Link::Sealed,
        verification: Verification::None,
        rp_ids: Vec::new(),
    };
    let (mut uv, mut pin, mut modes) = (false, false, 0);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--uv" => uv = true,
            "--with-pin" => pin = true,
            "--rp" => options.rp_ids.push((*args.next()?).into()),
            _ => {
                match arg {
                    "--silent" => options.fault = Fault::Silent,
                    "--drop" => options.fault = Fault::Drop,
                    "--late" => options.fault = Fault::Late,
                    "--stranger" => options.link = Link::Stranger,
                    "--plaintext" => options.link = Link::Plaintext,
                    _ => return None,
                }
                modes += 1;
            }
        }
    }
    options.verification = match (uv, pin) {
        (false, false) => Verification::None,
        (true, false) => Verification::Uv,
        (true, true) => Verification::UvAndPin,
        (false, true) => return None,
    };
    (modes <= 1).then_some(options)
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["pair"] => check::pair(true),
        ["pair", "--no-press"] => check::pair(false),
        ["serve", ref rest @ ..] => match serve_options(rest) {
            Some(options) => serve::run(options).await,
            None => Err(USAGE.into()),
        },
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
