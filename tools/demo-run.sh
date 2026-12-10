#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Build one demo binary for a board, make sure that board is running exactly
# that image, and capture what it says.
#
#   tools/demo-run.sh cores3 display                      # 15 s capture
#   tools/demo-run.sh fire27 onewire 30
#   tools/demo-run.sh fire27 m5go 30 --until 'button: A'
#
# Usually reached through `tools/cores3-run.sh` / `tools/fire27-run.sh`, which
# are this script with the board kind filled in.
#
# This replaces the flash-then-monitor dance that used to be retyped per run:
# no `stty`, no background `cat` racing a reset, no `sleep` before it, and no
# guessing whether the board is running the image just built. `--ensure-image`
# resets, reads the board's identity, and writes only on a mismatch.
#
# Stability: the board is NAMED, never spelled out. `cores3`/`fire27` are looked
# up in hil.toml, so a new MAC, a new port or a second rig is a config edit and
# not a change here. The only thing this file knows that the config does not is
# how to BUILD for each board — a target triple and a cargo feature — which is a
# fact about the repo rather than about a rig. Everything after the seconds
# argument is forwarded to the harness verbatim, so a new harness flag needs no
# change either.
#
# The bench phone's camera records the panel for the whole run, automatically —
# see `tools/panel-video.sh`. A display bug is usually a question about *time*
# ("when did it appear", "does it tear"), and the run that would answer it is
# over before anyone thinks to photograph it. So the evidence is taken every
# time and thrown away when it is not needed, rather than the other way round.
# `PANEL_VIDEO=0` turns it off; no phone attached is a warning, not a failure.
#
#   HIL_BOARD      board name in hil.toml            (default: the board kind)
#   HIL_RIG        rig name in hil.toml              (default: its default_rig)
#   DEMO_FEATURES  cargo features for the example build (default: ex-<kind>)
#   PANEL_VIDEO    0 to skip recording the panel     (default: record)
#   DEMO_ENSURE    0 to skip --ensure-image          (default: ensure)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

KIND="${1:-}"
BIN="${2:-}"
if [ -z "$KIND" ] || [ -z "$BIN" ]; then
    echo "usage: $0 <cores3|fire27> <example> [seconds] [extra esp32-hil flags...]" >&2
    exit 2
fi
shift 2

# How to build for each board. The one board-specific thing here, kept as a
# table so adding a third is a line rather than another copy of this file.
case "$KIND" in
    cores3) TARGET=xtensa-esp32s3-none-elf ;;
    fire27) TARGET=xtensa-esp32-none-elf ;;
    *)
        echo "$0: unknown board kind '$KIND' (expected cores3 or fire27)" >&2
        exit 2
        ;;
esac

SECS=15
if [ $# -gt 0 ] && [[ "$1" =~ ^[0-9]+$ ]]; then
    SECS="$1"
    shift
fi

BOARD="${HIL_BOARD:-$KIND}"
# `ex-<kind>` is the board aggregate the examples need — see the `ex-*` block in
# the root Cargo.toml. `required-features` can only gate an example, never turn
# anything on, so the feature set is always named here.
FEATURES="${DEMO_FEATURES:-ex-$KIND}"

# `--no-default-features` for both boards: the library has no defaults, and a
# build whose feature set depends on a default is a build that changes meaning
# when that default moves.
#
# Build chatter goes to stderr, so `$(tools/demo-run.sh …)` still captures only
# what the harness itself puts on stdout.
cargo build --release --manifest-path "$root/Cargo.toml" \
    --no-default-features --features "$FEATURES" \
    --target "$TARGET" --example "$BIN" >&2

# ── Panel video, for the whole run ────────────────────────────────
# Started BEFORE the harness, so the recording covers the flash and the reset
# rather than only the capture window — first-pixel timing lives in exactly that
# gap. The time limit is a ceiling and not a duration: a write costs ~40 s
# before the capture even begins, and the recorder is stopped the moment the
# run returns.
#
# Best-effort by design. No phone, or a phone another rig is using, must not
# fail a serial run that never needed the camera — panel-video.sh says so on
# stderr and exits, and the `kill` below then has nothing to do.
VIDEO_PID=""
if [ "${PANEL_VIDEO:-1}" != "0" ]; then
    "$root/tools/panel-video.sh" $((SECS + 180)) "$root/work/hil/$KIND-$BIN-panel.mp4" >&2 &
    VIDEO_PID=$!
fi

# `exec` is gone deliberately: the recorder has to be stopped on the way out,
# and an exec'd process never comes back to do it. Runs on every path — normal
# exit, error, and Ctrl-C — because a trap that only fires on success is the
# leak it was meant to prevent.
stop_video() {
    if [ -n "$VIDEO_PID" ]; then
        # SIGTERM, never -9: scrcpy finalises the mp4 on a clean signal, and a
        # SIGKILLed recording is a file with no index that nothing will play.
        kill -TERM "$VIDEO_PID" 2>/dev/null || true
        wait "$VIDEO_PID" 2>/dev/null || true
    fi
}
# Explicit codes on the signal paths: a handler that just returns would let the
# script fall off its end and report success for a run somebody interrupted.
trap 'stop_video; exit 130' INT
trap 'stop_video; exit 143' TERM
trap stop_video EXIT

# `DEMO_ENSURE=0` drops `--ensure-image`, leaving reset + capture.
#
# It exists because asking for the identity COSTS the boot: the harness resets,
# reads the identity, and only then opens the capture window — so a line the
# board printed before that read finished is never inside the window. On a
# CoreS3 ~1 s of USB enumeration hides this; on a Fire27, which is talking at
# 0.0 s, a boot-once line like `input caps:` is missed every time.
#
# So a run that must ASSERT a boot line is two runs: settle the image in the
# default mode, then observe a clean boot in this one. `tools/hil-smoke.sh`
# does exactly that. The harness resets unconditionally, so the capture here
# always starts from a fresh boot.
ENSURE=(--ensure-image "$root/target/$TARGET/release/examples/$BIN")
[ "${DEMO_ENSURE:-1}" != "0" ] || ENSURE=()

HIL=${ESP32_HIL:-esp32-hil}
command -v "$HIL" >/dev/null || {
    echo "$0: no $HIL: install esp32-hil from esp32-platform, or point \$ESP32_HIL at it" >&2
    exit 1
}
"$HIL" --out "$root/work/hil" \
    --board "$BOARD" ${HIL_RIG:+--rig "$HIL_RIG"} \
    "${ENSURE[@]}" \
    --capture "$SECS" "$@"
