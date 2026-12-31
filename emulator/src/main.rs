//! The key unit on the desktop. See the README.

mod png_file;
mod request;
mod script;
mod sim;
mod window;

use std::error::Error;
use std::io::{self, BufRead};
use std::process::ExitCode;
use std::sync::Arc;

use log::{LevelFilter, Log, Metadata, Record};

use crate::script::Script;
use crate::sim::{blank_pixels, Clock, Sim};

const USAGE: &str = "\
usage: emulator [-v] [--double]            open the window
       emulator [-v] run FILE|-            run a script (- is standard input)
       emulator [-v] run -e 'CMD; CMD'     run commands";

struct Stderr;

impl Log for Stderr {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}: {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.first().is_some_and(|a| a == "-v");
    if verbose {
        args.remove(0);
    }
    if log::set_logger(&Stderr).is_ok() {
        log::set_max_level(if verbose {
            LevelFilter::Debug
        } else {
            LevelFilter::Info
        });
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => window::run(false),
        ["--double"] => window::run(true),
        ["run", "-e", commands] => script(commands.split(';').map(|c| Ok(c.to_owned()))),
        ["run", "-"] => script(io::stdin().lock().lines()),
        ["run", path] => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            script(text.lines().map(|l| Ok(l.to_owned())))
        }
        _ => Err(format!("{USAGE}\n\nwindow keys:\n{}", window::KEYS).into()),
    }
}

/// Stops at the first command that fails.
fn script(lines: impl Iterator<Item = io::Result<String>>) -> Result<(), Box<dyn Error>> {
    let mut script = Script::new(Sim::new(Arc::default(), blank_pixels(), Clock::simulated()));
    for (number, line) in (1..).zip(lines) {
        script
            .line(&line?)
            .map_err(|e| format!("command {number}: {e}"))?;
    }
    Ok(())
}
