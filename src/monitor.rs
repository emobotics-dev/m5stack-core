// SPDX-License-Identifier: GPL-3.0-only
//! What a board reports about its own health: scheduling latency, heap regions
//! and per-thread stack high-water.
//!
//! **Identical in `m5stack-core` and `korvo1-bsp` on purpose.** The two BSPs
//! share concepts and no code, and are meant to re-unite; keeping this file
//! byte-identical means that merge is a deletion rather than a reconciliation.
//! Change it in one, change it in the other, and `cmp` them.
//!
//! The two repos format differently -- `korvo1-bsp` sets `max_width = 120` and
//! `use_small_heuristics = "Max"`, this one takes rustfmt's defaults -- so
//! identity survives only because every construct here is small enough that
//! neither config wants to reflow it. Keep attributes under ~70 characters and
//! macro arguments under ~60; prefer an inline capture and a short local over a
//! long argument list.
//!
//! What a board cannot answer generically is behind [`SystemMonitor`]: only the
//! board knows whether its main-task stack is painted, because `esp_rtos`
//! reports heap-allocated task stacks only -- the main stack is linker-provided
//! and already dirty when the scheduler starts.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use embassy_time::{Duration, Instant, Timer};

/// Probe period. Short enough that one blocked flush shows up, long enough not
/// to be a load in itself.
pub const PROBE_MS: u64 = 10;

/// Warn about a wake later than this, µs. `conventions/rust-code.md` §20 makes
/// >1 ms blocking a defect, so this is heading for 1 000; it starts higher
/// while an instrument is being trusted.
///
/// Overridable at build time: the right bar differs between a bring-up image
/// and a shipping one.
pub const WARN_US: u32 = match option_env!("BSP_LATENCY_WARN_US") {
    Some(s) => match u32::from_str_radix(s, 10) {
        Ok(v) => v,
        Err(_) => panic!("BSP_LATENCY_WARN_US is not a number"),
    },
    None => 5_000,
};

/// Shortest gap between two immediate warnings, µs.
///
/// The immediate line answers "during **what**" -- it lands in the console next
/// to whatever was running. But one stall arrives with company, and a line per
/// late wake turns a pile-up into a flood that costs more latency than it
/// reports. So: the first offender each second is named, the rest are counted.
const WARN_EVERY_US: u32 = 1_000_000;

/// Last immediate warning, as a 32-bit µs tick.
///
/// Truncated because 32-bit targets have no 64-bit atomics; `wrapping_sub`
/// recovers the true gap modulo 2^32 µs (~71 min), far above a one-second
/// limit. Relaxed: a race costs at worst one extra line.
static LAST_WARN_US: AtomicU32 = AtomicU32::new(0);
/// Breaches counted but not printed, so the summary says what was swallowed.
static SUPPRESSED: AtomicU32 = AtomicU32::new(0);
static LATENCY: Latency = Latency::new();

/// Lateness accumulator. Plain relaxed atomics: the probe writes, the summary
/// reads-and-resets, and a sample landing mid-read is counted in the next
/// interval -- which does not matter over a one-second window.
struct Latency {
    count: AtomicU32,
    sum_us: AtomicU32,
    max_us: AtomicU32,
    over_warn: AtomicU32,
    over_20ms: AtomicU32,
}

impl Latency {
    const fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
            sum_us: AtomicU32::new(0),
            max_us: AtomicU32::new(0),
            over_warn: AtomicU32::new(0),
            over_20ms: AtomicU32::new(0),
        }
    }

    fn record(&self, us: u32) {
        self.count.fetch_add(1, Relaxed);
        self.sum_us.fetch_add(us, Relaxed);
        self.max_us.fetch_max(us, Relaxed);
        if us > 20_000 {
            self.over_20ms.fetch_add(1, Relaxed);
        }
        if us <= WARN_US {
            return;
        }
        self.over_warn.fetch_add(1, Relaxed);
        #[expect(clippy::cast_possible_truncation, reason = "see LAST_WARN_US")]
        let now = Instant::now().as_micros() as u32;
        if now.wrapping_sub(LAST_WARN_US.load(Relaxed)) >= WARN_EVERY_US {
            LAST_WARN_US.store(now, Relaxed);
            warn!("latency: {us}us late (>{WARN_US}us)");
        } else {
            SUPPRESSED.fetch_add(1, Relaxed);
        }
    }
}

/// One reading of the lateness counters. Every field is consumed: reading
/// starts a new window, so two readers would each see part of it.
#[derive(Debug, Clone, Copy)]
pub struct LatencyReport {
    /// Wakeups seen. With [`PROBE_MS`] a healthy second is `1000 / PROBE_MS`;
    /// fewer means deadlines were missed, not merely late, and that is the
    /// number to read first.
    pub wakeups: u32,
    pub expected: u32,
    pub mean_us: u32,
    pub max_us: u32,
    pub over_warn: u32,
    /// Of `over_warn`, how many the rate limit did not print.
    pub unlogged: u32,
    pub over_20ms: u32,
}

/// Read and reset the lateness counters.
#[must_use]
pub fn latency_report() -> LatencyReport {
    let count = LATENCY.count.swap(0, Relaxed);
    let sum = LATENCY.sum_us.swap(0, Relaxed);
    LatencyReport {
        wakeups: count,
        expected: (1000 / PROBE_MS) as u32,
        mean_us: sum.checked_div(count).unwrap_or(0),
        max_us: LATENCY.max_us.swap(0, Relaxed),
        over_warn: LATENCY.over_warn.swap(0, Relaxed),
        unlogged: SUPPRESSED.swap(0, Relaxed),
        over_20ms: LATENCY.over_20ms.swap(0, Relaxed),
    }
}

/// Wake on a fixed schedule and record how late it actually ran.
///
/// Deadlines are absolute ([`Timer::at`]): sleeping one period *from wakeup*
/// would absorb the lateness this exists to measure and always report ~0.
///
/// Does no work itself, so every microsecond past the deadline is the scheduler
/// holding it off -- delay we did not ask for, as opposed to compute we did.
/// Wrap it in the application's own `#[embassy_executor::task]`: a BSP has no
/// business forcing the task macro, and with it the nightly feature it needs,
/// on every consumer.
pub async fn latency_probe() -> ! {
    let period = Duration::from_millis(PROBE_MS);
    let mut next = Instant::now() + period;
    loop {
        Timer::at(next).await;
        let now = Instant::now();
        LATENCY.record(u32::try_from((now - next).as_micros()).unwrap_or(u32::MAX));
        next += period;
        // Resync instead of chasing a backlog: otherwise one long stall reports
        // as many small ones.
        if next < now {
            next = now + period;
        }
    }
}

/// The board-specific half of the picture.
pub trait SystemMonitor {
    /// Bytes still unused below the main task's stack high-water, when the
    /// board paints that stack. `None` when it does not.
    ///
    /// Not derivable here: `esp_rtos::stack_usage` reports heap-allocated task
    /// stacks only, and the main stack is linker-provided and already in use
    /// before the scheduler exists.
    fn main_stack_margin(&self) -> Option<usize> {
        None
    }

    /// Per-thread stack high-water as `(base, used_bytes, size_bytes)`.
    ///
    /// Defaults to reporting nothing. `esp_rtos::stack_usage` is an addition in
    /// the `emobotics-dev/esp-hal` fork, absent from the released crate, so a
    /// board built against stock esp-rtos stays silent here instead of failing
    /// to compile. Plain integers rather than the fork's type, for the same
    /// reason.
    fn thread_stacks(&self, _f: &mut dyn FnMut(usize, usize, usize)) {}

    /// Log one full report: latency, heap regions, thread stacks, main stack.
    ///
    /// Provided so both boards print the same shape; override only to add.
    fn report(&self) {
        let l = latency_report();
        let (woke, want, mean, max) = (l.wakeups, l.expected, l.mean_us, l.max_us);
        let (over, hidden, big) = (l.over_warn, l.unlogged, l.over_20ms);
        debug!("latency: {woke}/{want} wakeups, mean {mean}us, max {max}us");
        debug!("latency: >{WARN_US}us {over} ({hidden} unlogged), >20ms {big}");
        let heap = esp_alloc::HEAP.stats();
        debug!("heap: {heap}");
        self.thread_stacks(&mut |base, used, size| {
            let pct = used * 100 / size.max(1);
            debug!("stack: thread {base:#x} {used}/{size} B {pct}%");
        });
        if let Some(margin) = self.main_stack_margin() {
            debug!("stack: main {margin} B margin");
        }
    }
}
