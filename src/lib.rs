// SPDX-License-Identifier: MIT OR Apache-2.0
//! Board support crate for the **M5Stack Fire27** (ESP32) and **CoreS3**
//! (ESP32-S3).
//!
//! Provides chip-agnostic peripheral drivers ([`driver`]), a shared async I2C
//! bus and reusable `embassy`-based IO task loops ([`io`]), and board bring-up
//! helpers ([`board`]).
//!
//! The crate also owns the board/chip boilerplate a binary would otherwise
//! hand-roll, so a consumer's `main` collapses to a thin entry shell:
//!
//! - [`mem::init_heap`] — the global heap (esp-alloc DRAM regions + HIL-proven
//!   per-board sizes; `heap` feature, implied by `psram`).
//! - [`io::console::install`] — one-call logging over the chip's native
//!   transport (UART0 / USB-Serial-JTAG CDC) + an RTC panic breadcrumb
//!   ([`io::console::take_panic_breadcrumb`]).
//! - the `panic-handler` feature exports the `#[panic_handler]`.
//! - [`board::run_app_core`] — the second-core harness (`multicore` feature).
//! - [`io::input_caps`] — the board's input model (keypad vs pointer), so a UI
//!   installs the matching indev without hardcoding the board.
//!
//! Exactly one board feature must be enabled: `fire27` (xtensa-esp32) or
//! `cores3` (xtensa-esp32s3). Radio (`ble`/`wifi`/`wifi-sta`/`coex`), `heap`/
//! `psram`, `console-serial`, `panic-handler`, and
//! `multicore` are orthogonal opt-ins. See the README for the full feature
//! matrix and usage examples.
// `no_std` except for host tests: only the hardware-free modules build there
// (everything touching the chip is gated on `target_os = "none"` below).
#![cfg_attr(not(test), no_std)]
// `#[embassy_executor::task]` expands to an associated-type `impl Trait`. Only
// the two tasks need it — `console::drain_task` and `wifi::sta::wifi_task` — so
// gating on their features keeps every other build free of an unused-feature
// warning.
#![cfg_attr(
    any(feature = "console-serial", feature = "wifi-sta"),
    feature(impl_trait_in_assoc_type)
)]
// `PsramSafe` (mem::, `psram` feature) is a Send/Sync-style auto trait with a
// negative impl. The item is `#[cfg(psram)]`, but cfg stripping happens after
// parsing, so the syntax is still seen in a psram-free `heap` build — hence the
// gate follows `heap`, the feature that pulls the module in at all.
#![cfg_attr(feature = "heap", feature(auto_traits, negative_impls))]
// `PsramSafe`'s negative impl names `Atomic<T>`. A library feature, so unlike
// the syntax gate above the `psram` cfg suffices.
#![cfg_attr(feature = "psram", feature(generic_atomic))]
// Inline asm is still unstable on Xtensa, and two modules use it: `stack` reads
// the stack pointer on every on-target build, and `board::run_app_core`'s
// APP-core idle loop (`multicore`) uses `waiti`.
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

// Link-only: pins esp-rom-sys to the version esp-hal's code actually needs
// (esp-hal still under-constrains it to ~0.1 while calling newer APIs). Referenced
// here so the pin in Cargo.toml survives `cargo package` rather than being
// dropped as an unused dependency.
#[cfg(target_os = "none")]
use esp_rom_sys as _;

#[cfg(target_os = "none")]
#[macro_use]
mod fmt;

/// Replaces embassy-executor's `Spawner::must_spawn`, dropped in 0.10: panics
/// on pool exhaustion with call-site context. Works for `Spawner` and
/// `SendSpawner`.
#[macro_export]
macro_rules! must_spawn {
    ($spawner:expr, $task:expr) => {
        $spawner.spawn(
            $task.unwrap_or_else(|e| {
                ::core::panic!(concat!("spawn ", stringify!($task), ": {:?}"), e)
            }),
        )
    };
}

#[cfg(target_os = "none")]
pub mod board;
#[cfg(target_os = "none")]
pub mod driver;
pub mod io;
#[cfg(feature = "heap")]
pub mod mem;
/// Board health: scheduling latency, heap regions, thread stacks.
#[cfg(feature = "monitor")]
pub mod monitor;
#[cfg(target_os = "none")]
pub mod stack;
/// Re-exported so `init_heap_sized!` resolves `esp_alloc` and the `#[ram]`
/// attribute at the caller's site, without the caller having to import either
/// or depend on the exact versions this crate pins.
#[cfg(feature = "heap")]
pub use {esp_alloc, esp_hal};
// Link-only: `mem`'s `#[ram(reclaimed)]` region needs the esp-idf bootloader
// crate in the graph, though no path here names it.
#[cfg(feature = "heap")]
use esp_bootloader_esp_idf as _;

/// BSP-provided `#[panic_handler]` (opt in with the `panic-handler` feature).
/// Body is [`io::console::on_panic`]: record the RTC breadcrumb, best-effort
/// drain the ring over the raw transport, then reset (halt under a debugger).
/// A consumer that wants its own panic policy simply leaves the feature off.
#[cfg(feature = "panic-handler")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::io::console::on_panic(info)
}
