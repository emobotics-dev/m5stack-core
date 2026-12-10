// SPDX-License-Identifier: MIT OR Apache-2.0
//! Async buffered serial console for both targets — byte-level ring buffer
//! with **overwrite-on-full** semantics. The producer (`log!()` / [`send_line`])
//! is O(1) and NEVER blocks the caller: never spins, never awaits, never
//! creates back-pressure. On full, the **oldest** bytes are overwritten so the
//! lines fired *just before* a failure survive (those are the informative ones).
//!
//! A single [`drain_task`] pulls contiguous slices from the ring and writes
//! them via the target's async TX sink (`write_all().await` parks on the
//! TX-done IRQ when the FIFO is full — no busy-spin). Producers signal the
//! drain after every write; the drain awaits the signal when the ring is empty.
//!
//! Per-target seam (hardware): the sink types + [`setup`] (build + split the
//! peripheral) + [`imp::boot_panic_write`]. fire27 = UART0 @ 1 Mbaud; cores3 =
//! USB-Serial-JTAG CDC. `setup` does NOT make the fire27 TX async — `into_async()`
//! binds the IRQ to the *calling* core, so the binary does it from `main` (PRO).
//!
//! Data records (the firmware's `:cat` dump, CSV mirror) go through
//! [`send_record`], whole and of any length up to the ring. Like [`send_line`]
//! and unlike `log!()`, it is **back-pressuring**:
//! it awaits ring space before writing, so a fast read-back self-paces to the TX
//! drain rate. That is lossless only because the log path *sheds* rather than
//! overwrites — reserving space does not protect bytes already queued, and while
//! it did overwrite, a concurrent `log!()` cut dump records in half.

use core::cell::{RefCell, UnsafeCell};
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::signal::Signal;
#[cfg(feature = "console-serial")]
use embedded_io_async::Write as _;
use esp_hal::ram;
use esp_hal::system::Cpu;
use esp_sync::RawMutex;
use esp_sync::raw::RawLock as _;
use heapless::String;

use super::console_line::{self, LINE_CAP};
use super::console_ring::{RING_SIZE, Ring};
#[cfg(feature = "console-serial")]
pub use super::console_tap::Tap;
#[cfg(feature = "console-serial")]
use super::console_tap::TapSlot;

#[cfg(all(feature = "fire27", feature = "console-serial"))]
mod imp {
    use esp_hal::{
        Async, Blocking,
        gpio::AnyPin,
        peripherals::UART0,
        uart::{Config, Uart, UartRx, UartTx},
    };

    /// RX half → `serial_cmd`; TX (blocking) → made async by the binary at
    /// drain-spawn (`into_async` binds the IRQ to the calling = PRO core).
    pub type ConsoleRx<'d> = UartRx<'d, Blocking>;
    pub type ConsoleTx<'d> = UartTx<'d, Blocking>;
    /// The drain task's sink — the TX after the binary's `into_async()`.
    pub type ConsoleTxAsync<'d> = UartTx<'d, Async>;

    /// Build UART0 @ 1 Mbaud and split. Run early (before radio bring-up); HIL-
    /// confirmed safe with the async console (see memory fire27-uart-async-corrected).
    pub fn setup(
        uart: UART0<'static>,
        tx_pin: AnyPin<'static>,
        rx_pin: AnyPin<'static>,
    ) -> (ConsoleRx<'static>, ConsoleTx<'static>) {
        Uart::new(uart, Config::default().with_baudrate(1_000_000))
            .expect("UART0 console init")
            .with_tx(tx_pin)
            .with_rx(rx_pin)
            .split()
    }

    /// The peripheral bundle [`super::install`] needs to bring the console up:
    /// UART0 + its TX/RX pins (Fire27 console is UART0 @ 1 Mbaud).
    pub struct SerialResources {
        pub uart: UART0<'static>,
        pub tx_pin: AnyPin<'static>,
        pub rx_pin: AnyPin<'static>,
    }

    /// Build the console, returning the RX half (for `serial_cmd`) and the async
    /// TX sink the drain task writes. `into_async()` binds the TX-done IRQ to the
    /// calling core, so [`super::install`] must run on the core that owns the
    /// drain task (main / PRO).
    pub fn install_serial(res: SerialResources) -> (ConsoleRx<'static>, ConsoleTxAsync<'static>) {
        let (rx, tx) = setup(res.uart, res.tx_pin, res.rx_pin);
        (rx, tx.into_async())
    }

    // Raw UART0 TX-FIFO writer (panic only). Spins for FIFO room with a
    // bounded budget per byte: the panic message MUST get out — a dropped
    // [PANIC] line turns a clean panic into a silent "wedge" (cost a long
    // stack-overflow hunt on cores3). The bound keeps a dead/unclocked UART
    // from hanging the panic loop forever. Used by `on_panic` to synchronously
    // flush the ring after the async drain is gone (or never started). NEVER
    // call from steady-state code — `log!()` / `send_line` go through the ring.
    const UART0_FIFO_REG: *mut u32 = 0x3FF4_0000 as *mut u32;
    const UART0_STATUS_REG: *const u32 = 0x3FF4_001C as *const u32;
    const TX_FIFO_DEPTH: u32 = 128;
    /// ~a few ms at CPU speed — plenty for one byte at 1 Mbaud.
    const PANIC_SPIN_PER_BYTE: u32 = 1_000_000;

    pub fn boot_panic_write(bytes: &[u8]) {
        for &b in bytes {
            let mut budget = PANIC_SPIN_PER_BYTE;
            while unsafe { (UART0_STATUS_REG.read_volatile() >> 16) & 0xFF } >= TX_FIFO_DEPTH - 2 {
                budget -= 1;
                if budget == 0 {
                    return; // UART dead — give up rather than hang the panic
                }
                core::hint::spin_loop();
            }
            unsafe { UART0_FIFO_REG.write_volatile(b as u32) };
        }
    }
}

#[cfg(all(feature = "cores3", feature = "console-serial"))]
mod imp {
    use esp_hal::{
        Async,
        peripherals::USB_DEVICE,
        usb::usb_serial_jtag::{UsbSerialJtag, UsbSerialJtagRx, UsbSerialJtagTx},
    };

    /// RX half → `serial_cmd` (async poller); TX half → the drain task.
    pub type ConsoleRx<'d> = UsbSerialJtagRx<'d, Async>;
    pub type ConsoleTx<'d> = UsbSerialJtagTx<'d, Async>;
    /// The drain task's sink — the split TX is already async on cores3.
    pub type ConsoleTxAsync<'d> = UsbSerialJtagTx<'d, Async>;

    /// Build the USB-Serial-JTAG console and split. `into_async()` here binds the
    /// IRQ to whatever core calls this — the binary calls it from main.
    pub fn setup(usb: USB_DEVICE<'static>) -> (ConsoleRx<'static>, ConsoleTx<'static>) {
        UsbSerialJtag::new(usb).into_async().split()
    }

    /// The peripheral bundle [`super::install`] needs: just the USB-Serial-JTAG
    /// device (the CoreS3 console is the native CDC port — no probe needed, R7).
    pub struct SerialResources {
        pub usb: USB_DEVICE<'static>,
    }

    /// Build the console, returning the RX half (for `serial_cmd`) and the async
    /// TX sink the drain task writes. The split TX is already async on CoreS3.
    pub fn install_serial(res: SerialResources) -> (ConsoleRx<'static>, ConsoleTxAsync<'static>) {
        setup(res.usb)
    }

    // Raw SERIAL_JTAG EP1 FIFO writer (panic only). Spins for FIFO room with
    // a bounded budget per fill: the panic message MUST get out — the old
    // drop-on-full policy lost the [PANIC] line whenever the ring held more
    // than one 64-byte EP buffer of pre-panic context, turning every panic
    // into a silent "wedge" (cost a long stack-overflow hunt). The bound
    // keeps an unplugged USB host from hanging the panic loop forever.
    const SERIAL_JTAG_FIFO_REG: *mut u32 = 0x6003_8000 as *mut u32;
    const SERIAL_JTAG_CONF_REG: *mut u32 = 0x6003_8004 as *mut u32;
    /// ~tens of ms at CPU speed — the host polls the 64-byte EP every USB
    /// micro-frame, so a live host clears the FIFO well within this.
    const PANIC_SPIN_PER_FILL: u32 = 5_000_000;

    #[inline]
    fn fifo_full() -> bool {
        unsafe { SERIAL_JTAG_CONF_REG.read_volatile() & 0b010 == 0 }
    }

    pub fn boot_panic_write(bytes: &[u8]) {
        for &b in bytes {
            if fifo_full() {
                // Hand the queued bytes to the host, then wait (bounded) for
                // room. No host within the budget → give up, don't hang.
                unsafe { SERIAL_JTAG_CONF_REG.write_volatile(0b001) }; // flush (wr_done)
                let mut budget = PANIC_SPIN_PER_FILL;
                while fifo_full() {
                    budget -= 1;
                    if budget == 0 {
                        return;
                    }
                    core::hint::spin_loop();
                }
            }
            unsafe { SERIAL_JTAG_FIFO_REG.write_volatile(b as u32) };
        }
        unsafe { SERIAL_JTAG_CONF_REG.write_volatile(0b001) }; // flush (wr_done)
    }
}

#[cfg(feature = "console-serial")]
pub use imp::{ConsoleRx, ConsoleTx, ConsoleTxAsync, SerialResources, setup};
#[cfg(feature = "console-serial")]
use imp::{boot_panic_write, install_serial};

/// Serial-free build (R9): the transport is compiled out, so this type is
/// uninhabited and [`Config::serial`] can only ever be `None`.
#[cfg(not(feature = "console-serial"))]
pub enum SerialResources {}

// ---- byte-level ring buffer (target-agnostic) ----

/// The ring + its own lock so any task on any core can write safely. Lock
/// scope is per-op (at most two memcpys + a few indices) — never held across an
/// `.await`, never spans more than one record. Not the global critical
/// section: a console write must not stall the other core's unrelated work.
static RING: BlockingMutex<RawMutex, RefCell<Ring>> = BlockingMutex::new(RefCell::new(Ring::new()));

/// The registered second reader of what the drain writes.
#[cfg(feature = "console-serial")]
static TAP: TapSlot<RawMutex> = TapSlot::new();

/// Registers `tap` to receive everything the drain writes to the transmitter,
/// from the drain's next read on. Bytes the drain wrote before are not replayed.
#[cfg(feature = "console-serial")]
pub fn set_tap(tap: &'static dyn Tap) {
    TAP.set(tap);
}

/// Producer signal — woken after every ring write so the drain can resume
/// when the ring was empty. Idempotent (multiple signals before a wait =
/// one wait wakes); the drain reads everything it can per wakeup.
static DRAIN_SIGNAL: Signal<RawMutex, ()> = Signal::new();

/// Drain → producer signal — raised after every drain read so a *back-pressuring*
/// producer ([`send_line`], the HIL `:cat` dump) can wake and retry once the ring
/// has freed space. The non-blocking hot log path ([`push_line`]) ignores it.
static SPACE_SIGNAL: Signal<RawMutex, ()> = Signal::new();

/// Drain → [`flushed`]: reported each time the drain finds the ring empty,
/// every byte it took before already written.
static EMPTY: super::console_flush::EmptyHandshake<RawMutex> =
    super::console_flush::EmptyHandshake::new();

/// Whether [`install`] spawned a drain, without which [`flushed`] could never return.
static HAS_DRAIN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Wait until everything logged before this call has been written to the port.
///
/// Logging only queues a line; the drain writes it when its executor next runs.
/// A caller that must know its output left the board, such as a boot identity or
/// a synchronous program's report, awaits this. Without a drain it returns at once.
pub async fn flushed() {
    if !HAS_DRAIN.load(Ordering::Acquire) {
        return;
    }
    EMPTY.wait_until_empty(|| DRAIN_SIGNAL.signal(())).await;
}

// ---- per-context line buffers: no line is ever on a caller's stack ----

/// A buffer one context at a time may hold. A logger call reaches every stack
/// on the board, interrupt handlers' included, so a line held there costs each
/// of them [`LINE_CAP`]; these buffers are static instead.
struct Claimed<T> {
    /// Set by the context holding `buf`. Found set: a `Display` that logs, or a
    /// higher interrupt level preempting one that holds it.
    busy: AtomicBool,
    buf: UnsafeCell<T>,
}

// SAFETY: `buf` is only touched by the context that set `busy`.
unsafe impl<T: Send> Sync for Claimed<T> {}

impl<T> Claimed<T> {
    const fn new(buf: T) -> Self {
        Self {
            busy: AtomicBool::new(false),
            buf: UnsafeCell::new(buf),
        }
    }

    /// `f` on the buffer, or `None` if another context holds it.
    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        if self.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: `busy` was clear, so no other context holds the buffer.
        let r = f(unsafe { &mut *self.buf.get() });
        self.busy.store(false, Ordering::Release);
        Some(r)
    }
}

/// One context's line, formatted before it is copied into the ring.
type Slot = Claimed<String<LINE_CAP>>;

/// Thread context and level-1 handlers: one line per core, because a thread
/// masks level 1 while it formats, so neither can take the line from the other.
static LOW: [Slot; Cpu::COUNT] = [const { Slot::new(String::new()) }; Cpu::COUNT];
/// Every higher level, a critical section's included: a level that preempts
/// one formatting here finds the line taken.
static HIGH: [Slot; Cpu::COUNT] = [const { Slot::new(String::new()) }; Cpu::COUNT];

/// Written in place of a line whose context found its buffer taken.
pub const NESTED_MARK: &str = "[CONSOLE-NESTED]\r\n";
static NESTED: AtomicU32 = AtomicU32::new(0);

/// Lines replaced by [`NESTED_MARK`] since boot.
pub fn nested_lines() -> u32 {
    NESTED.load(Ordering::Relaxed)
}

/// `f` on the calling context's line buffer, or `None` if it is taken.
fn with_line<R>(f: impl FnOnce(&mut String<LINE_CAP>) -> R) -> Option<R> {
    let core = Cpu::current() as usize;
    let ps: u32;
    // SAFETY: reads PS, touches no memory.
    unsafe { core::arch::asm!("rsr.ps {0}", out(reg) ps, options(nomem, nostack)) };
    match ps & 0xF {
        0 => {
            let saved: u32;
            // SAFETY: raises the level to 1 and restores PS as it was: no
            // task switch and no level-1 handler while this thread formats.
            unsafe { core::arch::asm!("rsil {0}, 1", out(reg) saved, options(nomem, nostack)) };
            let r = LOW[core].with(f);
            unsafe {
                core::arch::asm!("wsr.ps {0}", "rsync", in(reg) saved, options(nomem, nostack))
            };
            r
        }
        1 => LOW[core].with(f),
        _ => HIGH[core].with(f),
    }
}

/// Format + push a line into the ring, signal the drain. O(1) on the caller
/// side: brief CS for the memcpy + an idempotent signal. **Non-blocking** —
/// on full the oldest bytes are overwritten (protects time-critical producers).
fn push_line(level: &str, args: core::fmt::Arguments<'_>) {
    let now = embassy_time::Instant::now();
    let pushed = with_line(|line| {
        console_line::format_into(line, now.as_secs(), now.as_millis(), level, args);
        RING.lock(|r| r.borrow_mut().write_line(line.as_bytes()));
    });
    if pushed.is_none() {
        NESTED.fetch_add(1, Ordering::Relaxed);
        RING.lock(|r| r.borrow_mut().write_line(NESTED_MARK.as_bytes()));
    }
    DRAIN_SIGNAL.signal(());
}

struct ConsoleLogger;

/// Filter spec supplied by the application at [`init`] — the console is the
/// `log` backend and implements the mechanism, the app owns the policy.
/// `env_logger` syntax: `info,sdspi=debug`; the longest matching
/// `target=level` directive wins, a bare level is the default.
///
/// Held as a raw pointer pair, not behind a mutex: `enabled` runs on EVERY
/// log macro that passes `log`'s own atomic gate, and taking a critical
/// section there to read a `&'static str` would cost more than the filtering.
/// Written once in `init` before any task logs; reads are relaxed and see
/// either null (pre-init, treated as the default) or the final value.
static SPEC_PTR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static SPEC_LEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Level of the spec's bare directive — the common case, answered without
/// touching the spec string at all.
static DEFAULT_LEVEL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(3);
/// Whether any `target=level` directive exists. When none do (production
/// `"info"`), `enabled` is one relaxed load and a compare, as it was before
/// per-module filtering existed.
static HAS_DIRECTIVES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn spec() -> &'static str {
    use core::sync::atomic::Ordering::Relaxed;
    let ptr = SPEC_PTR.load(Relaxed) as *const u8;
    if ptr.is_null() {
        return "info";
    }
    // SAFETY: written once in `init` from a `&'static str`; never mutated.
    unsafe {
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, SPEC_LEN.load(Relaxed)))
    }
}

fn level_from_u8(v: u8) -> log::LevelFilter {
    match v {
        0 => log::LevelFilter::Off,
        1 => log::LevelFilter::Error,
        2 => log::LevelFilter::Warn,
        3 => log::LevelFilter::Info,
        4 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    }
}

fn level_of(s: &str) -> Option<log::LevelFilter> {
    match s.as_bytes() {
        b"off" => Some(log::LevelFilter::Off),
        b"error" => Some(log::LevelFilter::Error),
        b"warn" => Some(log::LevelFilter::Warn),
        b"info" => Some(log::LevelFilter::Info),
        b"debug" => Some(log::LevelFilter::Debug),
        b"trace" => Some(log::LevelFilter::Trace),
        _ => None,
    }
}

fn filter_for(target: &str) -> log::LevelFilter {
    let spec = spec();
    let mut best = log::LevelFilter::Info;
    let mut best_len = 0;
    for directive in spec.split(',') {
        match directive.split_once('=') {
            None => {
                if best_len == 0 {
                    best = level_of(directive.trim()).unwrap_or(log::LevelFilter::Info);
                }
            }
            Some((prefix, level)) => {
                let prefix = prefix.trim();
                if target.starts_with(prefix)
                    && prefix.len() > best_len
                    && let Some(l) = level_of(level.trim())
                {
                    best = l;
                    best_len = prefix.len();
                }
            }
        }
    }
    best
}

impl log::Log for ConsoleLogger {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        use core::sync::atomic::Ordering::Relaxed;
        // Fast path, and the only one production takes: anything at or above
        // the default level passes without looking at the spec.
        if meta.level() <= level_from_u8(DEFAULT_LEVEL.load(Relaxed)) {
            return true;
        }
        // Below the default, and no per-target directive can raise it.
        if !HAS_DIRECTIVES.load(Relaxed) {
            return false;
        }
        meta.level() <= filter_for(meta.target())
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        // Format level as a string so the column width matches the prior layout
        // exactly (existing log scrapers depend on it).
        let lvl = match record.level() {
            log::Level::Error => "ERROR",
            log::Level::Warn => "WARN ",
            log::Level::Info => "INFO ",
            log::Level::Debug => "DEBUG",
            log::Level::Trace => "TRACE",
        };
        push_line(lvl, *record.args());
    }

    fn flush(&self) {}
}

static LOGGER: ConsoleLogger = ConsoleLogger;

/// Register the console as the global `log` backend. Call once, early. The
/// ring is statically initialised, so producers can write immediately —
/// pre-[`drain_task`] writes simply accumulate in the ring and are flushed
/// once the drain runs.
/// `spec` is an `env_logger`-style filter (`info,sdspi=debug`), typically the
/// app's `ESP_LOG` read at the APP's compile time — the console previously
/// hardcoded Info here, which silently discarded every `module=debug`
/// directive from the day esp-println (whose logger parsed `ESP_LOG`) was
/// dropped.
pub fn init(spec: &'static str) {
    use core::sync::atomic::Ordering::Relaxed;
    SPEC_LEN.store(spec.len(), Relaxed);
    SPEC_PTR.store(spec.as_ptr() as usize, Relaxed);
    let mut default = log::LevelFilter::Info;
    let mut directives = false;
    for directive in spec.split(',') {
        match directive.split_once('=') {
            None => default = level_of(directive.trim()).unwrap_or(default),
            Some(_) => directives = true,
        }
    }
    DEFAULT_LEVEL.store(default as u8, Relaxed);
    HAS_DIRECTIVES.store(directives, Relaxed);
    // Global gate = the most verbose level any directive asks for; per-target
    // narrowing happens in `enabled`.
    let mut max = log::LevelFilter::Info;
    for directive in spec.split(',') {
        let level = directive
            .split_once('=')
            .map(|(_, l)| l)
            .unwrap_or(directive);
        if let Some(l) = level_of(level.trim())
            && l > max
        {
            max = l;
        }
    }
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(max);
    // Liveness self-test: one debug!-level line, enabled by a directive in the
    // HIL builds' filter spec. The debug channel was once dead for 11 weeks
    // with nothing anywhere failing; the harness asserts this marker at boot,
    // so a dead filter now fails every HIL run instead of no test ever.
    log::debug!("{} spec={}", markers::DBG_SELFTEST, spec);
}

/// Stable, greppable log markers that the HIL `detect_crash` contract keys on.
/// Treat these as part of the public contract — do not reword without updating
/// the test harness.
pub mod markers {
    /// Emitted by [`super::on_panic`] before halt.
    pub const PANIC: &str = "[PANIC]";
    /// Emitted at `debug!` level by [`super::init`] — proves the level filter
    /// passes debug when a directive asks for it. HIL asserts it at boot.
    pub const DBG_SELFTEST: &str = "[dbg-selftest]";
    /// Prefix of the drain's ring-overrun marker (` <n>B]` follows).
    pub const CONSOLE_DROP: &str = "[CONSOLE-DROP";
    /// Prefix of the drain's shed-line marker (` <n>B]` follows). Distinct from
    /// [`CONSOLE_DROP`] on purpose: a shed line is bounded, intended loss, while
    /// an overwrite means a queued record was cut. A gate should treat them
    /// differently, and one literal for both makes that impossible.
    ///
    /// The split exists because the alternative was tried: the counter was kept
    /// shared so downstream greps would not break, and that stability is exactly
    /// what moved the meaning of `[CONSOLE-DROP` underneath a consumer's gate
    /// without changing a byte of the string it matched. Stability of a name is
    /// not stability of a contract — when what a marker asserts changes, the
    /// marker has to change with it.
    pub const CONSOLE_SHED: &str = "[CONSOLE-SHED";
    /// Ends a log line cut at the line buffer (see [`super::console_line`]).
    /// The kept part is real; what followed it is gone.
    pub const CONSOLE_TRUNC: &str = "[CONSOLE-TRUNC]";
    /// Logged once at boot when a previous-run panic breadcrumb is read back.
    pub const PREV_PANIC: &str = "[bc] previous panic";
    /// Logged once at boot by [`super::install`] (the `app-desc` feature) —
    /// project name, version (or the `identity`-enforced git mark), and an
    /// `app_elf_sha256` prefix.
    pub const IDENTITY: &str = "identity:";
}

/// Console install configuration. `serial: None` is the production backstop —
/// the log backend is registered (so `log!` is a cheap no-op into the ring) but
/// no transport is brought up and no drain task runs, leaving zero serial
/// surface. `Some(_)` brings up the chip's native transport (UART0 on Fire27,
/// USB-Serial-JTAG CDC on CoreS3) and spawns the drain.
pub struct Config {
    /// The chip's serial peripheral bundle, or `None` for a serial-free build.
    pub serial: Option<SerialResources>,
    /// `env_logger`-style filter spec (`info,module=debug`) — the app's
    /// policy, typically its `ESP_LOG` read at the app's compile time.
    pub filter: &'static str,
}

/// What [`install`] hands back: the console RX half, when a transport was
/// brought up, to be handed to `serial_cmd` (bidirectional on one port, R7).
/// In a serial-free build (`console-serial` off, R9) it carries no transport.
pub struct Console {
    /// `Some` iff `Config::serial` was `Some`. Hand to the serial-command reader.
    #[cfg(feature = "console-serial")]
    pub rx: Option<ConsoleRx<'static>>,
}

/// One-call console bring-up: register the `log` backend with `cfg.filter` and,
/// when `cfg.serial` is `Some`, build the chip's transport + spawn the single
/// [`drain_task`]. Replaces the hand-wired `init()` + `setup()` + drain-spawn
/// sequence in every binary. Call once from main (the core that owns the drain;
/// Fire27's TX `into_async()` binds the IRQ to the calling core).
///
/// Returns a [`Console`] whose `rx` (when present) goes to the serial-command
/// reader so log TX and command RX share the one port (R7).
pub fn install(spawner: embassy_executor::Spawner, cfg: Config) -> Console {
    init(cfg.filter);
    let console = {
        #[cfg(feature = "console-serial")]
        {
            let rx = cfg.serial.map(|res| {
                let (rx, tx) = install_serial(res);
                crate::must_spawn!(spawner, drain_task(tx));
                HAS_DRAIN.store(true, Ordering::Release);
                rx
            });
            Console { rx }
        }
        // R9 serial-free: backend registered above; no transport, no drain task.
        #[cfg(not(feature = "console-serial"))]
        {
            let _ = &spawner;
            // SerialResources is uninhabited here.
            if let Some(res) = cfg.serial {
                match res {}
            }
            Console {}
        }
    };
    // As early as possible: the first BSP-emitted log line, right after the
    // backend (and transport, if any) are up. See markers::IDENTITY.
    #[cfg(feature = "app-desc")]
    crate::log_boot_identity();
    console
}

/// Compatibility no-op. The prior design switched producers from a blocking
/// writer to an async queue here; with the ring buffer the producer path is
/// the same in every phase (boot and steady-state both write to the ring),
/// so there's nothing to switch. Kept so binaries don't have to change in
/// this commit — can be removed once both binaries stop calling it.
pub fn enable_async() {}

/// Back-pressuring line sink — the **R10 injection point**. A control crate must
/// not depend on this BSP directly; instead it defines its own `LineSink`-style
/// trait and the *binary* injects a ~5-line newtype whose `send_line` forwards
/// here (the trait stays consumer-side, so neither BSP nor control crate depends
/// on the other). This is also the bulk-dump path for the HIL `:cat` CSV.
///
/// Bulk-dump emit (HIL `:cat` CSV read-back) — **back-pressuring**. AWAITS
/// until the ring has room for the whole line before writing, then signals the
/// drain, so a fast `:cat` dump self-paces to the TX drain rate instead of
/// overflowing the ~4 KB ring. Safe because the dump runs on a non-time-critical
/// task and can tolerate await latency; the `log!()` path does NOT use this.
///
/// Lossless against concurrent logging, but only because [`Ring::write_line`]
/// sheds a line that does not fit rather than overwriting the oldest. Reserving
/// space is not on its own enough: the reservation covers the moment of writing,
/// and these bytes are then the *oldest* in the ring, so an overwriting producer
/// destroys them first. That cut `:cat` lines in half on fire27, where 1 Mbaud
/// UART0 drains slower than the hot path fills. A panic still overwrites, by
/// design.
pub async fn send_line(args: core::fmt::Arguments<'_>) {
    let now = embassy_time::Instant::now();
    loop {
        // Formatted afresh on each try, so no line waits in this future. Only a
        // WHOLE line is written — a partial write would still overwrite-on-full
        // and corrupt the dump. LINE_CAP < RING_SIZE, so it always fits once
        // the drain has caught up.
        let wrote = with_line(|line| {
            console_line::format_into(line, now.as_secs(), now.as_millis(), "INFO ", args);
            RING.lock(|r| {
                let mut r = r.borrow_mut();
                let fits = r.free() >= line.len();
                if fits {
                    r.write(line.as_bytes());
                }
                fits
            })
        });
        match wrote {
            Some(true) => {
                DRAIN_SIGNAL.signal(());
                return;
            }
            // A task cannot preempt itself, so only a re-entrant `Display`
            // finds the line taken; the line is lost, and says so.
            None => {
                NESTED.fetch_add(1, Ordering::Relaxed);
                RING.lock(|r| r.borrow_mut().write_line(NESTED_MARK.as_bytes()));
                DRAIN_SIGNAL.signal(());
                return;
            }
            Some(false) => {}
        }
        // Ring full — wait for the drain to free space, then retry. (No lost
        // wakeup: SPACE_SIGNAL latches, so a signal between the check above and
        // this wait still wakes us.)
        SPACE_SIGNAL.wait().await;
    }
}

/// Why [`send_record`] refused a record. Nothing was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// Header + text + CRLF exceed the ring, so it could never fit whole.
    TooLong(usize),
    /// The text holds a CR or LF and would read as several lines.
    LineBreak,
}

/// One whole line of any length up to the ring, back-pressured like
/// [`send_line`]: for data records (CSV rows, file dumps) that must arrive
/// complete. No line buffer — header, `text` and CRLF go into the ring in one
/// critical section once there is room for all of it, so no other line can
/// land inside the record and nothing is truncated.
pub async fn send_record(text: &str) -> Result<(), RecordError> {
    if text.bytes().any(|b| b == b'\r' || b == b'\n') {
        return Err(RecordError::LineBreak);
    }
    let now = embassy_time::Instant::now();
    // The header is rebuilt for each try, so no copy of it waits in this future.
    let head = || console_line::header(now.as_secs(), now.as_millis(), "INFO ");
    let len = head().len() + text.len() + 2;
    if len > RING_SIZE {
        return Err(RecordError::TooLong(len));
    }
    loop {
        let wrote = {
            let head = head();
            RING.lock(|r| {
                let mut r = r.borrow_mut();
                if r.free() >= len {
                    r.write(head.as_bytes());
                    r.write(text.as_bytes());
                    r.write(b"\r\n");
                    true
                } else {
                    false
                }
            })
        };
        if wrote {
            DRAIN_SIGNAL.signal(());
            return Ok(());
        }
        // As in `send_line`: SPACE_SIGNAL latches, so no lost wakeup.
        SPACE_SIGNAL.wait().await;
    }
}

/// A write the port's reader has not taken for this long: nobody reads it.
#[cfg(feature = "console-serial")]
const UNREAD_AFTER: embassy_time::Duration = embassy_time::Duration::from_millis(100);
/// While nobody reads the port, how long a write tries it again.
#[cfg(feature = "console-serial")]
const UNREAD_PROBE: embassy_time::Duration = embassy_time::Duration::from_millis(1);

/// The single console writer: pulls contiguous slices from the ring and
/// writes them via the target's async TX sink. `write_all().await` parks on
/// the TX-done IRQ when the FIFO is full — no spin, no interrupts-off, no
/// cross-core contention — for at most [`UNREAD_AFTER`]: a USB port nobody
/// reads never empties its FIFO, and the tap must not wait for one. When the ring is empty, awaits [`DRAIN_SIGNAL`]
/// (woken by every producer write). Spawn once from the binary's main
/// (fire27: pass `tx.into_async()`; cores3: the split TX is already async).
#[cfg(feature = "console-serial")]
#[embassy_executor::task]
pub async fn drain_task(mut tx: ConsoleTxAsync<'static>) {
    // Per-iteration scratch. 256 B on the task stack is fine; the loop runs
    // again immediately to drain whatever didn't fit.
    let mut scratch = [0u8; 256];
    // Overflow-marker rate-limit state (see below).
    let mut drop_accum: u32 = 0;
    let mut shed_accum: u32 = 0;
    // Markers bypass the ring so they cannot themselves be overwritten, but that
    // put them at an arbitrary CHUNK boundary — which splices them through a
    // record that spans two chunks. Every byte survives, yet a reader sees a
    // truncated line and an orphan tail. Emit only when TX is at a line start.
    let mut at_line_start = true;
    let mut last_drop_report = embassy_time::Instant::now();
    // Bytes the port was not read for: written to the tap, not to the port.
    let mut unread: u32 = 0;
    loop {
        // In one lock: a shed gap the reader has reached, the next slice (which
        // stops at the following gap), and any overwrite count.
        let (n, dropped, shed) = RING.lock(|r| {
            let mut r = r.borrow_mut();
            let shed = r.take_shed();
            let n = r.read_and_consume(&mut scratch);
            (n, r.take_dropped(), shed)
        });
        drop_accum = drop_accum.saturating_add(dropped);
        shed_accum = shed_accum.saturating_add(shed);
        // Surface a ring overrun as a LOUD, greppable marker so dropped bytes
        // never masquerade as a clean gap (the silent loss that made
        // `log_interval`'s read-back fail; host can grep `[CONSOLE-DROP`).
        //
        // RATE-LIMITED + coalesced: the marker is written by the drain straight
        // to TX (bypassing the ring, so it costs no ring space and can't itself
        // be overwritten), but it still shares TX bandwidth + drain time with
        // the data it's preserving. Emitting it every 256-B chunk under a
        // sustained log storm would steal drain throughput and AMPLIFY the
        // overrun (more drops → more markers → slower drain). So emit at most
        // ~4×/s with the accumulated byte count, plus an immediate flush the
        // moment the ring drains (episode end). Never blocks/back-pressures
        // producers — it only delays the drain slightly, now bounded.
        if drop_accum > 0 && at_line_start {
            let now = embassy_time::Instant::now();
            if n == 0 || (now - last_drop_report).as_millis() >= 250 {
                let mut mark: String<48> = String::new();
                let _ = write!(mark, "\r\n[CONSOLE-DROP {}B]\r\n", drop_accum);
                TAP.feed(mark.as_bytes());
                let _ = tx.write_all(mark.as_bytes()).await;
                drop_accum = 0;
                last_drop_report = now;
            }
        }
        // Shed lines get their OWN literal: bounded, intended loss, not an
        // overwrite. Not rate-limited: the ring hands it over at the gap, one per
        // shed episode, and delaying it would print it past the loss it marks.
        if shed_accum > 0 && at_line_start {
            let mut mark: String<48> = String::new();
            let _ = write!(mark, "\r\n[CONSOLE-SHED {}B]\r\n", shed_accum);
            TAP.feed(mark.as_bytes());
            let _ = tx.write_all(mark.as_bytes()).await;
            shed_accum = 0;
        }
        if n == 0 {
            EMPTY.report_empty();
            DRAIN_SIGNAL.wait().await;
            continue;
        }
        // Freed `n` bytes — wake any back-pressuring producer (the :cat dump).
        SPACE_SIGNAL.signal(());
        // The port's reader is back: say what it missed, at a line start.
        if unread > 0 && at_line_start {
            let mut mark: String<48> = String::new();
            let _ = write!(mark, "\r\n[CONSOLE-UNREAD {unread}B]\r\n");
            if embassy_time::with_timeout(UNREAD_PROBE, tx.write_all(mark.as_bytes()))
                .await
                .is_ok()
            {
                unread = 0;
            }
        }
        // Write outside the lock — `.await` is NEVER inside the ring CS.
        at_line_start = scratch[n - 1] == b'\n';
        TAP.feed(&scratch[..n]);
        // A USB console nobody reads keeps its FIFO full and the write never
        // ends: bounded, so the tap still gets the log. Probed briefly after.
        let bound = if unread > 0 {
            UNREAD_PROBE
        } else {
            UNREAD_AFTER
        };
        if embassy_time::with_timeout(bound, tx.write_all(&scratch[..n]))
            .await
            .is_err()
        {
            unread = unread.saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
        }
    }
}

// ---- RTC-persistent panic breadcrumb (R8) ----

/// The breadcrumb in RTC-fast RAM, laid out by [`super::panic_crumb`].
/// `#[ram(unstable(rtc_fast, persistent))]` keeps it out of the data-init that
/// runs on a software or watchdog reset, so the reset that ends a panic
/// ([`halt`]) hands it to the next boot.
#[ram(unstable(rtc_fast, persistent))]
static mut PANIC_CRUMB: [u32; super::panic_crumb::WORDS] = [0; super::panic_crumb::WORDS];

/// A panic recovered from the previous run.
pub use super::panic_crumb::Crumb as PanicCrumb;

/// FNV-1a 32-bit digest of the panic message — the R8 "reason-digest".
fn reason_digest(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in s.as_bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Record the panic breadcrumb (file location + message digest) in
/// RTC-persistent RAM before halting. Called by [`on_panic`].
fn write_panic_crumb(info: &core::panic::PanicInfo<'_>, msg: &str) {
    let (file, line, column) = info
        .location()
        .map_or(("?", 0, 0), |l| (l.file(), l.line(), l.column()));
    // SAFETY: only the context that claimed the panic line writes; the only other
    // access is `take_panic_breadcrumb` at boot before any task runs.
    let words = unsafe { &mut *core::ptr::addr_of_mut!(PANIC_CRUMB) };
    super::panic_crumb::encode(
        words,
        file,
        line,
        column,
        info.message(),
        reason_digest(msg),
        super::panic_crumb::trap_of(info.message()),
    );
}

/// Read and clear the previous run's panic breadcrumb, if any. Call **once** at
/// boot, before [`install`], and log the result (the [`markers::PREV_PANIC`]
/// line) — that read-back is the cross-transport fault contract (R8), identical
/// on both targets. Returns `None` on a clean boot or once the crumb is taken.
pub fn take_panic_breadcrumb() -> Option<PanicCrumb> {
    // SAFETY: called once at boot before any task runs — no concurrent access.
    unsafe {
        let words = &mut *core::ptr::addr_of_mut!(PANIC_CRUMB);
        let crumb = super::panic_crumb::decode(words);
        super::panic_crumb::clear(words); // reported exactly once
        crumb
    }
}

/// Shared message-only panic handler for both targets. Pushes the panic info
/// into the ring (alongside the pre-panic context that's already there), then
/// **synchronously drains the ring** via the raw FIFO poker — the async drain
/// task is gone (or never started) so it can't service the ring for us. After
/// the drain, resets, or halts under a debugger. No stack walk: message-only
/// on both targets (deliberate, symmetric), which is why neither `esp-backtrace`
/// nor `esp-println` is pulled in. The binary's `#[panic_handler]` is a
/// one-line wrapper around this.
pub fn on_panic(info: &core::panic::PanicInfo<'_>) -> ! {
    arm_panic_reset();
    // Push the panic into the ring. Producer-side is unchanged from any
    // normal log: brief CS, no await.
    // The first panic owns the line and the breadcrumb. A second, on the other
    // core or raised inside the first one's formatting, keeps both and only
    // helps drain.
    let _ = PANIC_LINE.with(|line| {
        line.clear();
        let _ = write!(line, "\r\n[PANIC] {}\r\n", info);
        // R8: record the breadcrumb (location + message digest) in RTC-persistent
        // RAM BEFORE any best-effort transport print — the crumb is the contract; a
        // CDC/UART flush that can't complete post-halt must not gate it.
        write_panic_crumb(info, line.as_str());
        RING.lock(|r| r.borrow_mut().write(line.as_bytes()));
    });

    // Best-effort transport print: synchronously drain the ring via
    // `boot_panic_write` (the async drain task is gone/never-started). It emits
    // no `[CONSOLE-DROP`: the marker comes from that task, which is dead here.
    // So the overwrite above is invisible downstream, and the marker stays a
    // pure defect signal — it cannot be produced by the one path allowed to
    // overwrite. Compiled
    // out in a serial-free build (R9) — the RTC breadcrumb above is the contract;
    // here we reset (`halt`) and the next boot reports the crumb.
    #[cfg(feature = "console-serial")]
    let _ = PANIC_CHUNK.with(|chunk| {
        loop {
            let n = RING.lock(|r| r.borrow_mut().read_and_consume(chunk));
            if n == 0 {
                break;
            }
            boot_panic_write(&chunk[..n]);
        }
    });
    halt()
}

/// The panic's line: never on the panicking stack.
static PANIC_LINE: Slot = Slot::new(String::new());
/// The panic drain's chunk, apart from the line so a nested panic can drain.
#[cfg(feature = "console-serial")]
static PANIC_CHUNK: Claimed<[u8; 64]> = Claimed::new([0; 64]);

/// How long the panic print may take before the watchdog resets the chip.
const PANIC_RESET: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(1);

/// Arm the RTC watchdog for [`PANIC_RESET`], unless a debugger is attached.
///
/// The reset must need no lock: whatever panicked, or the other core, may hold
/// it. `software_reset` takes the clock tree's and can panic or wait there.
fn arm_panic_reset() {
    static ARMED: AtomicBool = AtomicBool::new(false);
    // Once: a panic raised in here comes back through `on_panic`.
    if esp_hal::debugger::debugger_connected() || ARMED.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the application that owned the watchdog has ended in this panic.
    let timer = unsafe { esp_hal::peripherals::RTC_TIMER::steal() };
    let mut rwdt = esp_hal::rtc_cntl::Rtc::new(timer).rwdt;
    // Fed first: the application may have armed it, and its count may be past ours.
    rwdt.feed();
    rwdt.set_timeout(esp_hal::rtc_cntl::RwdtStage::Stage0, PANIC_RESET);
    rwdt.enable();
}

/// The end of a panic: wait for the watchdog [`arm_panic_reset`] armed, with
/// everything stopped that could still feed it, or for the debugger.
fn halt() -> ! {
    // SAFETY: never released; the chip resets, or a debugger takes over.
    let _ = unsafe { esp_sync::raw::SingleCoreInterruptLock.enter() };
    let other = match Cpu::current() {
        Cpu::ProCpu => Cpu::AppCpu,
        Cpu::AppCpu => Cpu::ProCpu,
    };
    // SAFETY: as above, nothing runs on the other core again.
    unsafe {
        esp_hal::system::CpuControl::new(esp_hal::peripherals::CPU_CTRL::steal()).park_core(other);
    }
    loop {
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}
