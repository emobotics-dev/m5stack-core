// SPDX-License-Identifier: MIT OR Apache-2.0
//! Per-board logger + heap setup, so the bins read identically. The examples log
//! through esp-println on the board's console port and print their own panic,
//! not through esp32-platform's console: its drain is a task on the main
//! executor, which the probes block.

use m5stack_core::mem;

/// Log through esp-println on the Fire27's UART0, at the board's console rate.
#[cfg(feature = "fire27")]
pub fn init_console(
    uart0: esp_hal::peripherals::UART0<'static>,
    rx: esp_hal::gpio::AnyPin<'static>,
    tx: esp_hal::gpio::AnyPin<'static>,
) {
    use esp_hal::uart::{Config, Uart};
    // esp-println writes UART0's FIFO at whatever rate it runs: set the board's,
    // and keep the port configured for the rest of the run.
    let uart = Uart::new(
        uart0,
        Config::default().with_baudrate(m5stack_core::board::fire27::CONSOLE_BAUD),
    )
    .expect("UART0 takes the console's baud rate")
    .with_rx(rx)
    .with_tx(tx);
    core::mem::forget(uart);
    esp_println::logger::init_logger(log::LevelFilter::Info);
}

/// Log through esp-println on the CoreS3's USB-Serial-JTAG.
#[cfg(feature = "cores3")]
pub fn init_console(_usb: esp_hal::peripherals::USB_DEVICE<'static>) {
    esp_println::logger::init_logger(log::LevelFilter::Info);
}

/// Uptime in ms, which esp-println puts in front of every log line.
#[unsafe(no_mangle)]
fn _esp_println_timestamp() -> u64 {
    esp_hal::time::Instant::now()
        .duration_since_epoch()
        .as_millis()
}

/// Print the panic where the harness looks for it, then stop.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!("[PANIC] {info}");
    loop {
        core::hint::spin_loop();
    }
}

pub use m5stack_core::mem::HeapProfile;
/// Take the peripherals, split them into the board's pin map, and install the
/// heap. The first half of [`boot!`](crate::boot) — the half that needs no
/// macro, kept a function so the ordering is stated once.
///
/// Heap setup itself lives in the BSP: `mem::init_heap(profile)` owns the
/// esp-alloc DRAM regions and the per-board sizes (#35 C1). None of these demos
/// put PSRAM in front of the global allocator — it never touches the plain
/// `Vec`/`String` allocations they actually do (see #41); a bin that wants PSRAM
/// calls `esp32_platform::mem::psram_map` / `psram_split` itself.
pub fn boot_board(profile: HeapProfile) -> crate::common::board::Board {
    let p = crate::common::board::init();
    let board = crate::common::board::Board::split(p);
    mem::init_heap(profile);
    board
}
