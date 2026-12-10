<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# tools/

Committed, curated helpers. Not a junk drawer: a script lives here because it is
meant to be run again unchanged. Anything pinned to one day's state belongs in
the gitignored `work/`, or nowhere.

The rule these scripts are built to satisfy: **a helper that needs editing per
run is not a helper.** Everything that varies — which board, which rig, which
binary, how long — is an argument or a config entry, never a line to retype.

## Setup, once

```sh
cp hil.toml.example hil.toml     # then edit for your bench
```

`hil.toml` is gitignored because it describes *a rig*, not the project. It maps
board **names** to MACs and ports, so nothing else ever spells one out — a
swapped board or a second rig is an edit to that file alone. Unknown keys in it
are an error, not something silently skipped.

## `esp32-hil` — the harness

The harness is `esp32-hil`, a host tool of `esp32-platform`. It is not part of
this repository and nothing here installs it: install it from there. The
wrappers below run `esp32-hil` from `PATH`, or the binary `$ESP32_HIL` names.

```sh
esp32-hil --board cores3 --read-identity
esp32-hil --board cores3 --ensure-image target/xtensa-esp32s3-none-elf/release/display
esp32-hil --board cores3 --capture 20 --until 'wifi: got ip'
esp32-hil --help
```

It encodes *where the harness lives* and nothing about what it does, which is
why a new harness flag never needs a change here.

## `cores3-run.sh` / `fire27-run.sh` — build, ensure, capture

The everyday ones. Build a demo binary for a board, guarantee the board is
running that exact image, and capture its output.

```sh
tools/cores3-run.sh display              # build, ensure, capture 15 s
tools/cores3-run.sh display 30
tools/cores3-run.sh display 30 --until 'wifi: got ip'

tools/fire27-run.sh m5go
tools/fire27-run.sh onewire 30           # onewire is Fire27-only
```

| variable | default | meaning |
|---|---|---|
| `HIL_BOARD` | the board kind | board name in `hil.toml` |
| `HIL_RIG` | the file's `default_rig` | rig name in `hil.toml` |
| `DEMO_FEATURES` | the board kind | cargo features for the demo build |
| `PANEL_VIDEO` | record | `0` to skip recording the panel |
| `ESP32_HIL` | `esp32-hil` on `PATH` | the harness binary to run |

Trailing arguments are forwarded to `esp32-hil` verbatim.

Each run also leaves **video of the panel** in
`work/hil/<board>-<example>-panel.mp4`, recorded from the bench phone's camera
for the whole run — see below.

Both are one line each: they name a board kind and hand everything else to
`demo-run.sh`, which is where the build knowledge lives (a target triple and a
cargo feature per board, as a table). A third board is an entry in that table
rather than a third copy of the script — and the two existing ones cannot drift
apart, because there is only one of them.

Everything else a board needs — which port, which baud, how to reset it, what to
flash it with — is in `hil.toml` and not here, so the scripts stay identical
across rigs.

## `hil-smoke.sh` — a curated set, on both boards, that asserts

The everyday scripts run **one** example. This runs a chosen **set**, on both
boards, and reports pass/fail per case.

```sh
tools/hil-smoke.sh                    # the `core` set, both boards
tools/hil-smoke.sh cores3             # one board
tools/hil-smoke.sh --set ui fire27    # a different set, one board
tools/hil-smoke.sh --set all
```

| set | cases | needs |
|---|---|---|
| `core` | `display`, `greyscale`, `i2c_scan`, `psram_split`, `multicore`, `lvgl_threads` | nothing |
| `ui` | `lvgl` | — |
| `pair` | `wifi_pair` on **both boards at once** | nothing |
| `wifi` | `wifi_sta` | `WIFI_SSID` / `WIFI_PASSWORD` exported |
| `all` | all of the above | the above |

### `--set pair` — the two boards test each other's radio

`tools/hil-wifi-pair.sh` (which `--set pair` calls, and `--set all` includes)
runs `examples/wifi_pair.rs` on **both** targets simultaneously: CoreS3 beacons
a soft-AP, Fire27 joins it.

| board | role | must print |
|---|---|---|
| CoreS3 | AP | `wifi-pair: station joined <mac>` |
| Fire27 | STA | `wifi-pair: associated with <ssid>` |

**Neither line can appear without the other board doing its half** — the AP only
reports a join if a station actually associated, and the station only reports a
link if something was beaconing. That mutual dependency is the whole design, and
it is why this is the one WiFi case that needs no external network and no
credentials compiled in.

It is not a row in the table above, because that engine runs one board at a time
and this needs them concurrent. Images are settled one at a time (flashing is
what saturates USB), then both boards are observed at once. No panel video:
neither role touches the display, and the bench phone has no lock, so two
recorders would collide.

The link is as far as it goes. Giving the station an address would need a DHCP
*server* on the AP, which `embassy-net` does not provide, so the station takes a
static address instead of waiting on a lease nothing will answer.

`lvgl_threads` is in the **default** set, not behind `--set ui`, because the
threaded render pipeline is the pattern applications are built on: a render
thread, a flush thread, and app work that must not be delayed by either. If it
regresses, everything built on this BSP regresses. It costs the LVGL C build,
and that is worth paying on every pass.

**A case passes because the board said so.** Each row names a line the board
must print, which is handed to the harness as `--until` — and the harness fails
the run when that line never arrives. So the pass condition is a working
subsystem emitting its own evidence, not `espflash` returning 0.

That is the whole design, and it is why the lines were chosen with care:

- `[psram] PASS (idle)` is emitted **only** on success — the example prints
  `FAIL` in that slot otherwise — and it **repeats**, so no timing question can
  make it flaky. Prefer a repeating line for exactly that reason; the one-shot
  `[psram] RESULT: PASS` was the first choice and was worse on both counts.
- `[APP core] tick` can only come from the second core, so it proves
  `run_app_core` really started it — not merely that the binary linked.
- `I2C scan 0x08..0x77:` proves the shared bus enumerated.
- `input caps:` differs per board (`Keypad` on Fire27, `Pointer` on CoreS3), so
  it also proves the right board ran the right image.

A case whose line a *dead* board could still print is worse than no case. Apply
that test before adding a row.

### Why each case is two runs

Asking the harness for the identity **costs the boot**: it resets, reads the
identity, and only *then* opens the capture window — so a line the board printed
before that read finished is never inside the window.

A CoreS3 hides this behind ~1 s of USB enumeration. A Fire27 is talking at
0.0 s and loses `input caps:` every time. Measured, not deduced: the first
version of this script ran one pass per case and reported **three false failures
on Fire27** while passing all five of the same cases on CoreS3.

So a case settles the image first (`--ensure-image`, flashing only on a
mismatch), then observes a clean boot with `DEMO_ENSURE=0`, where the harness's
unconditional reset puts the whole boot inside the window. The panel video is
recorded around the observing run, which is the one worth watching.

The lesson generalises: **a green run on one board is not evidence for the
other.** The boards differ in when they start talking, and that alone decides
whether a boot-time assertion is observable.

The set table is data — `set | boards | example | seconds | extra features |
line`. Adding a case is a line, not a code change; a case needing a gated
example names its feature in the fifth field, because `required-features` can
only gate an example and never enable anything.

Every case leaves its own transcript and panel video under `work/hil/`, so a
failure is diagnosable afterwards rather than only reproducible. That is a lot
of video for a full set — `PANEL_VIDEO=0` turns it off.

The boards are locked independently, so a full run holds each only for its own
cases. The **phone has no lock**, so do not run two sets at once.

## `panel-video.sh` — what the screen actually did

The bench phone's camera watches the boards' displays. This records it.

```sh
tools/panel-video.sh                       # 20 s -> work/hil/panel-<stamp>.mp4
tools/panel-video.sh 45 work/hil/after.mp4
tools/panel-video.sh --still               # one frame -> .png
tools/panel-video.sh --still work/hil/before.png
```

**You usually do not need to run it.** `cores3-run.sh` / `fire27-run.sh` start it
for every run, covering the flash and the reset as well as the capture window,
so the recording exists before anyone decides they want it. Reach for it
directly when the clip is not tied to a demo run — comparing two firmware builds
side by side, for instance.

Why video rather than the still-photo workflow it replaces: nearly every display
question is really about **time**. How long until the first pixel, does it tear,
does it flicker, which frame did that artefact appear on. A photograph answers
none of them, and taking photographs until one catches the moment is an
afternoon. Frames are free afterwards:

```sh
ffmpeg -sseof -0.5 -i work/hil/cores3-display-panel.mp4 -frames:v 1 last.png
```

| variable | default | meaning |
|---|---|---|
| `PANEL_CAMERA_SIZE` | `1920x1080` | capture size |
| `PANEL_CAMERA_ID` | scrcpy's choice | which camera |
| `PANEL_ORIENTATION` | none | `90`, `180`, … when a human has to look at it |
| `PANEL_PHONE` | the only device | adb serial, for more than one phone |
| `PANEL_VIDEO` | record | `0` stops `demo-run.sh` recording at all |

Three things it does not do, each for a reason:

- **It does not tell you about colour.** Camera white balance and the encoder
  both move it. The recording is for behaviour; colour is judged by eye on the
  glass.
- **It does not rotate.** The phone sits sideways to the boards, so clips come
  out sideways. Correcting it means re-encoding, and the file is evidence —
  `PANEL_ORIENTATION` or an ffmpeg `transpose` when a person needs to watch it.
- **It does not lock the phone.** Unlike a board, the phone has no claim of its
  own yet: a missing phone is a warning and the run continues, and a second
  simultaneous recording just fails. Worth fixing the way the board lock was, if
  two rigs ever contend for one phone.

Mechanically it is `scrcpy --video-source=camera`, installed from the upstream
prebuilt in `.devcontainer/Dockerfile`. Two findings from getting it working
there, both measured, both easy to trip over again:

- `--no-playback` is **not** enough for a headless container — it still creates
  a window and dies with *"No available video device"*. `--no-window` is the
  one.
- scrcpy prefers the `adb` next to its own binary over the one on `PATH`, and
  the bundled copy (37.0.0) fights the base image's (29.0.6) over the adb
  server. The image deletes the bundled one and names the survivor in `$ADB`.

## Why this replaces the hand-written runners

Everything below used to be retyped, or rewritten, per investigation:

- **flash-then-monitor.** `--ensure-image` resets the board, reads the identity
  it prints at boot, and writes the image *only* if it differs — then verifies
  the write took. Measured on this bench: ~6 s for a match against ~15 s for a
  write, and a write
  that silently did not take is caught instead of measured.
- **`stty` + a background `cat`.** The port is owned by a value and closed by
  `Drop` on every path including panic. An orphaned reader holding a tty — so
  the next run reports "Device or resource busy" and a live board looks dead —
  cannot happen.
- **`sleep 2` before a reset.** Waits are bounded and named: they return the
  instant the condition holds and, on expiry, say *which* condition failed and
  why.
- **Racing a reader against the reset.** The CoreS3's USB-Serial-JTAG discards
  output when nobody is reading, and the identity line goes out at ~0.3 s of
  uptime — so a runner that resets *then* attaches misses it every time
  (measured: 0 bytes captured from a board that was demonstrably printing). The
  harness never opens that window: it attaches **first** and holds the same fd
  right through the reset, by whichever route the board allows.
  - **CoreS3** — reset over **JTAG** (`probe-rs`), which does not re-enumerate
    the USB device, so the descriptor stays valid across it.
  - **Fire27** — no probe, so the harness pulses the tty's **RTS** line itself,
    on the port it is already holding. The USB-serial bridge is a separate chip
    from the ESP32 and does not reset with it, so again nothing is released.
  - `reset = "espflash"` is the only route that *does* inherit the race: a
    subprocess needs the port to itself, so the harness has to let go across
    the reset. On a board with a probe it, like `openocd`, is refused unless the
    run passes `--recover`: both exist only to recover a bricked board.
- **truncate-then-retry.** The capture is append-only and streamed to disk as
  bytes arrive, so a failing attempt's evidence survives the recovery from it —
  and a run that dies still has its transcript.
- **`readline()`-style capture.** Raw bytes are kept, and lines are a derived
  view. A board that dies mid-sentence never sends its closing newline, and
  those bytes are exactly the ones worth having.

## The board lock

Two runs cannot fight over a board: the harness `flock`s a file keyed to the
board's stable id and, if another run holds it, **refuses and names the holder**
rather than killing it. The refusal quotes what the holder recorded about itself
— its checkout, its command line, when it started — because across containers
its pid alone names nothing you can act on.

Three properties, and each is the kernel's rather than this crate's:

- **Released however a run dies.** The lock is the open descriptor, so `Drop`,
  a panic, `SIGTERM` and `SIGKILL` all release it. There is no stale lockfile
  to clean up and no takeover heuristic — the earlier pid-file version needed
  one and got it wrong across containers, where PID namespaces disagree.
- **Machine-wide, not per-checkout.** `--out` holds transcripts, which belong to
  a checkout; the lock belongs to the machine. Pointing both at `work/hil` was
  the defect: two checkouts driving one board never saw each other's claim, and
  one flashed over the other's live run.
- **Never delete a lockfile.** It is a name for the inode the lock lives on, so
  removing it does not free the board — it lets the next run lock a *different*
  inode, and then two runs both believe they own the board. The file staying
  behind, empty and unlocked, is the correct resting state.

The directory is `--lock-dir`, else `$ESP32_HIL_LOCK_DIR`, else the first of
`/worktrees` or `~/worktrees` that exists (in a clco container the former is the
host's `~/worktrees`, shared with every other container on the machine — which
is exactly the scope a board lock needs). Failing those it falls back to
`/run/lock` or `/tmp` **and says so on stderr**, because a lock in a directory
nobody else can see looks identical to one that works.

The lock is the first layer, not the only one. It says who *should* have the
board; `--read-identity` says what is actually on it. A stray `cat` or an
`espflash` someone ran by hand takes no lock and so is invisible to it — that
holder is caught by `serial`'s own `/proc` scan when the port is opened.

## Flash frequency, deliberately

Both boards default to `flash_freq = "80mhz"`. espflash's own default is 40 MHz;
code runs from flash by XIP, so an image written at 40 MHz measures slower than
the same image written at 80. Pinning it means a measurement never depends on
which tool wrote the image.

It is also the first thing to change if a freshly written **Fire27** does not
come up: `flash_freq = "40mhz"` in `hil.toml` is the safe value for a part that
cannot run at 80. The failure is loud rather than quiet — `--ensure-image`
verifies a write took by reading the board back, so a board that does not boot
is reported instead of measured.
