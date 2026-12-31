use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::ExitCode;

use dev_push::{carries_key, connect, create_key, hex, load_key, push, wait_for_outcome, Error};
use key_unit_logic::devupdate::PORT;

const USAGE: &str = "usage:
  dev-push keygen              create the signing key, print the public key
  dev-push pubkey              print the public key to build into the firmware
  dev-push status HOST         what is running
  dev-push push HOST IMAGE     install an app image (.bin) and wait for the result
  dev-push logs [PORT]         print the board's UDP logs (default 5555)
HOST may carry a port (default 3232). The key is ~/.config/fido-link/dev-update.key,
or FIDO_LINK_DEV_KEY.";

fn key_path() -> Result<PathBuf, Error> {
    if let Some(path) = std::env::var_os("FIDO_LINK_DEV_KEY") {
        return Ok(path.into());
    }
    let home = std::env::var_os("HOME").ok_or_else(|| Error::Key("HOME is not set".into()))?;
    Ok(PathBuf::from(home).join(".config/fido-link/dev-update.key"))
}

fn with_port(host: &str) -> String {
    if host.contains(':') {
        host.into()
    } else {
        format!("{host}:{PORT}")
    }
}

fn run(args: &[&str]) -> Result<(), Error> {
    match args {
        ["keygen"] => {
            let path = key_path()?;
            let key = create_key(&path)?;
            println!("{}", hex(key.verifying_key().as_bytes()));
            eprintln!("private key written to {}", path.display());
        }
        ["pubkey"] => {
            let key = load_key(&key_path()?)?;
            println!("{}", hex(key.verifying_key().as_bytes()));
        }
        ["status", host] => {
            let (_, hello) = connect(with_port(host))?;
            let trial = if hello.trial { " (on trial)" } else { "" };
            println!("running ota_{}{trial}", hello.slot);
        }
        ["push", host, image] => {
            let key = load_key(&key_path()?)?;
            let image = std::fs::read(image)?;
            if !carries_key(&image, &key) {
                return Err(Error::OtherKey);
            }
            let address = with_port(host);
            let (mut stream, hello) = connect(&address)?;
            println!("sending {} bytes", image.len());
            push(&mut stream, &hello, &key, &image)?;
            drop(stream);
            println!("installed; waiting for the board to reboot and keep it");
            wait_for_outcome(&address, &hello)?;
            println!("new image running and confirmed");
        }
        ["logs"] => logs("5555")?,
        ["logs", port] => logs(port)?,
        _ => return Err(Error::Key(USAGE.into())),
    }
    Ok(())
}

fn logs(port: &str) -> Result<(), Error> {
    let socket = UdpSocket::bind(format!("0.0.0.0:{port}"))?;
    let mut buf = [0; 2048];
    loop {
        let (len, from) = socket.recv_from(&mut buf)?;
        // From the network: no terminal escapes.
        let line: String = String::from_utf8_lossy(&buf[..len])
            .trim_end()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        println!("{} {line}", from.ip());
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
