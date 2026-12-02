#!/usr/bin/env bash
# Probes Wayland support in this session, then runs nested-compositor fixtures
# when the required binaries are present. Never substitutes XWayland.
set -eu
. "$(dirname "$0")/common.sh"

cd "$ROOT"
echo "== Wayland environment =="
echo "WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-<unset>}"
echo "WAYLAND_SOCKET=${WAYLAND_SOCKET:-<unset>}"
echo "XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-<unset>}"
if command -v wayland-info >/dev/null 2>&1 && [ -n "${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-}" ]; then
    wayland-info >"$LOG_DIR/wayland-info.log" 2>&1 || true
    grep -E 'interface:|name:' "$LOG_DIR/wayland-info.log" | head -40 || true
    echo "-- data control / foreign toplevel --"
    grep -E 'data_control|foreign_toplevel|wl_seat|wl_output' "$LOG_DIR/wayland-info.log" || true
else
    echo "wayland-info or a Wayland display is unavailable; skipping protocol probe"
fi

if command -v sway >/dev/null 2>&1; then
    echo "== nested headless Sway =="
    require cargo timeout python3 dbus-run-session foot
    runtime=$(mktemp -d /tmp/ansa-sway-XXXXXX)
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1 \
        XDG_RUNTIME_DIR="$runtime" sway --unsupported-gpu -d >"$LOG_DIR/sway.log" 2>&1 &
    SWAY_PID=$!
    cleanup() {
        kill "$SWAY_PID" 2>/dev/null || true
        wait "$SWAY_PID" 2>/dev/null || true
        rm -rf "$runtime"
    }
    trap cleanup EXIT INT TERM
    for _ in $(seq 1 100); do
        SOCKET=$(find "$runtime" -maxdepth 1 -type s -name 'wayland-*' -print -quit)
        [ -n "$SOCKET" ] && break
        sleep 0.05
    done
    if [ -z "$SOCKET" ]; then
        echo "nested Sway did not create a Wayland socket; see $LOG_DIR/sway.log" >&2
        exit 1
    fi
    export XDG_RUNTIME_DIR="$runtime"
    export WAYLAND_DISPLAY=$(basename "$SOCKET")
    export XDG_SESSION_TYPE=wayland
    unset DISPLAY WAYLAND_SOCKET || true
    export SWAYSOCK=$(ls "$runtime"/sway-ipc.* 2>/dev/null | head -1 || true)
    echo "SWAYSOCK=${SWAYSOCK:-<unset>}"
    if command -v wayland-info >/dev/null 2>&1; then
        wayland-info >"$LOG_DIR/wayland-info-nested.log" 2>&1 || true
        grep -E 'interface:|data_control|foreign_toplevel|wl_seat' "$LOG_DIR/wayland-info-nested.log" | head -30 || true
    fi
    cargo test -p ansa-clipboard --lib --locked native_wayland_replay_round_trip -- \
        --ignored --nocapture 2>&1 | tee -a "$LOG_DIR/wayland-nested.log"

    echo "== Sway IPC window fixture =="
    cargo test -p ansa-platform-api --test window_management_wayland --locked \
        native_sway_ipc -- --ignored --nocapture 2>&1 | tee -a "$LOG_DIR/wayland-nested.log"

    echo "== wlr-foreign-toplevel window fixture =="
    unset SWAYSOCK
    cargo test -p ansa-platform-api --test window_management_wayland --locked \
        native_foreign_toplevel -- --ignored --nocapture 2>&1 | tee -a "$LOG_DIR/wayland-nested.log"

    echo "== nested Sway native GPUI startup =="
    cargo build --locked -p ansa-desktop
    icd=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)
    if [ -n "$icd" ]; then export VK_DRIVER_FILES=$icd; fi
    timeout --kill-after=2s 25s dbus-run-session -- \
        python3 scripts/build/native_smoke.py --timeout 20 \
            --artifact-dir "$LOG_DIR/sway-gpui" 2>&1 | tee "$LOG_DIR/sway-gpui.log"
else
    echo "sway is not installed; nested compositor fixtures skipped"
    echo "install with: sudo apt-get install -y sway swaybg foot"
fi
