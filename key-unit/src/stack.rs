//! Memory numbers, logged for sizing on hardware: stack high-water marks (how
//! many bytes of a task's stack have never been used) and the internal heap.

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

/// Logs what is left of internal memory, which stacks and the radios share.
pub fn log_heap(at: &str) {
    let caps = sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT;
    // SAFETY: no preconditions; these only read the allocator's counters.
    let (free, largest, lowest) = unsafe {
        (
            sys::heap_caps_get_free_size(caps),
            sys::heap_caps_get_largest_free_block(caps),
            sys::heap_caps_get_minimum_free_size(caps),
        )
    };
    info!("heap at {at}: {free} bytes free, largest block {largest}, lowest so far {lowest}");
}
