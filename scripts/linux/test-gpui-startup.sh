#!/usr/bin/env bash
# Fresh, bounded processes; compare product and bare GPUI on each renderer.
set -euo pipefail
if [ "${1:-}" != "--suite" ]; then
    . "$(dirname "$0")/common.sh"
    require cargo timeout xvfb-run openbox python3 xprop xdpyinfo
    cd "$ROOT"
    cargo build --locked -p ansa-desktop
    cargo build --locked -p ansa-ui-gpui --example gpui_startup_probe
    status=0
    if [ -n "${DISPLAY:-}" ]; then
        bash "$0" --suite "$LOG_DIR/host-default" --activate || status=1
        icd=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)
        if [ -n "$icd" ]; then
            export VK_DRIVER_FILES=$icd LIBGL_ALWAYS_SOFTWARE=1
            bash "$0" --suite "$LOG_DIR/host-lavapipe" --activate || status=1
        else
            echo "SKIP: Vulkan lavapipe ICD unavailable"
        fi
    else
        echo "SKIP: host X11 display unavailable"
    fi
    xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' \
        bash "$0" --suite "$LOG_DIR/xvfb" --openbox --activate || status=1
    exit "$status"
fi

dir=$2
shift 2
mkdir -p "$dir"
unset WAYLAND_DISPLAY WAYLAND_SOCKET
export XDG_SESSION_TYPE=x11
if [ "${1:-}" = "--openbox" ]; then
    shift
    openbox --sm-disable >"$dir/openbox.log" 2>&1 &
    wm=$!
    trap 'kill "$wm" 2>/dev/null || true; wait "$wm" 2>/dev/null || true' EXIT
    for _ in $(seq 1 100); do
        if xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id #'; then break; fi
        sleep 0.05
    done
fi

status=0
if command -v xrandr >/dev/null 2>&1; then
    timeout 5s xrandr --current >"$dir/xrandr.log" 2>&1 || true
fi
timeout 5s xdpyinfo >"$dir/xdpyinfo.log" 2>&1 || true
for style in default launcher launcher-with-title; do
    options=("$@")
    if [ "$style" != default ]; then options+=(--launcher-window); fi
    if [ "$style" = launcher-with-title ]; then options+=(--set-title); fi
    for attempt in 1 2; do
        probe_log="$dir/gpui-$style-$attempt.log"
        if timeout --kill-after=2s 15s env VK_LOADER_DEBUG=driver \
            target/debug/examples/gpui_startup_probe "${options[@]}" >"$probe_log" 2>&1 &&
            grep -Fxq 'GPUI probe: two frame callbacks reached' "$probe_log"; then
            echo "PASS: $probe_log"
        else
            echo "FAIL: $probe_log" >&2
            status=1
        fi
    done
done
for attempt in 1 2; do
    if VK_LOADER_DEBUG=driver python3 scripts/build/native_smoke.py --timeout 15 \
        --artifact-dir "$dir/ansa-$attempt" >"$dir/ansa-$attempt.log" 2>&1; then
        echo "PASS: $dir/ansa-$attempt"
    else
        echo "FAIL: $dir/ansa-$attempt" >&2
        status=1
    fi
done
exit "$status"
