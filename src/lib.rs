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
//!   per-board sizes; `heap` feature).
//! - the console's port, for the application's console to take: the Fire27's
//!   UART0 with its pins and baud rate (`board::fire27::CONSOLE_BAUD`), or the
//!   CoreS3's USB-Serial-JTAG.
//! - [`io::input_caps`] — the board's input model (keypad vs pointer), so a UI
//!   installs the matching indev without hardcoding the board.
//!
//! What knows the chip and no board is `esp32_platform`'s: the console, the QIO
//! raise, PSRAM, the second core's executor, the RTC watchdog, AES, and the RMT's
//! 1-Wire and LED strip drivers.
//!
//! Exactly one board feature must be enabled: `fire27` (xtensa-esp32) or
//! `cores3` (xtensa-esp32s3). Radio (`ble`/`wifi`/`wifi-sta`/`coex`) and `heap`
//! are orthogonal opt-ins. See the README for the full feature matrix and usage
//! examples.
// `no_std` except for host tests: only the hardware-free modules build there
// (everything touching the chip is gated on `target_os = "none"` below).
#![cfg_attr(not(test), no_std)]
// `#[embassy_executor::task]` expands to an associated-type `impl Trait`. Only
// `wifi::sta::wifi_task` and the CoreS3's input-limit task need it, so gating on
// their features keeps every other build free of an unused-feature warning.
#![cfg_attr(
    any(feature = "wifi-sta", all(feature = "cores3", target_os = "none")),
    feature(impl_trait_in_assoc_type)
)]
// Link-only: pins esp-rom-sys to the version esp-hal's code actually needs
// (esp-hal still under-constrains it to ~0.1 while calling newer APIs). Referenced
// here so the pin in Cargo.toml survives `cargo package` rather than being
// dropped as an unused dependency.
#[cfg(target_os = "none")]
use esp_rom_sys as _;

#[cfg(target_os = "none")]
#[macro_use]
mod fmt;

#[cfg(target_os = "none")]
pub mod board;
#[cfg(target_os = "none")]
pub mod driver;
pub mod io;
#[cfg(feature = "heap")]
pub mod mem;
// Link-only: `mem`'s `#[ram(reclaimed)]` region needs the esp-idf bootloader
// crate in the graph, though no path here names it.
#[cfg(feature = "heap")]
use esp_bootloader_esp_idf as _;
