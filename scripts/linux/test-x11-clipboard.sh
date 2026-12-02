#!/usr/bin/env bash
# Runs each pending X11 clipboard fixture on its own disposable display.
set -eu
. "$(dirname "$0")/common.sh"
require cargo Xvfb xauth xprop

cd "$ROOT"
unset WAYLAND_DISPLAY WAYLAND_SOCKET || true

run_fixture() {
    name=$1
    log="$LOG_DIR/clipboard-$name.log"
    echo "== $name on a disposable display (log: $log) =="
    if env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_SESSION_TYPE=x11 \
        xvfb-run -a --server-args="-screen 0 1280x800x24 -nolisten tcp" \
        cargo test -p ansa-clipboard --lib --locked "$name" -- --ignored --nocapture \
        >"$log" 2>&1; then
        tail -n 5 "$log"
    else
        tail -n 40 "$log" >&2
        return 1
    fi
}

run_fixture native_x11_replay_round_trip
run_fixture native_x11_paste_restores_unless_replaced
echo "X11 clipboard fixtures passed."
