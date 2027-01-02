//! The external PSRAM, which holds nothing secret: only what ESP-IDF's WiFi,
//! lwIP and NimBLE host allocate for themselves (see `sdkconfig.defaults`).
//! NimBLE's buffers carry the sealed link's bytes, except in a `plaintext-link`
//! build. WiFi's may hold the WiFi password, which is in flash unencrypted
//! anyway.
//!
//! Keys, Noise state, PINs and tokens live in Rust's heap, statics and task
//! stacks. The build fails if a setting would let any of those into PSRAM.

use esp_idf_svc::sys;

// With this, `malloc` only ever returns internal memory.
#[cfg(not(esp_idf_spiram_use_caps_alloc))]
compile_error!("CONFIG_SPIRAM_USE_CAPS_ALLOC is required");
#[cfg(esp_idf_spiram_use_malloc)]
compile_error!("CONFIG_SPIRAM_USE_MALLOC would let `malloc` return PSRAM");
#[cfg(esp_idf_spiram_allow_bss_seg_external_memory)]
compile_error!("statics must stay in internal memory");
#[cfg(esp_idf_nvs_allocate_cache_in_spiram)]
compile_error!("NVS holds the pairing keys: its cache must stay internal");
#[cfg(not(esp_idf_mbedtls_internal_mem_alloc))]
compile_error!("mbedTLS must allocate internal memory");

/// Whether PSRAM was found at boot and is in the heap. NimBLE cannot start
/// without it.
pub fn present() -> bool {
    // SAFETY: no preconditions; reads the allocator's heap list.
    unsafe { sys::heap_caps_get_total_size(sys::MALLOC_CAP_SPIRAM) > 0 }
}
