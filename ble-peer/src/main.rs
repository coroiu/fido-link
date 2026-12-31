//! `ble-peer` stands in for the key unit: `pair` pairs with the dongle over
//! USB, `serve` is the key unit over BLE, `check` talks to the dongle as a
//! computer would.

mod check;
mod local;
mod serve;

use std::process::ExitCode;

use ble_peer::companion::Confirm;
use ble_peer::{Fault, Verification};

use crate::serve::{Link, Options};

const USAGE: &str = "usage:
  ble-peer pair [--no-press]            pair over USB; BOOT on the dongle
  ble-peer serve [--uv [--with-pin] [--uv-blocked] | --no-token [--with-pin]]
                 [--prf] [--rp ID]...
                 [--companion allow|deny|timeout|silent]
                 [--silent | --drop | --late | --stranger | --plaintext]
                                        be the key unit (BLE), with a TEST key
  ble-peer check [no-key | silent | drop | late]
                                        test the dongle (USB HID)";

fn serve_options(args: &[&str]) -> Option<Options> {
    let mut options = Options {
        fault: Fault::None,
        link: Link::Sealed,
        verification: Verification::None,
        companion: Confirm::Allow,
        uv_blocked: false,
        prf: false,
        no_token: false,
        rp_ids: Vec::new(),
    };
    let (mut uv, mut pin, mut modes) = (false, false, 0);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--uv" => uv = true,
            "--with-pin" => pin = true,
            "--uv-blocked" => options.uv_blocked = true,
            "--prf" => options.prf = true,
            "--no-token" => options.no_token = true,
            "--companion" => {
                options.companion = match *args.next()? {
                    "allow" => Confirm::Allow,
                    "deny" => Confirm::Deny,
                    "timeout" => Confirm::TimeOut,
                    "silent" => Confirm::Silent,
                    _ => return None,
                }
            }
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
    // `--no-token` is `uv` by itself.
    uv |= options.no_token;
    // The bridge never answers `UV_BLOCKED`.
    if options.no_token && options.uv_blocked {
        return None;
    }
    options.verification = match (uv, pin) {
        (false, false) => Verification::None,
        (true, false) => Verification::Uv,
        (true, true) => Verification::UvAndPin,
        (false, true) => return None,
    };
    (modes <= 1 && (uv || !options.uv_blocked)).then_some(options)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_takes_the_companion_and_browser_options() {
        let options = serve_options(&["--uv", "--uv-blocked", "--prf", "--companion", "deny"])
            .expect("options");
        assert!(options.uv_blocked && options.prf);
        assert_eq!(options.companion, Confirm::Deny);
        assert!(serve_options(&["--uv-blocked"]).is_none());
        assert!(serve_options(&["--companion"]).is_none());
        assert!(serve_options(&["--companion", "maybe"]).is_none());
    }

    #[test]
    fn serve_takes_the_no_token_profiles() {
        let a = serve_options(&["--no-token"]).expect("profile A");
        assert!(a.no_token);
        assert_eq!(a.verification, Verification::Uv);
        let b = serve_options(&["--no-token", "--with-pin", "--prf"]).expect("profile B");
        assert!(b.no_token && b.prf);
        assert_eq!(b.verification, Verification::UvAndPin);
        assert!(!serve_options(&["--uv"]).expect("profile C").no_token);
        assert!(serve_options(&["--no-token", "--uv-blocked"]).is_none());
    }
}
