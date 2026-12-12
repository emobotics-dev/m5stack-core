#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Run `examples/wifi_pair.rs` on BOTH boards at once: CoreS3 beacons a soft-AP,
# Fire27 joins it, and each side must report the other.
#
#   tools/hil-wifi-pair.sh          # 45 s window
#   tools/hil-wifi-pair.sh 90
#
# This is the one case that cannot use `hil-smoke.sh`'s table, because that
# engine runs one board at a time and here neither board can pass alone:
#
#   CoreS3  must print  `wifi-pair: station joined`     <- only if Fire27 joined
#   Fire27  must print  `wifi-pair: associated with`    <- only if CoreS3 beaconed
#
# So it needs no external network and no credentials in the build — the two
# targets test each other's radio. `hil-smoke.sh --set pair` calls this.
#
#   PAIR_SECS      capture window per board            (default: 45)
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

SECS="${1:-${PAIR_SECS:-45}}"
FEATURES=ex-wifi-pair

# Which board plays which role, and the line that proves it. Kept together so
# adding a third board is a row, and so the roles cannot drift apart from the
# assertions that depend on them.
AP_BOARD=cores3
AP_UNTIL="wifi-pair: station joined"
STA_BOARD=fire27
STA_UNTIL="wifi-pair: associated with"

# ── Settle both images first, one at a time ──────────────────────────────────
# Sequentially, even though the boards lock independently: flashing is the part
# that saturates USB, and a write disturbed by a second write is the kind of
# failure that gets blamed on the radio afterwards.
#
# No panel video anywhere in here — neither role drives the display, and the
# bench phone has no lock, so two concurrent recorders would simply fail.
# Once: a missing harness fails here, not as two silent boards.
ESP32_HIL=$("$root/tools/demo-run.sh" --hil) || exit 1
export ESP32_HIL

echo "=== wifi-pair: settling images ==="
for pair in "$AP_BOARD" "$STA_BOARD"; do
    if ! PANEL_VIDEO=0 DEMO_FEATURES="ex-$pair,$FEATURES" \
        "$root/tools/demo-run.sh" "$pair" wifi_pair 1 >&2; then
        echo "wifi-pair: could not put wifi_pair on $pair" >&2
        exit 1
    fi
done

# ── Observe both at once ─────────────────────────────────────────────────────
# Concurrently, because each assertion depends on the other board being alive at
# the same moment. Both reset into a fresh boot (`DEMO_WRITE=0`); the station's
# runner retries association on its own, so the AP being a second late is fine.
echo "=== wifi-pair: running both boards for ${SECS}s ==="
ap_log="$root/work/hil/wifi-pair-$AP_BOARD.log"
sta_log="$root/work/hil/wifi-pair-$STA_BOARD.log"
mkdir -p "$root/work/hil"

PANEL_VIDEO=0 DEMO_WRITE=0 DEMO_FEATURES="ex-$AP_BOARD,$FEATURES" \
    "$root/tools/demo-run.sh" "$AP_BOARD" wifi_pair "$SECS" --until "$AP_UNTIL" \
    >"$ap_log" 2>&1 &
ap_pid=$!

PANEL_VIDEO=0 DEMO_WRITE=0 DEMO_FEATURES="ex-$STA_BOARD,$FEATURES" \
    "$root/tools/demo-run.sh" "$STA_BOARD" wifi_pair "$SECS" --until "$STA_UNTIL" \
    >"$sta_log" 2>&1 &
sta_pid=$!

# Wait for BOTH before reporting either: a failure on one side is usually
# explained by the other side's transcript, and killing the survivor early
# throws that away.
wait "$ap_pid"
ap_rc=$?
wait "$sta_pid"
sta_rc=$?

echo
echo "=== hil-wifi-pair ==="
for row in "$AP_BOARD:AP:$ap_rc:$ap_log:$AP_UNTIL" "$STA_BOARD:STA:$sta_rc:$sta_log:$STA_UNTIL"; do
    IFS=: read -r board role rc log until <<<"$row"
    if [ "$rc" -eq 0 ]; then
        echo "PASS  $board ($role)  $(grep -o 'matched — .*' "$log" | tail -1)"
    else
        echo "FAIL  $board ($role)  never printed: $until"
        echo "      transcript: $log"
    fi
done
echo

[ "$ap_rc" -eq 0 ] && [ "$sta_rc" -eq 0 ]
