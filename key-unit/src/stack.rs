//! Stack high-water marks, logged for sizing the stacks on hardware: how many
//! bytes of a task's stack have never been used.

use std::sync::atomic::{AtomicU32, Ordering};

use esp_idf_svc::sys;
use log::info;

/// One task's lowest mark so far.
pub struct Watch {
    name: &'static str,
    size: usize,
    lowest: AtomicU32,
}

impl Watch {
    pub const fn new(name: &'static str, size: usize) -> Self {
        Self {
            name,
            size,
            lowest: AtomicU32::new(u32::MAX),
        }
    }

    /// Logs the calling task's mark when it is a new low. Cheap enough for a
    /// loop; must be called on the task that the watch is named after.
    pub fn check(&self) {
        // SAFETY: null stands for the calling task, whose stack stays valid
        // during the call. ESP-IDF counts in bytes.
        let free = unsafe { sys::uxTaskGetStackHighWaterMark(core::ptr::null_mut()) };
        if free < self.lowest.fetch_min(free, Ordering::Relaxed) {
            info!("stack {}: {free} of {} bytes unused", self.name, self.size);
        }
    }
}
