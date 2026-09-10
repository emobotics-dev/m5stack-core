#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Run a curated set of examples on real boards and say, per case, whether the
# board proved it worked.
#
#   tools/hil-smoke.sh                    # the `core` set, both boards
#   tools/hil-smoke.sh cores3             # one board
#   tools/hil-smoke.sh --set ui fire27    # a different set, one board
#   tools/hil-smoke.sh --set pair         # both boards at once: AP + station
#   tools/hil-smoke.sh --set all
#
# Each case names a line the board must print. That line becomes the harness's
# `--until`, which FAILS the run when it never arrives — so a case passes
# because the board said so, not because flashing returned 0. Choosing lines
# that only a working subsystem can emit is the whole design; a line a dead
# board could still print is worse than no case at all.
#
# Every case leaves a transcript and a panel video under `work/hil/`, so a
# failure is diagnosable afterwards rather than only reproducible.
#
#   SMOKE_SET      set to run                         (default: core)
#   PANEL_VIDEO    0 to skip recording the panel      (default: record)
#   WIFI_SSID      required by the `wifi` set; WIFI_PASSWORD alongside it
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# set | boards | example | seconds | extra features | line the board must print
#
# `boards` is `both` or one kind. Extra features are appended to the board
# aggregate `ex-<kind>`: `required-features` can only gate an example and never
# enable anything, so a gated example must name its feature here.
#
# Prefer a line the example REPEATS. `[psram] PASS (idle)` beats the one-shot
# `[psram] RESULT: PASS` twice over — it survives any window and it still
# encodes the verdict, because the failing build prints `FAIL` in that slot.
#
# KNOWN LIMIT — the `ui` cases cannot prove a picture. A serial line proves a
# task is alive, never that a pixel reached the glass: a CoreS3 shipped a
# BLACK panel while reporting `Display ready`, `app task alive:` and
# `fps=31 flush=32ops`, because the display's DC line was being overridden and
# the panel never left reset. Nothing on the wire could have caught it. So for
# `ui`, treat a PASS as "it did not hang" and **look at
# `work/hil/<board>-<example>-panel.mp4`** before believing the UI renders.
# `sd` asserts `[sd] mounted`, which no dead board can print: it requires card
# init, an MBR read and a FAT mount, all over SPI2 with the display sharing the
# bus — and the example interleaves 40 draw/read rounds BEFORE the mount, so
# reaching it proves the alternation worked. This is the one configuration a
# display-only or card-only test cannot reach, and its absence is what let a
# `min_async_transfer_size` change through 12/12 green while it broke SD init
# outright.
CASES="
core|both|display|20||input caps:
core|both|greyscale|20||greyscale: 32 neutral steps drawn
core|both|i2c_scan|25||I2C scan 0x08..0x77:
core|both|psram_split|25||[psram] PASS (idle)
core|both|multicore|25|ex-multicore|[APP core] tick
core|both|lvgl_threads|45|ex-lvgl|app task alive:
core|both|sd|45|ex-sd|[sd] mounted
ui|both|lvgl|45|ex-lvgl|Display initialized
wifi|both|wifi_sta|45||WiFi: got IP
"

SET="${SMOKE_SET:-core}"
BOARDS=""
while [ $# -gt 0 ]; do
    case "$1" in
        --set)
            SET="${2:-}"
            [ -n "$SET" ] || { echo "$0: --set needs a value" >&2; exit 2; }
            shift 2
            ;;
        cores3 | fire27)
            BOARDS="$BOARDS $1"
            shift
            ;;
        -h | --help)
            sed -n '3,23p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "$0: unexpected argument '$1' (boards: cores3 fire27; --set <name>)" >&2
            exit 2
            ;;
    esac
done
[ -n "$BOARDS" ] || BOARDS="cores3 fire27"

if [ "$SET" = wifi ]; then
    if [ -z "${WIFI_SSID:-}" ]; then
        echo "$0: the wifi set needs WIFI_SSID (and usually WIFI_PASSWORD) exported" >&2
        exit 2
    fi
fi

# The `pair` set is not a table case. It runs BOTH boards at once — CoreS3 as an
# access point, Fire27 as a station joining it — so neither can pass alone, and
# the one-board-at-a-time engine below cannot express it. Delegate.
if [ "$SET" = pair ]; then
    exec "$root/tools/hil-wifi-pair.sh"
fi

# One case = two runs, and the split is not incidental.
#
# Asking the harness for the identity costs the boot: it resets, reads the
# identity, and only THEN opens the capture window, so a line printed before
# that read finished is never inside it. A Fire27 is talking at 0.0 s and loses
# `input caps:` every time; a CoreS3 hides the same bug behind ~1 s of USB
# enumeration. Measured, not guessed — it is what made this set report 3 false
# failures on Fire27 alone while passing all five on CoreS3.
#
# So: SETTLE the image (identity read, flashing if needed, no assertion), then
# OBSERVE a clean boot with `DEMO_ENSURE=0`, where the harness's unconditional
# reset puts the whole boot inside the window. The video is recorded around the
# observing run, which is the one whose panel is worth watching.
run_case() {
    local board="$1" example="$2" secs="$3" features="$4" until="$5"

    PANEL_VIDEO=0 DEMO_FEATURES="$features" \
        "$root/tools/demo-run.sh" "$board" "$example" 1 >&2 || return 1

    DEMO_ENSURE=0 DEMO_FEATURES="$features" \
        "$root/tools/demo-run.sh" "$board" "$example" "$secs" --until "$until" >&2
}

pass=0
fail=0
results=""

for board in $BOARDS; do
    while IFS='|' read -r case_set case_boards example secs extra until; do
        [ -n "${example:-}" ] || continue
        [ "$SET" = all ] || [ "$case_set" = "$SET" ] || continue
        [ "$case_boards" = both ] || [ "$case_boards" = "$board" ] || continue

        features="ex-$board"
        [ -z "$extra" ] || features="$features,$extra"

        echo
        echo "=== $board / $example  (until: ${until}) ==="
        if run_case "$board" "$example" "$secs" "$features" "$until"; then
            results="$results
PASS  $board  $example"
            pass=$((pass + 1))
        else
            results="$results
FAIL  $board  $example   (never printed: $until)"
            fail=$((fail + 1))
        fi
    done <<EOF
$CASES
EOF
done

# `all` includes the two-board pair, which the table cannot hold.
if [ "$SET" = all ]; then
    echo
    if "$root/tools/hil-wifi-pair.sh"; then
        results="$results
PASS  cores3+fire27  wifi_pair"
        pass=$((pass + 1))
    else
        results="$results
FAIL  cores3+fire27  wifi_pair"
        fail=$((fail + 1))
    fi
fi

echo
echo "=== hil-smoke: set '$SET' on:$BOARDS ==="
echo "$results"
echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
