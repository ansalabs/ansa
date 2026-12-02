#!/usr/bin/env bash
# Native EWMH Window Management fixtures: Xvfb + Openbox + test-owned clients.
set -euo pipefail
if [ "${1:-}" != "--session" ]; then
    . "$(dirname "$0")/common.sh"
    require cargo xvfb-run openbox xprop timeout
    cd "$ROOT"
    LOG="$LOG_DIR/x11-window-management.log"
    cargo build --locked -p ansa-platform-api --features x11-test-window --example x11_test_window 2>&1 | tee "$LOG"
    exec timeout --kill-after=5s 120s \
        xvfb-run -a -s '-screen 0 1600x1000x24 -nolisten tcp' bash "$0" --session "$LOG"
fi
unset WAYLAND_DISPLAY WAYLAND_SOCKET
export XDG_SESSION_TYPE=x11
LOG=$2
openbox --sm-disable >>"$LOG" 2>&1 &
OPENBOX_PID=$!
trap 'kill "$OPENBOX_PID" 2>/dev/null || true; wait "$OPENBOX_PID" 2>/dev/null || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
echo "Starting Openbox on $DISPLAY (log: $LOG)"
wm_ready() { xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id #'; }
for _ in $(seq 1 100); do
    wm_ready && break
    sleep 0.05
done
wm_ready \
    || { echo "Openbox did not publish EWMH state" >&2; exit 1; }

echo "Supported EWMH atoms:"
xprop -root _NET_SUPPORTED | tr ',' '\n' | grep -E \
    '_NET_(CLIENT_LIST|ACTIVE_WINDOW|MOVERESIZE_WINDOW|WM_STATE|WM_DESKTOP|NUMBER_OF_DESKTOPS|WORKAREA|FRAME_EXTENTS)' \
    | sed -n '1,20s/^/  /p'

cargo test -p ansa-platform-api --test window_management_x11 --locked \
    --features x11-test-window -- --ignored --test-threads=1 --nocapture 2>&1 | tee -a "$LOG"
