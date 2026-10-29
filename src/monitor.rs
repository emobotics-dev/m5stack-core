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

/// A healthy second's wakeups at [`PROBE_MS`].
#[expect(clippy::cast_possible_truncation, reason = "at most 1000")]
const WAKEUPS_PER_SECOND: u32 = (1000 / PROBE_MS) as u32;

/// Warn about a wake later than this, µs. `conventions/rust-code.md` §20 makes
/// blocking over 1 ms a defect, so this is heading for 1 000; it starts higher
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

static WORST_US: [AtomicU32; KEEP] = [const { AtomicU32::new(0) }; KEEP];
static WORST_WHO: [AtomicU32; KEEP] = [const { AtomicU32::new(0) }; KEEP];
/// Which executor ran the kept poll. A long poll only delays its OWN executor:
/// a thread that blocks inside a poll is off the run queue, holding nothing.
static WORST_EXEC: [AtomicU32; KEEP] = [const { AtomicU32::new(0) }; KEEP];
/// Over-long polls seen this window, whether or not one was kept.
static BLOCKS: AtomicU32 = AtomicU32::new(0);

/// Over-long polls that did not fit in [`WORST_US`].
static SUPPRESSED: AtomicU32 = AtomicU32::new(0);

/// Executors whose polls are timed; ids come from creation order.
#[cfg(feature = "exec-trace")]
const EXECUTORS: usize = 4;

/// When the poll now running on each executor began.
#[cfg(any(feature = "exec-trace", feature = "rtos-trace"))]
/// Set once [`latency_probe`] runs, gating the trace hooks.
///
/// They read the clock, and the executor polls before a board has necessarily
/// started the time driver; arming them from the probe ties them to the point
/// where their output first means anything.
static ARMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "exec-trace")]
/// Executor trace ids seen so far, one per slot of [`POLL_START_US`].
static EXECUTORS_SEEN: [AtomicU32; EXECUTORS] = [const { AtomicU32::new(0) }; EXECUTORS];

#[cfg(feature = "exec-trace")]
static POLL_START_US: [AtomicU32; EXECUTORS] = [const { AtomicU32::new(0) }; EXECUTORS];

/// A 32-bit µs tick. It wraps every ~71 min, and `wrapping_sub` still gives a
/// correct elapsed for anything shorter -- which every poll is.
#[cfg(any(feature = "exec-trace", feature = "rtos-trace"))]
fn tick_us() -> u32 {
    u32::try_from(Instant::now().as_micros() % (1 << 32)).unwrap_or(0)
}

/// Threads whose CPU time is accounted; ids are claimed on first switch-in.
#[cfg(feature = "rtos-trace")]
const THREADS: usize = 8;

/// esp-rtos trace id per slot, and the CPU µs each has used this window.
#[cfg(feature = "rtos-trace")]
static THREAD_ID: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
#[cfg(feature = "rtos-trace")]
static THREAD_US: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];

/// Slot of the thread on the CPU, biased by one so zero means "none".
#[cfg(feature = "rtos-trace")]
static CUR_THREAD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "rtos-trace")]
static CUR_SINCE: AtomicU32 = AtomicU32::new(0);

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
        if us > WARN_US {
            self.over_warn.fetch_add(1, Relaxed);
        }
    }
}

/// Keep the worst few over-long polls of this window, formatting nothing.
///
/// Evicts the smallest kept sample, not the first one smaller: taking the first
/// would drop a kept sample while empty slots remained.
#[cfg(feature = "exec-trace")]
fn record_block(us: u32, who: u32, exec: usize) {
    BLOCKS.fetch_add(1, Relaxed);
    let mut min = 0;
    for (i, kept) in WORST_US.iter().enumerate().skip(1) {
        if kept.load(Relaxed) < WORST_US[min].load(Relaxed) {
            min = i;
        }
    }
    if WORST_US[min].load(Relaxed) >= us {
        SUPPRESSED.fetch_add(1, Relaxed);
        return;
    }
    if WORST_US[min].swap(us, Relaxed) > 0 {
        SUPPRESSED.fetch_add(1, Relaxed);
    }
    WORST_WHO[min].store(who, Relaxed);
    WORST_EXEC[min].store(u32::try_from(exec).unwrap_or(u32::MAX), Relaxed);
}

/// Take the kept violations, worst first, clearing them for the next window.
fn drain_violations() -> [(u32, u32, u32); KEEP] {
    core::array::from_fn(|i| {
        let us = WORST_US[i].swap(0, Relaxed);
        let who = WORST_WHO[i].swap(0, Relaxed);
        (us, who, WORST_EXEC[i].swap(0, Relaxed))
    })
}

/// One reading of both counters. Every field is consumed: reading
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
    /// Wakeups later than [`WARN_US`]. Delay **suffered**: nothing of ours ran.
    pub over_warn: u32,
    pub over_20ms: u32,
    /// Polls longer than [`WARN_US`]. Delay **caused**: ours, and a defect.
    pub blocks: u32,
    /// Of `blocks`, how many did not fit in the kept set.
    pub unlogged: u32,
}

/// Read and reset the lateness counters.
#[must_use]
pub fn latency_report() -> LatencyReport {
    let count = LATENCY.count.swap(0, Relaxed);
    let sum = LATENCY.sum_us.swap(0, Relaxed);
    LatencyReport {
        wakeups: count,
        expected: WAKEUPS_PER_SECOND,
        mean_us: sum.checked_div(count).unwrap_or(0),
        max_us: LATENCY.max_us.swap(0, Relaxed),
        over_warn: LATENCY.over_warn.swap(0, Relaxed),
        over_20ms: LATENCY.over_20ms.swap(0, Relaxed),
        blocks: BLOCKS.swap(0, Relaxed),
        unlogged: SUPPRESSED.swap(0, Relaxed),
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
    #[cfg(any(feature = "exec-trace", feature = "rtos-trace"))]
    ARMED.store(true, Relaxed);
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
    /// Bytes still unused below the main task's stack high-water. The BSP
    /// paints that stack in `board::init` (see `crate::stack`), because
    /// `esp_rtos::stack_usage` reports heap-allocated task stacks only.
    fn main_stack_margin(&self) -> Option<usize> {
        crate::stack::main_stack_margin()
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
        let (late, big) = (l.over_warn, l.over_20ms);
        debug!("late: {woke}/{want} wakeups, mean {mean}us, max {max}us");
        debug!("late: >{WARN_US}us {late}, >20ms {big}");
        // Formatting lives here and not on the measured path, and the line
        // count per second is bounded by KEEP rather than by a timer.
        let (blocks, hidden) = (l.blocks, l.unlogged);
        if blocks > 0 {
            debug!("block: {blocks} polls >{WARN_US}us ({hidden} unrecorded)");
        }
        for (us, who, ex) in drain_violations().into_iter().filter(|(us, ..)| *us > 0) {
            warn!("block: {us}us poll, task {who:#x}, executor {ex}");
        }
        #[cfg(feature = "rtos-trace")]
        for (id, us) in THREAD_ID.iter().zip(THREAD_US.iter()) {
            let (id, us) = (id.load(Relaxed), us.swap(0, Relaxed));
            if us > 0 {
                debug!("cpu: thread {id:#x} {us}us");
            }
        }
        let heap = esp_alloc::HEAP.stats();
        debug!("heap: {heap}");
        crate::mem::sample();
        let hw = crate::mem::internal_high_water();
        debug!("heap: internal high-water {hw} B");
        self.thread_stacks(&mut |base, used, size| {
            let pct = used * 100 / size.max(1);
            debug!("stack: thread {base:#x} {used}/{size} B {pct}%");
        });
        if let Some(margin) = self.main_stack_margin() {
            debug!("stack: main {margin} B margin");
        }
    }
}

/// embassy-executor trace hooks: exact per-poll timing, attributed by task.
/// The probe only samples, so it sees a block only when one overlaps its
/// deadline; these bracket every poll, which a sub-millisecond bar needs.
///
/// The reported holder is the task's `TaskStorage` address, so `nm` on the ELF
/// turns it back into a task name.
#[cfg(feature = "exec-trace")]
mod exec_trace {
    use super::{ARMED, EXECUTORS_SEEN, POLL_START_US, Relaxed, WARN_US, record_block, tick_us};

    /// Map an executor to a slot, claiming a free one the first time it polls.
    ///
    /// The trace ids are *pointers* -- embassy passes `&SyncExecutor as u32` --
    /// so they cannot index anything; a board with more executors than slots
    /// leaves the extra ones untimed rather than aliasing onto another's.
    fn slot(executor_id: u32) -> Option<usize> {
        if !ARMED.load(Relaxed) {
            return None;
        }
        for (i, seen) in EXECUTORS_SEEN.iter().enumerate() {
            match seen.compare_exchange(0, executor_id, Relaxed, Relaxed) {
                Ok(_) => return Some(i),
                Err(other) if other == executor_id => return Some(i),
                Err(_) => {}
            }
        }
        None
    }

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_task_exec_begin(executor_id: u32, _task: u32) {
        if let Some(i) = slot(executor_id) {
            POLL_START_US[i].store(tick_us(), Relaxed);
        }
    }

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_task_exec_end(executor_id: u32, task: u32) {
        let Some(i) = slot(executor_id) else { return };
        let us = tick_us().wrapping_sub(POLL_START_US[i].load(Relaxed));
        if us > WARN_US {
            record_block(us, task, i);
        }
    }

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_poll_start(_executor_id: u32) {}

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_task_new(_executor_id: u32, _task: u32) {}

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_task_end(_executor_id: u32, _task: u32) {}

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_task_ready_begin(_executor_id: u32, _task: u32) {}

    #[unsafe(no_mangle)]
    extern "Rust" fn _embassy_trace_executor_idle(_executor_id: u32) {}
}

/// esp-rtos thread accounting: who actually had the CPU.
///
/// The executor hooks see embassy tasks only, so a holder that is a *thread*
/// reads as unattributed. This closes that gap: every switch-in and switch-out
/// adds the slice to that thread's bucket, and the report names the top ones.
#[cfg(feature = "rtos-trace")]
mod thread_trace {
    use super::{ARMED, AtomicU32, CUR_SINCE, CUR_THREAD, Relaxed, THREAD_ID, THREAD_US, tick_us};

    /// Claim a slot for `id`, or `None` when they are all taken.
    fn slot(id: u32) -> Option<usize> {
        for (i, seen) in THREAD_ID.iter().enumerate() {
            match seen.compare_exchange(0, id, Relaxed, Relaxed) {
                Ok(_) => return Some(i),
                Err(other) if other == id => return Some(i),
                Err(_) => {}
            }
        }
        None
    }

    /// Bank the slice the outgoing thread just ran for.
    fn close(now: u32) {
        let cur = CUR_THREAD.swap(0, Relaxed);
        if cur == 0 {
            return;
        }
        let us = now.wrapping_sub(CUR_SINCE.load(Relaxed));
        THREAD_US[cur - 1].fetch_add(us, Relaxed);
    }

    pub(super) struct Trace;

    impl rtos_trace::RtosTrace for Trace {
        fn task_exec_begin(id: u32) {
            if !ARMED.load(Relaxed) {
                return;
            }
            let now = tick_us();
            close(now);
            if let Some(i) = slot(id) {
                CUR_THREAD.store(i + 1, Relaxed);
                CUR_SINCE.store(now, Relaxed);
            }
        }

        fn task_exec_end() {
            if ARMED.load(Relaxed) {
                close(tick_us());
            }
        }

        fn system_idle() {
            if ARMED.load(Relaxed) {
                close(tick_us());
            }
        }

        fn start() {}
        fn stop() {}
        fn task_new(_id: u32) {}
        fn task_send_info(_id: u32, _info: rtos_trace::TaskInfo) {}
        fn task_new_stackless(_id: u32, _name: &'static str, _priority: u32) {}
        fn task_terminate(_id: u32) {}
        fn task_ready_begin(_id: u32) {}
        fn task_ready_end(_id: u32) {}
        fn isr_enter() {}
        fn isr_exit() {}
        fn isr_exit_to_scheduler() {}
        fn marker(_id: u32) {}
        fn marker_begin(_id: u32) {}
        fn marker_end(_id: u32) {}
        fn name_marker(_id: u32, _name: &'static str) {}
    }

    // Silence the unused-import warning when the array type is only named here.
    const _: Option<AtomicU32> = None;
}

#[cfg(feature = "rtos-trace")]
use thread_trace::Trace;

#[cfg(feature = "rtos-trace")]
rtos_trace::global_trace! { Trace }
