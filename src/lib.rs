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
//!   ([`io::console::take_panic_breadcrumb`]) + (`app-desc` feature) the
//!   firmware identity, logged once as the very first BSP-emitted line.
//! - the `panic-handler` feature exports the `#[panic_handler]`, and
//!   [`app_desc!`] the esp-idf app descriptor (`app-desc` feature, implied by
//!   `heap`) — plus [`app_elf_sha256`], and, under `identity`, an enforced
//!   build-time git identity in `app_desc!()`'s version field (see the
//!   README's "Firmware identity" section).
//! - [`board::run_app_core`] — the second-core harness (`multicore` feature).
//! - [`io::input_caps`] — the board's input model (keypad vs pointer), so a UI
//!   installs the matching indev without hardcoding the board.
//!
//! Exactly one board feature must be enabled: `fire27` (xtensa-esp32) or
//! `cores3` (xtensa-esp32s3). Radio (`ble`/`wifi`/`wifi-sta`/`coex`), `heap`/
//! `psram`/`app-desc`/`identity`, `console-serial`, `panic-handler`, and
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

/// BSP-provided `#[panic_handler]` (opt in with the `panic-handler` feature).
/// Body is [`io::console::on_panic`]: record the RTC breadcrumb, best-effort
/// drain the ring over the raw transport, then halt and let the RWDT recover.
/// A consumer that wants its own panic policy simply leaves the feature off.
#[cfg(feature = "panic-handler")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::io::console::on_panic(info)
}

// `app_desc!` wraps esp-bootloader-esp-idf's `esp_app_desc!`. The bootloader
// crate is pulled by the `app-desc` feature (implied by `heap`); re-exported
// (hidden) so the macro can name it from the call site without the binary
// depending on it directly.
#[cfg(feature = "app-desc")]
#[doc(hidden)]
pub use esp_bootloader_esp_idf as __bootloader;

/// Reads back the descriptor [`app_desc!`] emits.
///
/// [`app_desc!`] expands to a `static` named `ESP_APP_DESC` **at its call
/// site** (i.e. in the binary, not this crate), so this reads it back by its
/// linker symbol (`esp_app_desc`, `EspAppDesc` is `#[repr(C)]`) rather than by
/// path — the one way a BSP function can reach a descriptor the *consumer*
/// created. Requires [`app_desc!`] to have been invoked somewhere in the
/// binary: otherwise this fails to **link**, not silently reads zeroes.
///
/// This indirection matters beyond just "how do we reach it": reading
/// `ESP_APP_DESC` via an `extern` symbol, rather than by path from *inside*
/// the same crate that defines it, is what keeps [`app_elf_sha256`] correct.
/// `espflash` patches that field into the flashed image **after**
/// compilation — the compiler only ever sees the macro's zero initializer.
/// A same-crate path read of a `static` with a compiler-visible initializer
/// is free to const-fold to that initializer (needing a `read_volatile` to
/// stop it); an `extern` read of a symbol whose initializer lives in a
/// *different* compilation unit has no initializer to see in the first
/// place, so the hazard cannot arise — no volatile needed. `version` has no
/// such concern (nothing patches it post-link), but `app_elf_sha256` does:
/// don't "simplify" this back to a path reference.
#[cfg(feature = "app-desc")]
pub fn app_desc() -> &'static __bootloader::EspAppDesc {
    unsafe extern "C" {
        #[link_name = "esp_app_desc"]
        static ESP_APP_DESC: __bootloader::EspAppDesc;
    }
    unsafe { &ESP_APP_DESC }
}

/// Bytes budget for [`__pkg_version_bytes`] — plenty for any real semver
/// string (`"1.2.3"` is 5 bytes; `"1.0.0-beta.12"` is 13). Unlike the
/// identity mark, a too-long crate version here is a cosmetic display
/// nicety, not an identity-tracking risk, so it's a silent truncation, not
/// enforced by a compile-time assertion the way `app_desc!`'s mark is.
#[cfg(feature = "app-desc")]
#[doc(hidden)]
pub const PKG_VERSION_BYTES: usize = 16;

/// Zero-pads/truncates `s` into a fixed-size, C-safe byte array — the same
/// shape `EspAppDesc`'s own fields use, chosen deliberately: a plain `&str`
/// (a fat pointer) has no stable ABI for an `extern` static to read back
/// across the crate boundary the way [`app_desc()`] reads `EspAppDesc`
/// (which is `#[repr(C)]`); a fixed byte array does. Used only by
/// [`app_desc!`]'s expansion, to export `CARGO_PKG_VERSION` for
/// [`pkg_version()`] to read back — needed because `identity` repurposes
/// `EspAppDesc::version` for the git mark, so the crate version isn't
/// available there anymore.
#[cfg(feature = "app-desc")]
#[doc(hidden)]
pub const fn __str_to_fixed<const N: usize>(s: &str) -> [u8; N] {
    let bytes = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < bytes.len() && i < N {
        out[i] = bytes[i];
        i += 1;
    }
    out
}

/// Reads back the `CARGO_PKG_VERSION` [`app_desc!`] exports alongside the
/// descriptor — see [`__str_to_fixed`] for why this needs its own static
/// rather than reusing [`app_desc()`]'s mechanism.
///
/// Gated on `identity`, not merely `app-desc`: without `identity` the
/// descriptor's own `version` field still holds `CARGO_PKG_VERSION`, so
/// [`log_boot_identity`] reads it straight from there and this reader has no
/// caller. `app_desc!` exports the symbol in **both** cases, so a consumer that
/// wants it can still link against it — only this crate's private reader is
/// conditional.
#[cfg(all(feature = "app-desc", feature = "identity"))]
fn pkg_version() -> &'static str {
    unsafe extern "C" {
        #[link_name = "m5stack_core_pkg_version"]
        static PKG_VERSION: [u8; PKG_VERSION_BYTES];
    }
    let bytes = unsafe { &PKG_VERSION };
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..len]).unwrap_or("?")
}

/// The ELF's content hash, straight from the esp-idf application descriptor —
/// the first bytes distinguish two images built from the same commit with
/// different uncommitted edits. Unambiguous with no consumer input needed: it
/// is a function of the linked image, computed and patched in by `espflash`.
/// Requires [`app_desc!`] to have been invoked (see [`app_desc()`]).
#[cfg(feature = "app-desc")]
pub fn app_elf_sha256() -> &'static [u8; 32] {
    app_desc().app_elf_sha256()
}

/// Logs the descriptor's version (plain `CARGO_PKG_VERSION`, or the enforced
/// `<pkg>/<bin>/<features>/<hash><dirty>` git mark under `identity` — which
/// already carries the binary name, so it isn't repeated separately there),
/// the crate's `version=` (always the real `CARGO_PKG_VERSION`, even under
/// `identity` where the descriptor's own version field no longer holds it —
/// see [`pkg_version()`]), and a 6-byte `app_elf_sha256` prefix, once, as
/// early as possible on boot — called by [`io::console::install`], not meant
/// to be called directly. Like [`app_elf_sha256`], requires [`app_desc!`] to
/// have been invoked somewhere in the binary (a link error otherwise, not a
/// silent no-op): any binary enabling `app-desc` — directly, or via `heap` —
/// is expected to call [`app_desc!`], matching this crate's existing "thin
/// entry shell" framing.
#[cfg(feature = "app-desc")]
pub(crate) fn log_boot_identity() {
    use core::fmt::Write as _;

    let desc = app_desc();
    let sha = desc.app_elf_sha256();
    let mut hex = heapless::String::<12>::new();
    for byte in &sha[..6] {
        let _ = write!(hex, "{byte:02x}");
    }
    #[cfg(feature = "identity")]
    log::info!(
        "{} {} version={} app_elf_sha256={hex}",
        io::console::markers::IDENTITY,
        desc.version(),
        pkg_version()
    );
    #[cfg(not(feature = "identity"))]
    log::info!(
        "{} {} version={} app_elf_sha256={hex}",
        io::console::markers::IDENTITY,
        desc.project_name(),
        desc.version()
    );
}

/// Emit the esp-idf application descriptor. Invoke once **in the binary** (not
/// the BSP) so it captures the *application's* `CARGO_PKG_VERSION`. Thin wrapper
/// over `esp_bootloader_esp_idf::esp_app_desc!` so the binary keeps a single
/// `m5stack_core::app_desc!();` line instead of naming the bootloader crate.
///
/// With the `identity` feature off (default), the descriptor's version field
/// is plain `CARGO_PKG_VERSION`, as always. With `identity` on, this same call
/// site — unchanged — instead requires `M5STACK_CORE_BUILD_MARK`, a build-time
/// git descriptor the consumer's own `build.rs` sets (see the
/// `m5stack-core-build` crate). BSP owns the mechanism, never the content: if
/// the `build.rs` wiring is missing, `env!()` fails to compile in the
/// *consumer's* crate — a real compile error, not a silent fallback.
///
/// `project_name` is `CARGO_BIN_NAME`, not `CARGO_PKG_NAME`: a package can
/// have more than one `[[bin]]`, and only the per-binary compilation (where
/// this macro expands) knows which one is being built — `CARGO_PKG_NAME`
/// would report the same value for every binary in a multi-bin package.
///
/// Also exports `CARGO_PKG_VERSION` under its own linker symbol (see
/// [`__str_to_fixed`]) — even though the descriptor's own `version` field
/// already holds it here, `identity`'s arm below doesn't have that field
/// free, so both arms export it the same way for [`log_boot_identity`] /
/// [`pkg_version()`] to read uniformly.
#[cfg(all(feature = "app-desc", not(feature = "identity")))]
#[macro_export]
macro_rules! app_desc {
    () => {
        #[unsafe(export_name = "m5stack_core_pkg_version")]
        #[used]
        static __M5STACK_CORE_PKG_VERSION: [u8; $crate::PKG_VERSION_BYTES] =
            $crate::__str_to_fixed(env!("CARGO_PKG_VERSION"));
        $crate::__bootloader::esp_app_desc!(
            env!("CARGO_PKG_VERSION"),
            env!("CARGO_BIN_NAME"),
            $crate::__bootloader::BUILD_TIME,
            $crate::__bootloader::BUILD_DATE,
            $crate::__bootloader::ESP_IDF_COMPATIBLE_VERSION,
            $crate::__bootloader::MMU_PAGE_SIZE,
            0,
            u16::MAX,
            $crate::__bootloader::SECURE_VERSION
        );
    };
}

/// See the non-`identity` [`app_desc!`] above — same default call site. The
/// version field becomes `CARGO_PKG_NAME` + `CARGO_BIN_NAME` joined with the
/// git mark (`<pkg>/<bin>/<features>/<hash><dirty>`, e.g.
/// `demos/display/crypto-opt/0f63a4926303+`) — both names included for the
/// same reason as `project_name` above (a package can have more than one
/// `[[bin]]`, and disambiguating *which package* matters too once several
/// crates in a workspace all use `identity`), joined here (rather than by
/// `m5stack-core-build`) because only this per-binary compilation knows
/// `CARGO_BIN_NAME`; a `build.rs` runs once per *package* and can't know
/// which binary it's describing. `CARGO_PKG_VERSION` is exported separately
/// (see [`__str_to_fixed`]) since the descriptor's `version` field is now
/// the mark, not the crate version.
///
/// `EspAppDesc::version` is a fixed 32-byte C string with no reserved NUL
/// terminator (see `m5stack-core-build`'s docs) — 31 bytes is the true safe
/// ceiling, and real package/binary names routinely don't leave room for a
/// features tag alongside a 12-hex commit (a package/binary pair over ~17
/// bytes combined already eats the whole budget). Enforced here as a real
/// compile error, not a silent truncation.
///
/// **`app_desc!("prefix")`** — an optional string-literal argument replaces
/// the automatic `CARGO_PKG_NAME`/`CARGO_BIN_NAME` join with exactly what you
/// pass, e.g. `app_desc!("oxichg/evcc-hl")`. This is the lever for a project
/// whose real names don't fit: nothing here truncates or abbreviates on your
/// behalf (an automatic scheme is a guess, and a wrong guess in an identity
/// string is worse than no identity — see `#43`'s own reasoning for not
/// letting the BSP derive a commit itself), so *you* decide what the prefix
/// says and how long it is. `project_name` still reports the real
/// `CARGO_BIN_NAME` regardless — only the mark's prefix is overridable.
/// Default (no argument) is unaffected and unchanged for every existing
/// caller.
#[cfg(all(feature = "app-desc", feature = "identity"))]
#[macro_export]
macro_rules! app_desc {
    () => {
        const _: () = ::core::assert!(
            ::core::concat!(
                ::core::env!("CARGO_PKG_NAME"), "/", ::core::env!("CARGO_BIN_NAME"), "/",
                ::core::env!("M5STACK_CORE_BUILD_MARK")
            ).len() <= 31,
            "m5stack_core::app_desc!(): the identity mark (CARGO_PKG_NAME + '/' + CARGO_BIN_NAME \
             + '/' + M5STACK_CORE_BUILD_MARK) exceeds 31 bytes (EspAppDesc::version's safe \
             ceiling — see m5stack-core-build's docs). Shorten the `features` tag passed to \
             emit_identity_env(), or pass a shorter prefix explicitly: \
             app_desc!(\"short-pkg/short-bin\") instead of the default \
             CARGO_PKG_NAME/CARGO_BIN_NAME."
        );
        #[unsafe(export_name = "m5stack_core_pkg_version")]
        #[used]
        static __M5STACK_CORE_PKG_VERSION: [u8; $crate::PKG_VERSION_BYTES] =
            $crate::__str_to_fixed(env!("CARGO_PKG_VERSION"));
        $crate::__bootloader::esp_app_desc!(
            ::core::concat!(
                ::core::env!("CARGO_PKG_NAME"), "/", ::core::env!("CARGO_BIN_NAME"), "/",
                ::core::env!("M5STACK_CORE_BUILD_MARK")
            ),
            env!("CARGO_BIN_NAME"),
            $crate::__bootloader::BUILD_TIME,
            $crate::__bootloader::BUILD_DATE,
            $crate::__bootloader::ESP_IDF_COMPATIBLE_VERSION,
            $crate::__bootloader::MMU_PAGE_SIZE,
            0,
            u16::MAX,
            $crate::__bootloader::SECURE_VERSION
        );
    };
    ($prefix:literal) => {
        const _: () = ::core::assert!(
            ::core::concat!($prefix, "/", ::core::env!("M5STACK_CORE_BUILD_MARK")).len() <= 31,
            "m5stack_core::app_desc!(\"prefix\"): the identity mark (prefix + '/' + \
             M5STACK_CORE_BUILD_MARK) exceeds 31 bytes (EspAppDesc::version's safe ceiling — see \
             m5stack-core-build's docs). Shorten the `features` tag passed to \
             emit_identity_env(), or the prefix passed here."
        );
        #[unsafe(export_name = "m5stack_core_pkg_version")]
        #[used]
        static __M5STACK_CORE_PKG_VERSION: [u8; $crate::PKG_VERSION_BYTES] =
            $crate::__str_to_fixed(env!("CARGO_PKG_VERSION"));
        $crate::__bootloader::esp_app_desc!(
            ::core::concat!($prefix, "/", ::core::env!("M5STACK_CORE_BUILD_MARK")),
            env!("CARGO_BIN_NAME"),
            $crate::__bootloader::BUILD_TIME,
            $crate::__bootloader::BUILD_DATE,
            $crate::__bootloader::ESP_IDF_COMPATIBLE_VERSION,
            $crate::__bootloader::MMU_PAGE_SIZE,
            0,
            u16::MAX,
            $crate::__bootloader::SECURE_VERSION
        );
    };
}
