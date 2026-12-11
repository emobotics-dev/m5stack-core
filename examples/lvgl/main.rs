// SPDX-License-Identifier: MIT OR Apache-2.0
//! LVGL (oxivgl) interactive UI demo: three focusable buttons navigated by the
//! front-panel input — `PREV`/`NEXT` move focus, `ENTER` clicks — plus a live
//! frame counter. Identical on both boards: Fire27 drives it from the three
//! physical buttons, CoreS3 from the FT6336U touch zones, both through the
//! BSP's unified `ButtonEvent` → an LVGL keypad indev (`common::ui::input`).
//!
//! The per-board bring-up lives in `board::lvgl_bringup`; the flush glue, view,
//! and input adapter live in `common::ui`, so this `main` only wires them. Build
//! with `--features lvgl`.
//!
//! LVGL runs on its own **render thread**, never on an embassy task: oxivgl's
//! `run_app_*` entry points block (they `block_on` the inter-frame wait
//! internally), so awaiting one on a shared executor would park that executor
//! for the life of the program and starve everything else on it — here the
//! input, touch and heap-stats tasks. `main` therefore spawns the thread and
//! parks on `pending()`, which is the shape oxivgl's own harness documents.
//!
//! What still separates this from `lvgl_threads.rs` is the **flush**: that one
//! gives flush its own thread, this one leaves it on a high-priority interrupt
//! executor. Both keep LVGL single-threaded; they differ in where the panel
//! transfer waits. For the pipeline a real application should copy, and the
//! reasoning behind the priority ladder, see `docs/lvgl-render-pipeline.md`
//! and `lvgl_threads.rs`.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "../common/mod.rs"]
mod common;
mod view;

use core::ffi::c_void;

use crate::common::board;
use crate::common::sched;
use crate::common::ui::{self, DisplayDriver, LVGL_BUF_BYTES, SCREEN_H, SCREEN_W};
use crate::view::MenuView;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_hal::interrupt::Priority;
use esp_rtos::embassy::InterruptExecutor;
use oxivgl::display::LvglBuffers;
use oxivgl::flush_pipeline::{SemaphoreFlushSync, set_flush_sync};
use oxivgl::view::run_app_nav_keypad_events;
use static_cell::make_static;

// Panic handler + log/console transport come from the BSP (the panic-handler +
// console-serial features); the app descriptor is the one line the binary keeps.
esp_bootloader_esp_idf::esp_app_desc!();

/// Route an LVGL assertion (a failed `lv_malloc`, a NULL object, a corrupt style)
/// through the Rust `#[panic_handler]` — a loud `[PANIC]` (esp-backtrace + halt,
/// RWDT recovers) instead of LVGL's default `LV_ASSERT_HANDLER while(1);`, which
/// spins the LVGL task forever with no message, no backtrace and no reset (#57).
/// LVGL emits `LV_LOG_ERROR` with the failing expression/file/line immediately
/// before calling this, so the diagnosis lands directly above the panic.
///
/// `lv_conf.h` declares the prototype and points `LV_ASSERT_HANDLER` here. oxivgl
/// 0.5.0 provides no such symbol, so the demo defines its own (name-spaced to
/// avoid the unprefixed `lv_assert_handler` that other consumers export).
#[unsafe(no_mangle)]
pub extern "C" fn demos_lv_assert_handler() {
    panic!("LVGL assertion failed — see the LV_LOG_ERROR line above (expr/file/line)");
}

/// Log internal-DRAM free once at start, then every 10 s with the delta from the
/// first reading (drift). See #49.
#[embassy_executor::task]
async fn heap_stats_task() {
    let base = m5stack_core::mem::internal_free();
    log::info!("[heap] internal free baseline: {} B", base);
    let mut n = 0u32;
    loop {
        Timer::after(Duration::from_secs(10)).await;
        n += 1;
        let now = m5stack_core::mem::internal_free();
        log::info!(
            "[heap] t={}s internal free: {} B (drift {} B)",
            n * 10,
            now,
            now as i32 - base as i32,
        );
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(spawner, board, Lvgl);
    log::info!("Embassy initialized");

    // Bring up the display (DMA bus, no SD) + the input. Fire27 = three buttons.
    // CoreS3 = the FT6336U: the bottom-strip *keys* drive the keypad (BSP
    // `TouchButtons`, multi-tap/long-press) AND on-screen taps drive a POINTER —
    // the one I2C bus resets the panel and is shared by both.
    let (dma_rx, dma_tx) = ui::dma_bufs();
    #[cfg(feature = "fire27")]
    let (dbus, input) = board::lvgl_bringup(board.spi2, board.buttons, dma_rx, dma_tx).await;
    #[cfg(feature = "cores3")]
    let (dbus, i2c) = board::lvgl_bringup(board.spi2, board.i2c0, dma_rx, dma_tx).await;
    // CoreS3: the bottom-strip touch buttons (keypad source), on the same bus.
    #[cfg(feature = "cores3")]
    let input = board::Input::new(i2c);
    let driver = DisplayDriver::new(dbus);
    log::info!("Display initialized");

    // Block the flush wait in the scheduler, not by parking the core. Without
    // this oxivgl warns and falls back to `WaitiFlushSync`, which sits in
    // `waiti 0` for the whole 15-30 ms panel transfer — and that fallback is on
    // its way out. `leak_isr`, not `leak_thread`: the flush below runs on an
    // interrupt executor, so the wait is released from ISR context.
    set_flush_sync(SemaphoreFlushSync::leak_isr());

    // Run the SPI flush on a high-priority interrupt executor (SWI1) so it never
    // blocks the LVGL render loop on the low-priority executor.
    let int_exec = make_static!(InterruptExecutor::new(board.system.sw_int.intr2));
    let hi_spawner = int_exec.start(Priority::min());
    hi_spawner.spawn(ui::flush_task(driver).expect("spawn flush task"));

    // #49 instrumentation: log internal-DRAM free periodically so the
    // LVGL-on-internal-DRAM baseline (and its steady-state drift) can be read off
    // HIL. This is the "before" half of the psram_split A/B; the "after" needs
    // oxivgl `reserve_pool` to move LVGL's heap off internal DRAM.
    spawner.spawn(heap_stats_task().expect("spawn heap stats task"));

    // Both boards: decode the front-panel buttons → LVGL keys (keypad indev).
    // On CoreS3 these are the bottom-strip keys via the BSP button API.
    spawner.spawn(ui::input::input_task(input).expect("spawn input task"));
    // CoreS3 additionally: poll the FT6336U → the on-screen POINTER indev.
    #[cfg(feature = "cores3")]
    spawner.spawn(ui::input::touch_poll_task(i2c).expect("spawn touch poll task"));

    // Put the app executor above the render thread. `#[esp_rtos::main]` starts
    // at priority 0 — the lowest — so without this the UI would outrank the
    // input and touch tasks it exists to serve.
    sched::raise_app_executor();

    // SAFETY: `render_thread` never returns.
    unsafe {
        sched::spawn(
            "ui-render",
            render_thread,
            sched::PRIO_RENDER,
            sched::RENDER_STACK,
            sched::RENDER_CORE,
        )
    };

    // Park, do not run the UI here. The render entry point blocks, so awaiting
    // it on this executor would stop the input, touch and heap-stats tasks
    // spawned above — silently, since the picture would keep updating.
    core::future::pending::<()>().await
}

/// Render-thread entry. Never returns: `Ui::init` and every later LVGL call,
/// `lv_timer_handler` included, happen on this thread and nowhere else.
///
/// An executor with one task, not a bare loop: `run_app_nav_keypad_events` is
/// `async` and awaits both the keypad and the frame pacing, so it needs a
/// waker the embassy executor made. It keeps the combined loop (redraw inline)
/// rather than the `run_events` + idle-hook split, because the flush here is an
/// interrupt executor rather than this thread.
extern "C" fn render_thread(_: *mut c_void) {
    let exec = make_static!(esp_rtos::embassy::Executor::new());
    exec.run(|s| s.spawn(render_task().expect("spawn render")))
}

#[embassy_executor::task]
async fn render_task() -> ! {
    static mut LVGL_BUFS: LvglBuffers<{ LVGL_BUF_BYTES }> = LvglBuffers::new();
    // SAFETY: touched only here, before this thread takes sole ownership of
    // LVGL for the rest of the program.
    let bufs = unsafe { &mut *core::ptr::addr_of_mut!(LVGL_BUFS) };

    // Event-mode keypad render loop (reads the keypad the moment a key is posted,
    // routes the view's focus group to it). On CoreS3 the POINTER indev
    // (registered in `MenuView::create`) is also polled by LVGL during
    // `lv_timer_handler`, so on-screen taps work alongside the bottom keys.
    run_app_nav_keypad_events(
        SCREEN_W.into(),
        SCREEN_H.into(),
        bufs,
        MenuView::default(),
        &ui::input::KEYPAD,
        ui::input::wake,
    )
    .await
}
