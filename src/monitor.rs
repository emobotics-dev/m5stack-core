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

/// Violations kept for the monitor to format; the probe writes only integers,
/// because `core::fmt` is what a log call costs and running it on the measured
/// path taxes exactly what it reports.
const KEEP: usize = 4;

/// One violation: how late, and who held us if anyone could say.
///
/// `holder == UNATTRIBUTED` is not a gap in the record, it is a finding: no
/// task poll and no thread switch overran, so whatever held the CPU is outside
/// what this can see -- an interrupt handler, a radio blob, a flash stall. That
/// distinction is the difference between "our code blocked" and "something took
/// the core from us", and only the instrument can draw it.
pub const UNATTRIBUTED: u32 = 0;

static WORST_US: [AtomicU32; KEEP] = [const { AtomicU32::new(0) }; KEEP];
static WORST_WHO: [AtomicU32; KEEP] = [const { AtomicU32::new(0) }; KEEP];
/// Violations past [`WARN_US`] that did not fit in [`WORST_US`].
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
        record_violation(us, current_holder());
    }
}

/// Keep the worst few violations of this window, without formatting anything.
///
/// Relaxed throughout: a race loses one sample from a set that already reports
/// how many it dropped, which is cheaper than a lock on this path.
fn record_violation(us: u32, who: u32) {
    for (slot, owner) in WORST_US.iter().zip(WORST_WHO.iter()) {
        if slot.load(Relaxed) < us {
            slot.store(us, Relaxed);
            owner.store(who, Relaxed);
            return;
        }
    }
    SUPPRESSED.fetch_add(1, Relaxed);
}

/// Take the kept violations, worst first, clearing them for the next window.
fn drain_violations() -> [(u32, u32); KEEP] {
    core::array::from_fn(|i| (WORST_US[i].swap(0, Relaxed), WORST_WHO[i].swap(0, Relaxed)))
}

/// Who is running right now, or [`UNATTRIBUTED`].
///
/// Zero until an executor or scheduler trace hook feeds it, which is the honest
/// answer meanwhile: unattributed.
fn current_holder() -> u32 {
    HOLDER.load(Relaxed)
}

/// Set by the executor's or scheduler's trace hooks, when the application
/// enables them. One relaxed store per poll or switch.
pub static HOLDER: AtomicU32 = AtomicU32::new(UNATTRIBUTED);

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
    /// Of `over_warn`, how many did not fit in the kept set.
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
        debug!("latency: >{WARN_US}us {over} ({hidden} unrecorded), >20ms {big}");
        // One line, however many violations: the worst of them, with holders.
        // Formatting lives here and not on the measured path, and the line
        // count per second is bounded by construction rather than by a timer.
        for (us, who) in drain_violations().into_iter().filter(|(us, _)| *us > 0) {
            if who == UNATTRIBUTED {
                warn!("latency: {us}us late, holder unattributed (not a task or thread)");
            } else {
                warn!("latency: {us}us late, holder {who:#x}");
            }
        }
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
