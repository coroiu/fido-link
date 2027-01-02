//! Memory numbers, logged for sizing on hardware: stack high-water marks (how
//! many bytes of a task's stack have never been used) and the heaps.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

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

/// What is left of internal memory, which stacks and the radios share, and of
/// PSRAM.
#[derive(Clone, Copy)]
pub struct Heap {
    free: usize,
    largest: usize,
    lowest: usize,
    psram_free: usize,
    psram_total: usize,
}

impl Heap {
    pub fn now() -> Self {
        let caps = sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT;
        // SAFETY: no preconditions; these only read the allocator's counters.
        unsafe {
            Self {
                free: sys::heap_caps_get_free_size(caps),
                largest: sys::heap_caps_get_largest_free_block(caps),
                lowest: sys::heap_caps_get_minimum_free_size(caps),
                psram_free: sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
                psram_total: sys::heap_caps_get_total_size(sys::MALLOC_CAP_SPIRAM),
            }
        }
    }
}

impl std::fmt::Display for Heap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            free,
            largest,
            lowest,
            psram_free,
            psram_total,
        } = self;
        write!(
            f,
            "{free} bytes free, largest block {largest}, lowest so far {lowest}, PSRAM {psram_free} of {psram_total} free"
        )
    }
}

/// The last numbers of each place, to be logged again once the network can
/// carry them.
static HEAPS: Mutex<Vec<(&str, Heap)>> = Mutex::new(Vec::new());

/// Logs and remembers the heaps.
pub fn log_heap(at: &'static str) {
    let heap = Heap::now();
    info!("heap at {at}: {heap}");
    let mut heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    heaps.retain(|(place, _)| *place != at);
    heaps.push((at, heap));
}

/// Logs the remembered numbers again.
pub fn repeat_heaps() {
    let heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    for (at, heap) in heaps.iter() {
        info!("heap was, at {at}: {heap}");
    }
}
