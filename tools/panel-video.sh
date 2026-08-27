#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Record the bench phone's CAMERA — the one pointed at the boards' panels — to a
# video file, or grab a single frame from it.
#
#   tools/panel-video.sh                      # 20 s -> work/hil/panel-<stamp>.mp4
#   tools/panel-video.sh 45
#   tools/panel-video.sh 45 work/hil/gamma-after.mp4
#   tools/panel-video.sh --still              # one frame -> work/hil/panel-<stamp>.png
#   tools/panel-video.sh --still work/hil/before.png
#
# `tools/demo-run.sh` starts this on its own for every run, so a visual test
# leaves visual evidence without anyone remembering to ask (`PANEL_VIDEO=0`
# turns that off). Run it directly when you want a clip that is not tied to a
# demo run — an A/B of two firmware builds, say.
#
# WHY video and not only stills: a still answers "what is on the panel", and
# most display questions are really "when" — how long until the first pixel,
# does it tear, does it flicker, which frame did that appear on. Those are not
# visible in a photograph, and re-photographing until you catch the moment is
# how an afternoon disappears.
#
# The phone's colours are NOT trustworthy for judging a panel; camera white
# balance and the encoder both move them. Use this to see behaviour, and judge
# colour by eye on the glass.
#
#   PANEL_CAMERA_SIZE  capture size            (default: 1920x1080)
#   PANEL_CAMERA_ID    which camera            (default: scrcpy's choice, "0")
#   PANEL_ORIENTATION  0|90|180|270|flip…      (default: none — see below)
#   PANEL_PHONE        adb serial              (default: the only device attached)
#   PANEL_VIDEO=0      make demo-run.sh skip recording entirely
#
# Orientation: the phone usually sits rotated relative to the boards, so the
# raw capture is sideways. That is cosmetic and deliberately not corrected by
# default — rotating re-encodes, and the file is evidence. Pass
# PANEL_ORIENTATION=90 (or ffmpeg's `transpose`) when a human has to look at it.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

SECS=20
STILL=0
OUT=""

while [ $# -gt 0 ]; do
    case "$1" in
        --still) STILL=1; shift ;;
        -h|--help) sed -n '3,40p' "$0"; exit 0 ;;
        ''|*[!0-9]*) OUT="$1"; shift ;;
        *) SECS="$1"; shift ;;
    esac
done

# A still is a short recording with one frame lifted out of it, so it needs a
# capture long enough for the camera to settle on exposure — the first frames
# out of a cold camera are visibly darker.
if [ "$STILL" = 1 ]; then
    SECS=3
fi

stamp="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -z "$OUT" ]; then
    OUT="$root/work/hil/panel-$stamp$([ "$STILL" = 1 ] && echo .png || echo .mp4)"
fi
mkdir -p "$(dirname "$OUT")"

# Exported, not just used: scrcpy shells out to adb itself, and it must use the
# SAME one this script just asked about the device with. It otherwise prefers an
# adb sitting next to its own binary, which on this image is deliberately absent
# (see .devcontainer/Dockerfile — two adb versions fight over the server).
export ADB="${ADB:-adb}"

# Refuse clearly rather than letting scrcpy fail three layers down. Exit 3 is
# distinct on purpose: demo-run.sh reads it as "no phone, carry on with the
# run", where any other failure is worth a louder complaint.
serials="$("$ADB" devices | awk 'NR>1 && $2 == "device" { print $1 }')"
if [ -z "$serials" ]; then
    echo "panel-video: no phone attached (adb sees no device) — no panel video for this run." >&2
    echo "panel-video: plug the bench phone in, or set PANEL_VIDEO=0 to stop asking." >&2
    exit 3
fi

# A still records to a scratch clip and keeps one frame of it; a video records
# straight to the destination. One variable rather than rewriting the argument
# afterwards, which is the kind of string surgery that breaks on a path with a
# space in it.
target="$OUT"
if [ "$STILL" = 1 ]; then
    target="$(mktemp -t panel-still-XXXXXX.mp4)"
    trap 'rm -f "$target"' EXIT
fi

args=(
    --video-source=camera
    --camera-size="${PANEL_CAMERA_SIZE:-1920x1080}"
    --no-audio
    # --no-window, NOT --no-playback: the latter still tries to create a window
    # and dies with "Could not create window: No available video device" in a
    # container with no X or Wayland. Measured, not guessed.
    --no-window
    # Nothing here should be able to touch the phone: this is a camera, and a
    # stray click on a shared bench device is a surprise nobody needs.
    --no-control
    --time-limit="$SECS"
    --record="$target"
)
if [ -n "${PANEL_CAMERA_ID:-}" ]; then args+=(--camera-id="$PANEL_CAMERA_ID"); fi
if [ -n "${PANEL_ORIENTATION:-}" ]; then args+=(--capture-orientation="$PANEL_ORIENTATION"); fi
if [ -n "${PANEL_PHONE:-}" ]; then args+=(--serial="$PANEL_PHONE"); fi

if [ "$STILL" = 1 ]; then
    scrcpy "${args[@]}" >&2
    # The LAST frame, not the first: exposure has settled by then.
    ffmpeg -v error -y -sseof -0.5 -i "$target" -frames:v 1 "$OUT"
    echo "$OUT"
    exit 0
fi

# `exec` so the caller's kill lands on scrcpy itself rather than on a shell that
# would leave it orphaned. scrcpy finalises the mp4 on SIGTERM — verified on the
# bench: an interrupted recording still probes as a complete file with a valid
# duration, so stopping one early costs nothing but the tail.
echo "panel-video: recording -> $OUT" >&2
exec scrcpy "${args[@]}"
