// SPDX-License-Identifier: MIT OR Apache-2.0
//! The global heap's DRAM regions, at this board's HIL-proven sizes.
//!
//! The rest of the heap and PSRAM is the chip's, in `esp32_platform::mem`: PSRAM
//! private or split onto the heap, free bytes, DMA-safe buffers, and
//! `init_heap_sized!` for a binary whose sizes fit no [`HeapProfile`].
//!
//! ```ignore
//! use m5stack_core::mem::{self, HeapProfile};
//!
//! // After board init, before the first allocation:
//! mem::init_heap(HeapProfile::Default);
//! ```

/// Heap size profile — selects the HIL-proven per-board DRAM region sizes for a
/// workload. The BSP owns the sizes so every binary gets the validated values;
/// pass the matching profile to [`init_heap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapProfile {
    /// Display / I2C / WiFi-STA workloads: reclaimed-ROM + plain DRAM (+ PSRAM).
    Default,
    /// LVGL UI: the reclaimed-ROM region only (LVGL object/style pool); no PSRAM.
    Lvgl,
    /// WiFi + BLE coexistence: more controller heap (+ PSRAM). Fire27 favours the
    /// reclaimed region; CoreS3 favours plain DRAM.
    Coex,
}

/// Register the global heap's DRAM regions for `profile`. Call once, right
/// after [`crate::board::init`] and before any allocation.
///
/// At most two regions: esp-alloc holds three, and
/// `esp32_platform::mem::psram_split` wants one. A fourth `add_region` panics.
pub fn init_heap(profile: HeapProfile) {
    match profile {
        HeapProfile::Default => {
            esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 50 * 1024);
            esp_alloc::heap_allocator!(size: 64 * 1024);
        }
        HeapProfile::Lvgl => {
            esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 50 * 1024);
        }
        HeapProfile::Coex => {
            #[cfg(feature = "fire27")]
            {
                esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 96 * 1024);
                esp_alloc::heap_allocator!(size: 24 * 1024);
            }
            #[cfg(feature = "cores3")]
            {
                esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 50 * 1024);
                esp_alloc::heap_allocator!(size: 96 * 1024);
            }
        }
    }
}
