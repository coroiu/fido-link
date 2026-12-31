//! The logger. Lines are printed to the console, which works until the USB
//! host takes over the port, and queued for [`crate::dev_net`] to send over
//! UDP while developer mode is on.
//!
//! Only boot state, update progress and USB descriptors are logged; this must
//! not carry report payloads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};

/// Lines kept while WiFi is not up; the oldest are dropped.
const QUEUE_LINES: usize = 64;

static QUEUE: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Until the setting has been read, boot lines are kept in case it is on.
static QUEUEING: AtomicBool = AtomicBool::new(true);

struct Logger;

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("{} {}: {}", record.level(), record.target(), record.args());
        println!("{line}");
        if QUEUEING.load(Ordering::Relaxed) {
            if let Ok(mut queue) = QUEUE.lock() {
                if queue.len() == QUEUE_LINES {
                    queue.pop_front();
                }
                queue.push_back(line);
            }
        }
    }

    fn flush(&self) {}
}

pub fn init_logger() {
    static LOGGER: Logger = Logger;
    // Only fails if a logger is already set, and this is the first call.
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}

/// Stops queueing and drops what is queued: nothing is going to send it.
pub fn discard() {
    QUEUEING.store(false, Ordering::Relaxed);
    if let Ok(mut queue) = QUEUE.lock() {
        queue.clear();
    }
}

/// The oldest queued line.
pub fn take_line() -> Option<String> {
    QUEUE.lock().ok()?.pop_front()
}
