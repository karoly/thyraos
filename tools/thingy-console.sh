#!/usr/bin/env bash
#
# thingy-console.sh: open the Nordic Thingy:53 console.
#
# The Thingy has no UART; its console is SEGGER RTT carried over the SWD
# debug probe. This starts a J-Link RTT-telnet session and bridges the
# terminal to it, so `flashid`, `ls /dev`, `mount flash0`, etc. work as
# on a serial console. Ctrl-C quits and tears the J-Link session down.
#
# Overridable via environment:
#   THINGY_JLINK_SN    external J-Link EDU serial   (default 260114899)
#   THINGY_DEVICE      target device               (default NRF5340_XXAA_APP)
#   THINGY_RTT_PORT    local RTT telnet port        (default 19021)
#
# The serial is required because the XMC's on-board J-Link is usually on
# USB too, and J-Link cannot otherwise choose between the two probes.
#
set -uo pipefail

SN="${THINGY_JLINK_SN:-260114899}"
DEVICE="${THINGY_DEVICE:-NRF5340_XXAA_APP}"
PORT="${THINGY_RTT_PORT:-19021}"
SPEED=4000

command -v JLinkExe >/dev/null 2>&1 || { echo "JLinkExe not found on PATH" >&2; exit 1; }

CMD="$(mktemp -t thingy-rtt-cmd)"
LOG="$(mktemp -t thingy-rtt-log)"
cat > "$CMD" <<EOF
si SWD
speed $SPEED
device $DEVICE
connect
r
g
sleep 3600000
qc
EOF

JLINK_PID=""
OLD_STTY="$(stty -g 2>/dev/null || true)"
cleanup() {
    [ -n "$OLD_STTY" ] && stty "$OLD_STTY" 2>/dev/null || true
    [ -n "$JLINK_PID" ] && kill "$JLINK_PID" 2>/dev/null || true
    rm -f "$CMD" "$LOG"
    echo
}
trap cleanup EXIT INT TERM

echo "Thingy:53 console: RTT over SWD (probe $SN, $DEVICE, ${SPEED} kHz). No baud."
echo "Starting J-Link session..."
JLinkExe -NoGui 1 -SelectEmuBySN "$SN" -RTTTelnetPort "$PORT" -AutoConnect 1 \
    -device "$DEVICE" -if SWD -speed "$SPEED" -CommandFile "$CMD" >"$LOG" 2>&1 &
JLINK_PID=$!

printf 'Waiting for RTT on localhost:%s ' "$PORT"
for _ in $(seq 1 40); do
    if nc -z localhost "$PORT" >/dev/null 2>&1; then echo "up."; break; fi
    if ! kill -0 "$JLINK_PID" 2>/dev/null; then
        echo; echo "J-Link session exited early:" >&2; tail -8 "$LOG" >&2; exit 1
    fi
    printf '.'; sleep 0.5
done

echo "Connected. Ctrl-C to quit."
echo "(Attaching resets the app core, so the banner reprints each time.)"
echo "----------------------------------------------------------------------"
# Char-at-a-time with no local echo, so the on-target line editor and tab
# completion work and the shell's own echo is the only one; `isig` stays
# on so Ctrl-C still quits the helper rather than reaching the target.
stty -echo -icanon isig min 1 time 0 2>/dev/null || true
# Nudge a prompt, then bridge the tty to the RTT telnet both ways.
{ printf '\r'; cat; } | nc localhost "$PORT"
