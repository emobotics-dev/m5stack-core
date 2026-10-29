// SPDX-License-Identifier: MIT OR Apache-2.0
//! The main stack's high-water, by paint and scan.
//!
//! **Identical in `m5stack-core` and `korvo1-bsp` on purpose**, as `monitor`
//! is: change it in one, change it in the other, and `cmp` them.
//!
//! `esp_rtos::stack_usage` reports heap-allocated task stacks only; the main
//! stack is linker-provided (`.stack`) and already in use when the scheduler
//! starts, so nothing reports it unless it is painted before it is used. A
//! margin read off `.stack`'s size is not a margin: on these chips the region
//! is the linker's slack, and nothing but a reading separates a comfortable
//! build from one that faults mid-session.

use core::sync::atomic::{AtomicBool, Ordering};

/// The paint. Not zero, so a word a callee zeroed reads as touched; not
/// esp-hal's guard value, so the guard word can never read as paint.
const PAINT: u32 = 0xA5A5_A5A5;

/// Left unpainted at the bottom: esp-hal writes its stack-guard word
/// `ESP_HAL_CONFIG_STACK_GUARD_OFFSET` bytes above `_stack_end` (60 by default)
/// and watches it, and painting over it would disarm that.
const GUARD_RESERVE: usize = 64;

/// Left unpainted below the stack pointer, for the painting loop's own frame.
const BELOW_SP: usize = 256;

/// Whether [`paint_main_stack`] ran, so [`main_stack_margin`] never reports a
/// number read off memory nobody painted.
static PAINTED: AtomicBool = AtomicBool::new(false);

fn bounds() -> (usize, usize) {
    unsafe extern "C" {
        static _stack_start_cpu0: u32;
        static _stack_end_cpu0: u32;
    }
    let bottom = &raw const _stack_end_cpu0 as usize;
    let top = &raw const _stack_start_cpu0 as usize;
    (bottom, top)
}

/// The stack pointer.
fn stack_pointer() -> usize {
    let sp: usize;
    #[cfg(target_arch = "riscv32")]
    // SAFETY: reads a register, touches no memory.
    unsafe {
        core::arch::asm!("mv {0}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
    }
    #[cfg(target_arch = "xtensa")]
    // SAFETY: reads a register, touches no memory.
    unsafe {
        core::arch::asm!("mov {0}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
    }
    sp
}

/// Paint the main stack below the stack pointer.
///
/// The top of the paint is the stack pointer, not a constant, because how deep
/// the boot path already is differs per chip and per entry macro. Nor is it a
/// local's address: inlined into its caller, a local sits wherever that frame
/// puts it — on the ESP32-S31, 2 KiB above `sp` in the embassy main task — and
/// painting up to it overwrote the live frame below. `inline(never)` keeps
/// this frame the deepest live one. Call it before any interrupt is routed
/// (the boards' `init` does, ahead of `esp_hal::init`): the sweep writes below
/// the stack pointer, where an interrupt frame would otherwise land.
#[inline(never)]
pub fn paint_main_stack() {
    let (bottom, top) = bounds();
    let sp = stack_pointer();
    if !(bottom..top).contains(&sp) {
        return;
    }
    let mut addr = (bottom + GUARD_RESERVE + 3) & !3;
    let end = sp.saturating_sub(BELOW_SP);
    while addr < end {
        // SAFETY: a 4-byte-aligned word inside the linker's `.stack`, above the
        // guard word and below the stack pointer, with the margin under it for
        // this loop's own frame; no interrupt is routed yet.
        unsafe { (addr as *mut u32).write_volatile(PAINT) };
        addr += 4;
    }
    PAINTED.store(true, Ordering::Release);
}

/// Bytes between the bottom of the main stack and its deepest use so far, or
/// `None` if it was never painted.
///
/// A high-water mark: it only falls. One limit: a callee that wrote [`PAINT`]
/// itself reads as untouched, which can only overstate the margin by the
/// words that held it.
#[must_use]
pub fn main_stack_margin() -> Option<usize> {
    if !PAINTED.load(Ordering::Acquire) {
        return None;
    }
    let (bottom, top) = bounds();
    let mut addr = (bottom + GUARD_RESERVE + 3) & !3;
    while addr < top {
        // SAFETY: the painted range, read-only.
        if unsafe { (addr as *const u32).read_volatile() } != PAINT {
            break;
        }
        addr += 4;
    }
    Some(addr - bottom)
}

/// The main stack's size: `.stack`, as linked.
#[must_use]
pub fn main_stack_size() -> usize {
    let (bottom, top) = bounds();
    top - bottom
}
