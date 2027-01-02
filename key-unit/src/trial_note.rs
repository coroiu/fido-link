//! Why an image on trial failed, kept in NVS: after the rollback its log is
//! gone, unless it reached the network. The next image that has this module
//! prints it; the one rolled back to need not.
//!
//! A hang before [`init`] leaves no note. Holds error codes and memory numbers
//! only, never the network's name or password.

use std::sync::{Mutex, MutexGuard};

use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use log::warn;

use crate::{confirmed, stack, uptime};

const NAMESPACE: &str = "trial";
const KEY: &str = "why";
const LEN: usize = 240;

struct Note {
    nvs: Option<EspDefaultNvs>,
    /// This image is on trial.
    trial: bool,
    /// Left by an earlier boot.
    earlier: Option<String>,
    /// The last failure of this boot.
    last: Option<String>,
}

static NOTE: Mutex<Note> = Mutex::new(Note {
    nvs: None,
    trial: false,
    earlier: None,
    last: None,
});

fn note() -> MutexGuard<'static, Note> {
    NOTE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads what an earlier trial left. `trial` is whether this image is on one.
pub fn init(partition: EspDefaultNvsPartition, trial: bool) {
    let mut note = note();
    note.trial = trial;
    match EspDefaultNvs::new(partition, NAMESPACE, true) {
        Ok(nvs) => {
            let mut buf = [0; LEN + 1];
            match nvs.get_str(KEY, &mut buf) {
                Ok(why) => note.earlier = why.map(str::to_owned),
                Err(e) => warn!("trial note: {e}"),
            }
            note.nvs = Some(nvs);
        }
        Err(e) => warn!("trial note: {e}"),
    }
}

/// Logs the earlier trial's failure.
pub fn report() {
    if let Some(why) = &note().earlier {
        warn!("an earlier image on trial failed: {why}");
    }
}

/// The network has carried [`report`]: an image that is not on trial is done
/// with the note. One on trial drops it when it is [confirmed](clear).
pub fn reported() {
    let mut note = note();
    if !note.trial && note.earlier.take().is_some() {
        remove(&note);
    }
}

/// Keeps `what` if this image is on trial. The same failure again is not
/// written again.
pub fn failed(what: &str) {
    let mut note = note();
    if !note.trial || confirmed() || note.last.as_deref() == Some(what) {
        return;
    }
    note.last = Some(what.to_owned());
    write(&note, what);
}

/// Call before restarting: on trial, that brings the previous image back.
pub fn rolling_back(address: bool, listening: bool) {
    let note = note();
    if !note.trial || confirmed() {
        return;
    }
    let last = note.last.as_deref().unwrap_or("no error seen");
    let what = format!("restart on trial, address {address}, listening {listening}; {last}");
    write(&note, &what);
}

/// The image is kept: what came before no longer matters.
pub fn clear() {
    let mut note = note();
    note.earlier = None;
    remove(&note);
}

fn write(note: &Note, what: &str) {
    let Some(nvs) = &note.nvs else {
        return;
    };
    let mut text = format!(
        "at {} s: {what}; heap {}",
        uptime().as_secs(),
        stack::Heap::now()
    );
    let end = (0..=LEN.min(text.len()))
        .rev()
        .find(|&end| text.is_char_boundary(end));
    text.truncate(end.unwrap_or(0));
    if let Err(e) = nvs.set_str(KEY, &text) {
        warn!("trial note not saved: {e}");
    }
}

fn remove(note: &Note) {
    if let Some(Err(e)) = note.nvs.as_ref().map(|nvs| nvs.remove(KEY)) {
        warn!("trial note not removed: {e}");
    }
}
