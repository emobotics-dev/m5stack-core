// SPDX-License-Identifier: MIT OR Apache-2.0
//! Build-time guards: PSRAM needs an optimizing build, and the target's linker must link
//! Espressif's GNU-assembled Wi-Fi blobs correctly (`linker_check`, below).
//!
//! Cargo injects both vars below into every build script automatically —
//! `OPT_LEVEL` from the active profile, `CARGO_FEATURE_PSRAM` iff a downstream
//! crate turned on the `psram` feature. Nothing here has to be set by hand.
//!
//! We observe *this crate's* opt-level. With a normal unified profile that is
//! the same level the application is built at, so the check is exact for the
//! common footgun (`cargo build` with no optimization). It could only diverge
//! if someone deliberately pins a per-package profile override for this crate.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    // Every consumer's firmware links Espressif's Wi-Fi blobs through this crate's
    // dependencies, with the consumer's linker (RUSTC_LINKER); check it here, once.
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("xtensa") {
        linker_check();
    }
    // The examples are firmware images and need esp-hal's linker script.
    //
    // Emitted ONLY when `examples/` is present, which means: in this repo, never
    // in the published crate. Cargo does not ignore this instruction when the
    // package has no example target — it REJECTS it ("invalid instruction ...
    // does not have a example target") and the build dies before any code is
    // compiled. `[package] include` omits `examples/`, so every crates.io
    // consumer of 0.6.0 hit that, on any feature set and any target.
    //
    // It cannot be caught by `cargo package`, `cargo publish --dry-run`, or CI:
    // all of them build a tree that still has examples. Only consuming the
    // packaged crate does.
    if std::path::Path::new("examples").is_dir() {
        println!("cargo:rustc-link-arg-examples=-Tlinkall.x");
    }
    let psram = std::env::var_os("CARGO_FEATURE_PSRAM").is_some();
    let opt0 = std::env::var("OPT_LEVEL").as_deref() == Ok("0");
    if psram && opt0 {
        println!(
            "cargo::error=m5stack-core `psram` feature requires opt-level > 0: PSRAM SPI \
             timing calibration is unreliable at opt-level 0. Set opt-level in your [profile.*]."
        );
    }
}

/// Refuse a linker that mislinks Espressif's GNU-assembled Wi-Fi blobs: link
/// `linker-check/gnu-relocs.o` (the two relocations that broke, see its source) with
/// the linker cargo resolved for this target, and check the jump-table word.
///
/// A wrong word links cleanly and dies on the board: esp-clang's ld.lld wrote
/// ppTask's jump table as the bare section base, and the PRO core took `Illegal`
/// as soon as Wi-Fi started, from an image that differed only in which `ld.lld`
/// PATH found first. So this runs again whenever PATH or the linker setting changes.
fn linker_check() {
    let dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR set"));
    let object = dir.join("linker-check/gnu-relocs.o");
    println!("cargo:rerun-if-changed={}", object.display());
    // Cargo sets RUSTC_LINKER itself and does not re-run a build script when only the
    // setting behind it changes: watch the setting, and PATH, which resolves a bare name.
    let target = std::env::var("TARGET").expect("TARGET set");
    println!(
        "cargo:rerun-if-env-changed=CARGO_TARGET_{}_LINKER",
        target.to_uppercase().replace('-', "_")
    );
    println!("cargo:rerun-if-env-changed=PATH");
    let linker = std::env::var("RUSTC_LINKER").unwrap_or_else(|_| {
        panic!(
            "no linker configured for the board: the image names it (CARGO_TARGET_<TRIPLE>_LINKER)"
        )
    });
    let out =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set")).join("linker-check.elf");
    let gcc_driver = Path::new(&linker)
        .file_name()
        .is_some_and(|n| n.to_string_lossy().ends_with("gcc"));
    let mut cmd = Command::new(&linker);
    if gcc_driver {
        cmd.args(["-nostdlib", "-Wl,-e,_start"]);
    } else {
        cmd.args(["-e", "_start"]);
    }
    let run = cmd
        .arg("-o")
        .arg(&out)
        .arg(&object)
        .output()
        .unwrap_or_else(|e| panic!("linker check: cannot run {linker}: {e}"));
    assert!(
        run.status.success(),
        "linker check: {linker} cannot link the Wi-Fi blobs' relocations ({}):\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let input = std::fs::read(&object).expect("linker-check object readable");
    let linked = std::fs::read(&out).expect("linker-check output readable");
    let inplace = Elf(&input)
        .section_word(".rodata.table")
        .expect("fixture has its jump table");
    let elf = Elf(&linked);
    let start = elf.symbol("_start").expect("linked fixture has _start");
    let table = elf.symbol("table").expect("linked fixture has table");
    let word = elf.word_at(table).expect("table is in a linked section");
    assert!(
        word == start + inplace,
        "linker check: {linker} wrote the jump-table word as {word:#x}, not {:#x} (_start + {inplace:#x}): \
         it drops GNU as's in-place addends and would break the Wi-Fi blobs on the board. \
         Link with the image's ld.lld (esp-llvm) or GNU ld, not esp-clang's.",
        start + inplace,
    );
}

/// The few reads `linker_check` needs from a 32-bit little-endian ELF.
struct Elf<'a>(&'a [u8]);

impl Elf<'_> {
    fn u16(&self, at: usize) -> usize {
        usize::from(u16::from_le_bytes([self.0[at], self.0[at + 1]]))
    }

    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at..at + 4].try_into().expect("four bytes"))
    }

    /// `(name offset, type, address, file offset, size, link)` of every section.
    fn sections(&self) -> Vec<(usize, u32, u32, usize, usize, usize)> {
        let (shoff, entsize, count) = (self.u32(0x20) as usize, self.u16(0x2e), self.u16(0x30));
        (0..count)
            .map(|i| {
                let h = shoff + i * entsize;
                let f = |k: usize| self.u32(h + 4 * k);
                (
                    f(0) as usize,
                    f(1),
                    f(3),
                    f(4) as usize,
                    f(5) as usize,
                    f(6) as usize,
                )
            })
            .collect()
    }

    fn name(&self, table: usize, at: usize) -> &str {
        let start = table + at;
        let end = start
            + self.0[start..]
                .iter()
                .position(|&b| b == 0)
                .expect("terminated name");
        std::str::from_utf8(&self.0[start..end]).expect("ASCII name")
    }

    fn section_word(&self, name: &str) -> Option<u32> {
        let sections = self.sections();
        let names = sections[self.u16(0x32)].3;
        sections
            .iter()
            .find(|s| self.name(names, s.0) == name)
            .map(|s| self.u32(s.3))
    }

    fn symbol(&self, name: &str) -> Option<u32> {
        let sections = self.sections();
        let symtab = sections.iter().find(|s| s.1 == 2)?;
        let strings = sections[symtab.5].3;
        (0..symtab.4 / 16)
            .map(|i| symtab.3 + i * 16)
            .find(|&e| self.name(strings, self.u32(e) as usize) == name)
            .map(|e| self.u32(e + 4))
    }

    fn word_at(&self, address: u32) -> Option<u32> {
        let s = self
            .sections()
            .into_iter()
            .find(|s| s.1 == 1 && s.2 != 0 && (s.2..s.2 + s.4 as u32).contains(&address))?;
        Some(self.u32(s.3 + (address - s.2) as usize))
    }
}
