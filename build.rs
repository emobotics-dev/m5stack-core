// SPDX-License-Identifier: MIT OR Apache-2.0
//! The examples are firmware images and need esp-hal's linker script.
//!
//! Emitted ONLY when `examples/` is present, which means: in this repo, never in
//! the published crate. Cargo does not ignore this instruction when the package
//! has no example target — it REJECTS it ("invalid instruction ... does not have
//! a example target") and the build dies before any code is compiled.
//! `[package] include` omits `examples/`, so every crates.io consumer of 0.6.0
//! hit that, on any feature set and any target. Only consuming the packaged
//! crate shows it: `cargo package`, `cargo publish --dry-run` and CI all build a
//! tree that still has examples.

fn main() {
    if std::path::Path::new("examples").is_dir() {
        println!("cargo:rustc-link-arg-examples=-Tlinkall.x");
    }
}
