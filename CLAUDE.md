# CLAUDE.md — working notes for this repo

Board-support crate for M5Stack **Fire27** (ESP32) and **CoreS3** (ESP32-S3).
This file captures the non-obvious constraints; see `README.md` for the API tour.

## The publish gate (most important invariant)

> **Publishing is BLOCKED on the esp-hal 1.2 stack, upstream, and no change
> here can unblock it.** `esp-radio` is a dependency (optional since the radio features enable it, which
> does not change this), and **no
> published esp-radio accepts esp-hal 1.2**: the newest, `1.0.0-beta.0`,
> still names the 1.1 series. So `cargo package` cannot resolve the stock graph,
> and part 1 of the gate fails by construction.
>
> This is not a defect in this crate and there is no workaround: making
> esp-radio `optional` does **not** help, because cargo resolves optional
> dependencies into the lockfile anyway (tried, measured, reverted). Local and
> example builds are unaffected — `[patch]` gives them the fork, whose esp-radio
> does track 1.2.
>
> **0.7.0 therefore ships from git, and that is the decision, not a hold.**
> Consumers take a `git` + `tag` dependency; `[patch.crates-io]` already gives
> every build the fork, so a git consumer gets exactly what CI and HIL tested.
> Releasing means: bump, changelog, tag, push to both remotes. No
> `cargo publish` step — it cannot resolve, and re-checking each release
> whether it can is the only thing that changes that.
>
> Re-check **esp-radio**, not esp-hal — the same crate that gated
> `trouble-host` before it. esp-hal itself is no longer a reason to wait: 1.2 is
> published stable and this crate requires it as `1.2`. Do not exact-pin it — an
> exact pin cannot accept a patch release, and the duplicate that follows
> surfaces as an `esp-riscv-rt` links collision naming nothing useful.
>
> Making esp-radio `optional` does not rescue publishing: cargo resolves
> optional dependencies into the lockfile regardless. Measured on the 1.2 stack,
> not inherited — the conflict returns unchanged.


`m5stack-core` publishes to crates.io. The **library** (`src/`, `[dependencies]`)
must therefore resolve **entirely from crates.io** — no `git =` / `path =` deps.

- The esp-hal family is pinned to **stock** versions in `[dependencies]`; a
  `[patch.crates-io]` redirects them to the emobotics esp-hal fork (a pinned rev)
  **only for local/example builds**. `cargo publish` ignores `[patch]`.
- The `sdspi` / `embedded-fatfs` / `block-device-adapters` fork is **git-only**
  (not on crates.io). It is a **dev-dependency** only (Cargo strips dev-deps
  without a `version` from the published manifest — verified with
  `cargo package`), reached only by the `sd` example behind the `ex-sd`
  feature. **Never** let it into the library graph — that breaks publishing.
  Consequence: SD *bring-up* (bus, CS, 74-clock idle, GPIO35 mux) is the BSP's;
  the SD *driver* (`SdSpi`, FAT) stays in the consumer/example.
- Before releasing, verify **all three parts** of the gate:
  1. `cargo package --no-verify`, then confirm the packaged `Cargo.toml` has no
     `git =` / `[patch]` (only the `[lib]` `path = "src/lib.rs"`).
  2. `cargo package --list` shows a **known** file count — `src/`, `tools/`,
     `docs/` and the named top-level assets. A surprise means `[package]
     include` needs a deliberate edit, never a `--allow-dirty` shrug (#59).

     The number is **56**, re-derived at 0.7.0 (it was 52 at 0.6.x; `tools/` is
     packaged, so #99 `panel-video.sh`, #101 `hil-smoke.sh` and the wifi-pair
     script each moved it). `--list` works even while part 1 fails to resolve,
     so this stays checkable on the 1.2 stack. Re-derive it in the same commit
     as the next release — a count that is confidently wrong is worse than one
     that admits it is unknown, since the whole point of the check is that a
     surprise is meaningful.
  3. **Build the packaged crate, not the repo.** Unpack the `.crate` somewhere
     else, add `[workspace]`, and `cargo build --release --features fire27`
     inside it. This is the only check that sees what a consumer gets. 0.6.0
     shipped unbuildable for every registry consumer because `build.rs` emitted
     `cargo:rustc-link-arg-examples` and `include` omits `examples/` — cargo
     REJECTS that instruction when no example target exists. `cargo package`,
     `cargo publish --dry-run` and CI all missed it: each builds a tree that
     still has `examples/`.

  The first two guard a tarball that matches its git tag; the third guards that
  the tarball actually builds. None is checkable by CI — a fresh checkout has
  neither the stray files nor the stripped ones.

## Building

- **Exactly one board feature is required** (`fire27` | `cores3`) — a featureless
  build hits a `compile_error!`. There are no default features.
- Default target is `xtensa-esp32-none-elf` (Fire27). For CoreS3 add
  `--target xtensa-esp32s3-none-elf`.
- `cores3` also needs `--no-default-features` when the demos crate defaults to
  `fire27`. Toolchain: the `esp` channel (`rust-toolchain.toml`).
- Example: `cargo build --release --features "cores3,display,psram" --target xtensa-esp32s3-none-elf`.

## Dependency policy

**Latest-and-greatest, except where the esp-hal 1.2 stack forbids it.** Track
the newest version of everything; the only legitimate reason to hold a dep back
is a constraint imposed by esp-hal/esp-radio/esp-alloc/esp-sync (or by another
dep that is itself already at its latest).

A hold must say *why*, inline, and the reason must be **verified rather than
assumed** — attempt the bump and record what actually breaks. Re-verified
2026-08-29 against the esp-hal **1.2** stack by doing exactly that; both
still hold, and the third (`trouble-host`) was released by that bump and is gone
from the table. Note the trap those passes exposed: `heap` is what gates
`dep:allocator-api2`, so a `--features fire27` build never compiles it and
"passes" without proving anything — bump-test it with `--features "fire27,psram"`:

| held | latest | what happens on bump |
|---|---|---|
| `allocator-api2` 0.3 | 0.4 | `E0277` at `src/mem.rs` — esp-alloc 0.11 still implements **0.3**'s `Allocator` for `Internal`/`ExternalMemory`; 0.4 is a different trait, and rustc says so outright: *"there are multiple different versions of crate `allocator_api2` in the dependency graph"* |
| `fixed` 1.29 | 1.31 | resolution fails — 1.30+ needs `az ^1.3`, embedded-graphics 0.8.2 needs `az ~1.2.0` (a **normal** dep, and e-g is already latest) |

`cargo update --workspace` locking 0 packages is the quick check that nothing
else has drifted. MSRV is **1.96** — the first version with the generic
`Atomic<T>` that `mem::PsramSafe`'s negative impl names. That is above the
esp-hal family's 1.95; claiming lower is a promise the crate cannot keep.

## HIL (hardware-in-the-loop)

**Use the harness — do not hand-roll a runner.** `m5stack-core-hil` (host crate,
binary `m5stack-hil`) owns claiming a board, flashing it only when it is not
already running the image, and capturing output without losing any. Wrappers and
setup: [`tools/README.md`](tools/README.md). One-time: `cp hil.toml.example
hil.toml`.

```sh
tools/cores3-run.sh display 20            # build, ensure the image, capture
tools/fire27-run.sh m5go 20               # the same, other board
tools/hil.sh --board cores3 --read-identity
tools/hil-smoke.sh                        # a curated set, both boards, asserted
```

**`tools/hil-smoke.sh` is the regression pass** — `display`, `greyscale`,
`i2c_scan`, `psram_split`, `multicore`, **`lvgl_threads`** and **`sd`** on both boards,
each asserting a line the board must print (`--set ui` adds the `lvgl` demo,
`--set wifi` needs `WIFI_SSID`). The threaded renderer is in the default set
deliberately: it is the pattern applications are built on, so a regression
there is a regression for every consumer.

**`--set pair` runs both boards at once** (`tools/hil-wifi-pair.sh`): CoreS3
beacons a soft-AP, Fire27 joins it, and each must report the other. Neither
line can appear without the other board doing its half, so it needs no external
network and no credentials in the build — which is what makes the WiFi path
testable on this bench at all.
Run it after touching anything board-level; a case passes because the board
emitted its own evidence, not because flashing returned 0.

Two traps it encodes, both measured rather than reasoned:

- **A case is two runs.** Asking for the identity costs the boot — the harness
  resets, reads the identity, and only *then* opens the capture window, so a
  boot-once line printed before that read is never inside it. A Fire27 is
  talking at 0.0 s and loses `input caps:` every time; a CoreS3 hides it behind
  ~1 s of USB enumeration. So: settle the image, then observe a clean boot with
  `DEMO_ENSURE=0`.
- **Green on one board is not evidence for the other.** The first version of
  that set passed 5/5 on CoreS3 and reported 3 false failures on Fire27, purely
  because of when each board starts talking.

Prefer an assertion line the example **repeats** — `[psram] PASS (idle)` over
the one-shot `[psram] RESULT: PASS` — and one only a working subsystem can
emit. A line a dead board could still print is worse than no case.

**The board lock is machine-wide and the kernel owns it.** A run `flock`s
`/worktrees/m5stack-hil-locks/<board>.lock` (override with `--lock-dir` /
`$M5STACK_HIL_LOCK_DIR`), so a claim is visible to *every* container on this
host — that shared path is the point, since the bench is shared. Being refused
means another run genuinely holds the board: the message quotes its checkout and
command line, and the answer is to wait or talk to whoever owns it. **Never `rm`
a lockfile** — the lock is on the inode, so removing the name does not free the
board, it lets the next run lock a different inode and lets two runs both
believe they own it. A killed run needs no cleanup at all; the kernel drops the
lock when the process dies, however it dies.

Boards are **named** in `hil.toml`, never spelled out at a call site: a MAC (and
the `/dev/serial/by-id/...` path derived from it) is a fact about a rig, so
swapping hardware or adding a second rig is a config edit and nothing else.

Both boards are covered, and on both the harness **attaches before resetting**
and never lets go of the port — that is what catches the identity line at
~0.3 s. Only *how* the reset is delivered differs:

- **CoreS3**: written and reset over **JTAG** with `probe-rs`, the probe named
  explicitly so a multi-board rig cannot hit the wrong one. The console is on
  its USB-Serial-JTAG. JTAG needs no serial port, so the capture stays attached
  through the write as well as the reset, and a JTAG reset does not re-enumerate
  the USB device.
- **Fire27**: no probe, so the harness pulses **RTS** itself on the port it
  holds (`reset = "serial-lines"`, the default for a `port` board). Its
  USB-serial bridge is a separate chip from the ESP32 and does not reset with
  it, so nothing is released. Verified on the bench with a negative control:
  stub the pulse and the identity is never captured, so the reset is the pulse
  and not the DTR edge a port open produces.
- **Fire27 console is UART0 @ 1 Mbaud**, not 115200. The ROM and bootloader
  still talk at 115200, so a boot capture is mostly unreadable bytes (~13 kB
  with three newlines) and a "captured N lines" count is meaningless there. A
  `banner` must be an *application* line. The identity lands at ~0.000 s of
  uptime against ~0.3 s on a CoreS3, which pays USB enumeration first.
- The Fire27's `by-id` path is **stated, never derived**: this bench's is a
  1a86 (CH-series), other boards are CP2104, and only the serial distinguishes
  it from the forbidden Core2 on the same bench.
- **espflash and OpenOCD are forbidden for programming and starting a board
  that has a probe.** Their one use is recovering a bricked board, and the
  harness refuses them on such a board unless the run passes `--recover`. They
  came back once already as a "fallback", after silent boards were blamed on the
  flash tool. A silent board is not evidence against probe-rs.
- espflash is the only writer for a board without a probe (Fire27, Korvo-1).
  It must release the port and re-open into a boot already under way.
- Serial devices are per-board; use `/dev/serial/by-id/*`. Some bench serials are
  off-limits — check before flashing.
- **Display verification: the panel is already on video — look before you
  reach for the camera.** Every `cores3-run.sh` / `fire27-run.sh` run records
  the bench phone's camera for its whole duration (flash and reset included) to
  `work/hil/<board>-<example>-panel.mp4`. So after any run, the answer to "what
  was on the screen" is a file that already exists, not a photograph somebody
  has to go and take. `tools/panel-video.sh` does it standalone — `--still` for
  one frame, a duration and a path for a clip — and `PANEL_VIDEO=0` turns the
  automatic recording off. Details and the flags that matter:
  [`tools/README.md`](tools/README.md).

  Video, not stills, because most display questions are about **time**: how
  long to the first pixel, does it tear, does it flicker, which frame did that
  artefact appear on. A still cannot answer any of those, and re-photographing
  until you catch the moment is how an afternoon goes. Pull frames out with
  `ffmpeg -sseof -0.5 -i <mp4> -frames:v 1 out.png`.

  **Do not judge colour from it.** Camera white balance and the encoder both
  move it; the recording shows behaviour, and colour is judged by eye on the
  glass. The capture is also rotated (the phone sits sideways to the boards) —
  cosmetic, and left uncorrected on purpose so the file stays evidence rather
  than a re-encode.

  The phone is a single shared device with no lock of its own yet: a run with
  no phone attached warns and carries on, and two sessions recording at once
  will simply fail the second. Say so rather than retrying.
- Anything ad-hoc you write for one investigation goes in gitignored `work/`. If
  you find yourself editing a runner script to do a run, that script is wrong —
  the varying part belongs on the command line or in `hil.toml`.

## Host tests: the host crates and the library's hardware-free modules

CI's `host` and `miri` legs run `m5stack-core-build`, `m5stack-core-hil` and the
**library's hardware-free modules** (today `io::pps_plan`). The library builds on
the host because every esp-* dependency (and the examples' dev-dependencies) is
`[target.'cfg(target_os = "none")']`, and every chip module is gated on
`target_os = "none"` in `lib.rs`/`io/mod.rs` — the esp-storage/esp-bootloader
pattern, no extra crate. Chip code itself stays out of reach: esp-hal's
`&*Self::PTR` on a peripheral address is `E0080` *"dangling reference … has no
provenance"* under Miri. **To make logic testable, move it into a module with no
chip imports, declare it ungated, and put `#[cfg(test)]` tests in it.** Run:

```sh
cargo test --lib --target x86_64-unknown-linux-gnu --config 'unstable.build-std=["std"]'
cd /tmp && cargo +nightly miri test --lib --manifest-path <repo>/Cargo.toml
```

Examples are `#![no_main]`, so they carry no harness.

Run it the way CI does, **from outside the repo**. Miri builds its MIR-only
sysroot by running cargo in the current directory, so from inside it inherits
`build-std` from `.cargo/config.toml`, stacks that on the sysroot's own `core`,
and dies on `E0464` *"multiple candidates for `rmeta` dependency `core`"*:

```sh
cd /tmp && cargo +nightly miri test --manifest-path <repo>/m5stack-core-hil/Cargo.toml
```

`MIRIFLAGS=-Zmiri-disable-isolation` is required for the harness (a `flash` test
opens a file); the build helper keeps the stricter default. Note what stays
uncovered: the repo's only `unsafe` is `serial.rs`'s two ioctls, reachable solely
through a real tty, so Miri executes none of it.

## No probabilistic fixes (hardware bugs)

Reproduce first, then root-cause. Don't lower a knob to dodge a race/hang — raise
it to reproduce reliably, then fix the cause. (See #50: the SD "mount hang" was
not a PDMA wedge but an `O(card-size)` `fs.stats()` FAT scan — proven by HIL, not
patched around.)

## Releasing

Pre-1.0 semver as Cargo interprets it: **breaking → bump minor (`0.x`), additive
/ fixes → bump patch (`0.x.y`)**. e.g. purely-additive APIs = a patch bump.

1. Bump `version` in `Cargo.toml`; add a `CHANGELOG.md` section (Keep a Changelog).
2. Build both boards with full features; run the publish-gate check above.
3. Commit the version bump (commit-message convention: see Layout below),
   tag `v<ver>`.
4. **Sync the GitHub mirror — this is now the release itself, not a
   pre-publish step.** Development lives on Forgejo (LAN-only) and consumers
   take a `git` + `tag` dependency on the public GitHub mirror, so the tag
   reaching `origin` *is* what ships: `git push origin master --tags`. (GitHub
   master is force-synced from Forgejo — see Layout; a `master` ruleset may need
   lifting for a force-push if history was rewritten.)
5. No `cargo publish`. See the publish gate above — `esp-radio`'s crates.io
   artifact makes the stock graph unresolvable, and that is upstream's to fix.
   Re-check it each release; when it resolves, publishing becomes an addition to
   this list rather than a change to it. (When that day comes: `--no-verify`,
   because the crate needs an explicit board feature + xtensa target, so cargo's
   host verify-build cannot run.)

## Docs hosting (docs.rs is red on purpose)

**docs.rs has never built this crate and never will** — don't try to fix it.
Its stock rust-lang toolchain has no Xtensa backend, and both boards are Xtensa
(ESP32 / ESP32-S3), so no feature or `[package.metadata.docs.rs]` setting helps.
(esp-hal dodges this by pointing `default-target` at one of its RISC-V chips —
this crate has no RISC-V board to fall back to. `esp-idf-hal` hits the same wall
and self-hosts too; that's the precedent. See #36.)

- The rustdoc is built by `.forgejo/workflows/docs.yml` (both boards, `esp`
  toolchain) on every push to `master` and force-pushed to the `gh-pages` branch
  of the **GitHub mirror**, served at
  `https://emobotics-dev.github.io/m5stack-core` — the crate's `documentation`
  link.
- That push needs `GH_PAGES_TOKEN` (a fine-grained GitHub PAT on the mirror,
  `Contents: read+write`) as a Forgejo Actions secret, and Pages set to the
  `gh-pages` branch root. Both are one-time human steps; without the secret the
  job builds the docs and skips the push. How to mint the token and where to
  paste it — deep links included — is the numbered block above the publish step
  in `.forgejo/workflows/docs.yml`; it is the only copy, don't restate it here.

## Layout

- `src/board/` — per-board pin wiring + bring-up (`fire27`, `cores3`, `spi2`,
  `display`). `src/io/` — console, buttons, watchdog, sensor loops. `src/mem/` —
  global heap + PSRAM. `src/driver/` — onewire, radio, etc.
- `examples/` — cargo-native examples of *this* crate: `examples/<name>.rs` for
  single-file ones, `examples/<name>/main.rs` for multi-file. `examples/common/`
  has no `main.rs`, so cargo ignores it and it holds the shared framework, which
  each example pulls in with `#[path] mod common;`. `probe_*` are issue-repro
  apparatus, not demos, and are gated behind `ex-probes`.
  Every example needs a board aggregate on the command line (`ex-fire27` /
  `ex-cores3`): `required-features` can only *gate* an example, never enable
  anything. Cargo also forbids optional dev-dependencies, so oxivgl/sdspi are
  built for any example target — which is why even a light example pays the
  LVGL C build once.
- `m5stack-core-build/` — **host** build-script helper for the `identity`
  feature (`emit_identity_env`). Workspace-**excluded** and carrying its own
  `.cargo/config.toml` host-target pin, both because the root config pins an
  Xtensa target and a member is built for it: as a member, every `cargo …
  --workspace` from the root compiled it for the board and died on missing
  `std`. Run its tests from inside the crate directory.

## Editor setup (rust-analyzer)

A featureless check dies in `esp-rom-sys`/`esp-sync`'s build scripts, and the
client reports only *"Failed to run build scripts of some packages"* — so an
editor needs a board feature named explicitly, plus a matching `cargo.target`
for CoreS3, and `allTargets = false` (a test target needs the `test` crate,
which no `no_std` board target has).

Configure this **per developer**, not in the repo: `rust-analyzer.toml`
outranks client settings (`config.rs` resolves crate ratoml → workspace ratoml
→ client → user), so a committed one would pin everyone to one board with no
way to override it from an editor. This crate is dual-board; the choice belongs
to whoever is editing.
- Development is hosted on the self-hosted **Forgejo** instance
  (`http://forgejo:3000/emobotics/m5stack-core`, SSH `ssh://git@forgejo:222`);
  the public `github.com/emobotics-dev/m5stack-core` is the outward mirror
  (Forgejo is LAN-only) and stays the crate's `repository`/README/crates.io
  link. Commits are authored as *Holger Steinhaus* using the noreply email the
  history already uses (`3057137+hsteinhaus@users.noreply.github.com`);
  PR/issue/merge actions go through the `agent` bot account. Commit-message
  style, CLI usage and CI conventions all live in `emobotics/forgejo-instance`
  (`docs/agent-contributing.md`) — that doc is the source of truth and gets
  revised independently of this file, so don't restate its rules here; CI
  lives in `.forgejo/workflows/`.
