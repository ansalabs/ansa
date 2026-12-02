#!/usr/bin/env bash
# GUI evidence: WSLg startup smoke plus an isolated X11 session with screenshots.
set -euo pipefail
run_gui_checks() {
    . "$(dirname "$0")/common.sh"
    require cargo xvfb-run openbox xdotool import python3 dbus-run-session timeout
    cd "$ROOT"
    cargo build --locked -p ansa-desktop
    SHOT_DIR=${ANSA_SCREENSHOT_DIR:-"$LOG_DIR/screens"}
    mkdir -p "$SHOT_DIR"
    chmod 700 "$SHOT_DIR" 2>/dev/null || true

    echo "== native startup smoke =="
    local smoke_failed=0 session=${XDG_SESSION_TYPE:-x11}
    if [ -n "${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-}" ]; then session=wayland; fi
    if [ -n "${DISPLAY:-}" ]; then
        if env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_SESSION_TYPE="$session" \
            python3 scripts/build/native_smoke.py --timeout 30 --artifact-dir "$LOG_DIR/host-x11" \
                >"$LOG_DIR/host-x11.log" 2>&1; then
            echo "PASS: host X11 rendering startup"
        else
            echo "FAIL: host X11 rendering startup; see $LOG_DIR/host-x11" >&2
            smoke_failed=1
        fi
    else
        echo "SKIP: no host DISPLAY"
    fi

    if [ -n "${WAYLAND_DISPLAY:-}" ]; then
        if python3 scripts/build/native_smoke.py --timeout 30 \
            --artifact-dir "$LOG_DIR/host-wayland" >"$LOG_DIR/host-wayland.log" 2>&1; then
            echo "PASS: host native Wayland rendering startup"
        elif grep -q '^ANSA cannot start the GPUI Wayland renderer: incompatible globals:' \
            "$LOG_DIR/host-wayland/startup.stderr.log"; then
            echo "UNSUPPORTED: host Wayland rejected by protocol preflight"
            cat "$LOG_DIR/host-wayland/startup.stderr.log"
        else
            echo "FAIL: host native Wayland startup; see $LOG_DIR/host-wayland" >&2
            smoke_failed=1
        fi
    else
        echo "SKIP: no host WAYLAND_DISPLAY"
    fi

    timeout --kill-after=5s 90s xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' \
        dbus-run-session -- bash "$0" --session "$LOG_DIR" "$SHOT_DIR"
    return "$smoke_failed"
}
if [ "${1:-}" != "--session" ]; then
    run_gui_checks
    exit
fi

echo "== isolated X11 GUI session =="
LOG_DIR=$2
SHOT_DIR=$3
LOG="$LOG_DIR/x11-gui.log"
unset WAYLAND_DISPLAY WAYLAND_SOCKET
export XDG_SESSION_TYPE=x11
trap 'exit 130' INT
trap 'exit 143' TERM

openbox --sm-disable >"$LOG" 2>&1 &
OPENBOX_PID=$!
sleep 0.5

export ANSA_DATA_DIR="$LOG_DIR/profile"
export XDG_CONFIG_HOME="$LOG_DIR/config"
export XDG_CACHE_HOME="$LOG_DIR/cache"

export LIBGL_ALWAYS_SOFTWARE=1
ICD=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit 2>/dev/null || true)
if [ -n "$ICD" ]; then
    export VK_ICD_FILENAMES=$ICD
    export VK_DRIVER_FILES=$ICD
fi

./target/debug/ansa-desktop >>"$LOG" 2>&1 &
APP_PID=$!
cleanup() {
    kill "$APP_PID" "$OPENBOX_PID" 2>/dev/null || true
    wait "$APP_PID" "$OPENBOX_PID" 2>/dev/null || true
}
trap cleanup EXIT

WINDOW=""
for _ in $(seq 1 200); do
    WINDOW=$(xdotool search --limit 1 --onlyvisible --class '^dev\.ansa\.launcher$' 2>/dev/null || true)
    [ -n "$WINDOW" ] && break
    sleep 0.1
done
if [ -z "$WINDOW" ]; then
    echo "ANSA did not open its window; log follows" >&2
    tail -n 40 "$LOG" >&2
    exit 1
fi
echo "ANSA window $WINDOW"
xdotool windowactivate --sync "$WINDOW"
sleep 1

shot() {
    if [ "$(xdotool getactivewindow)" != "$WINDOW" ]; then
        echo "Launcher lost focus before screenshot $1" >&2
        return 1
    fi
    import -window root "$SHOT_DIR/$1.png"
}

shot 01-launcher
clear_query() { xdotool key --repeat 60 BackSpace; sleep 0.2; }
search() { clear_query; xdotool type --delay 25 "$1"; sleep 0.8; }
leave_view() { xdotool key Escape; sleep 0.3; }

search "snippet"
shot 02-snippets
leave_view
search "script"
shot 03-scripts
leave_view
search "clipboard"
shot 04-clipboard-history
leave_view
search "window management"
shot 05-window-management
leave_view
search "settings"
shot 06-settings-result
xdotool key Return
sleep 1
shot 07-settings
leave_view

# Native Linux application discovery: the catalog must contain installed
# XDG desktop entries, not Windows interoperability shortcuts.
if command -v xterm >/dev/null 2>&1; then
    search "xterm"
    shot 08-linux-app-discovery
fi

echo "Screenshots: $SHOT_DIR"
ls -l "$SHOT_DIR"
