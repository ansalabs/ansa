#!/usr/bin/env bash
# Native XTest delivery and independent WM readback against the actual desktop binary.
set -euo pipefail
if [ "${1:-}" != "--session" ]; then
    . "$(dirname "$0")/common.sh"
    require cargo xvfb-run dbus-run-session openbox xterm xdotool xprop xwininfo timeout
    cd "$ROOT"
    cargo build --locked -p ansa-desktop
    echo "Launcher fixture: $LOG_DIR/launcher.log"
    timeout --kill-after=5s 75s \
        xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' \
        dbus-run-session -- bash "$0" --session "$LOG_DIR" 2>&1 | tee "$LOG_DIR/launcher.log"
    exit
fi

unset WAYLAND_DISPLAY WAYLAND_SOCKET
run_dir=$2
export XDG_SESSION_TYPE=x11
export ANSA_DATA_DIR="$run_dir/profile"
export XDG_CONFIG_HOME="$run_dir/config"
export XDG_CACHE_HOME="$run_dir/cache"
export LIBGL_ALWAYS_SOFTWARE=1
icd=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)
if [ -n "$icd" ]; then
    export VK_DRIVER_FILES=$icd
fi

pids=()
cleanup() {
    for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
    wait || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

await() {
    local description=$1
    shift
    for _ in $(seq 1 120); do
        if "$@"; then return; fi
        sleep 0.1
    done
    echo "Timed out: $description" >&2
    xprop -root _NET_ACTIVE_WINDOW _NET_CLIENT_LIST >&2 || true
    xprop -id "$(xdotool getactivewindow)" WM_CLASS WM_NAME >&2 || true
    tail -n 40 "$run_dir"/ansa.log "$run_dir"/openbox.log "$run_dir"/target.log >&2 || true
    return 1
}

active_is() { [ "$(xdotool getactivewindow 2>/dev/null)" = "$1" ]; }
viewable() { xwininfo -id "$1" 2>/dev/null | grep -q 'Map State: IsViewable'; }
hidden() { xwininfo -id "$1" 2>/dev/null | grep -q 'Map State: IsUnMapped'; }
wm_ready() { xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id #'; }
find_target() {
    target=$(xdotool search --limit 1 --onlyvisible --class '^AnsaLifecycleTarget$' 2>/dev/null)
}
find_launcher() {
    launcher=$(xdotool search --onlyvisible --class '^dev\.ansa\.launcher$' 2>/dev/null)
}
same_launcher() {
    [ "$(xdotool search --class '^dev\.ansa\.launcher$' 2>/dev/null)" = "$launcher" ]
}
left_half() {
    xwininfo -id "$target" | awk '
        /Absolute upper-left X:/ { x=$NF }
        /Absolute upper-left Y:/ { y=$NF }
        /Width:/ { w=$NF }
        /Height:/ { h=$NF }
        END { exit !(x >= 0 && x <= 8 && y >= 0 && y <= 32 &&
                     w >= 628 && w <= 648 && h >= 760 && h <= 800) }
    '
}
closed() { ! kill -0 "$app" 2>/dev/null; }
desktop_is() { xprop -root _NET_CURRENT_DESKTOP | grep -Eq " = $1$"; }
target_desktop_is() { xprop -id "$target" _NET_WM_DESKTOP | grep -Eq " = $1$"; }
search_command() {
    xdotool key ctrl+a BackSpace
    xdotool type --delay 45 "$1"
    xdotool key Return
}

openbox --sm-disable >"$2/openbox.log" 2>&1 &
pids+=("$!")
await 'Openbox startup' wm_ready
xterm -class AnsaLifecycleTarget -title 'ANSA lifecycle target' -geometry 52x18+730+100 \
    -e sleep 80 >"$run_dir/target.log" 2>&1 &
pids+=("$!")
await 'test-owned XTerm' find_target
./target/debug/ansa-desktop >"$2/ansa.log" 2>&1 &
app=$!
pids+=("$app")
await 'ANSA mapped' find_launcher
xdotool windowactivate "$launcher"
await 'ANSA focused at startup' active_is "$launcher"

# First Escape from the initial root is a real hide, with the WM free to
# focus its previous client. Every later invocation captures the test target.
xdotool key Escape
await 'root Escape hides launcher' hidden "$launcher"
xdotool windowactivate "$target"
await 'target focused' active_is "$target"
xdotool key ctrl+space
await 'shortcut maps retained launcher' viewable "$launcher"
await 'shortcut focuses launcher' active_is "$launcher"
same_launcher
xdotool key Escape
await 'Escape unmaps launcher' hidden "$launcher"
await 'Escape restores target focus' active_is "$target"

xdotool key ctrl+space
await 'shortcut reuses launcher' active_is "$launcher"
same_launcher
xdotool key ctrl+space
await 'shortcut toggles launcher off' hidden "$launcher"
await 'toggle restores target focus' active_is "$target"

xdotool key ctrl+space
await 'launcher focused for window command' active_is "$launcher"
xdotool type --delay 35 'Left Half'
xdotool key Return
await 'Left Half unmaps launcher' hidden "$launcher"
await 'Left Half changes target geometry' left_half
await 'target is foreground after placement' active_is "$target"
same_launcher
xwininfo -id "$target" | grep -E 'Absolute upper-left|Width:|Height:'

xdotool key ctrl+space
await 'launcher reopened for nested settings' active_is "$launcher"
xdotool key --repeat 30 BackSpace
xdotool type --delay 35 'Window Management Settings'
xdotool key Return
sleep 0.2
xdotool key Escape
sleep 0.2
viewable "$launcher"
active_is "$launcher"
xdotool key Escape
sleep 0.2
viewable "$launcher"
active_is "$launcher"
xdotool key Escape
await 'root Escape after leaving settings' hidden "$launcher"
await 'target restored after leaving settings' active_is "$target"

xdotool key ctrl+space
await 'launcher reopened to minimize target' active_is "$launcher"
xdotool key --repeat 40 BackSpace
xdotool type --delay 35 'Minimize Window'
xdotool key Return
await 'launcher hidden for Minimize Window' hidden "$launcher"
await 'target remains minimized' hidden "$target"

xdotool windowactivate "$target"
await 'target restored for workspace placement' active_is "$target"
await 'Openbox starts on the first workspace' desktop_is 0
xdotool key ctrl+space
await 'launcher opened for workspace move' active_is "$launcher"
search_command 'Move Window to Workspace'
sleep 0.3
xdotool key Down Return
await 'named workspace picker moves the captured window' target_desktop_is 1
await 'workspace move dismisses launcher' hidden "$launcher"
await 'workspace move leaves current workspace unchanged' desktop_is 0

xdotool key ctrl+space
await 'launcher opened for workspace switch' active_is "$launcher"
search_command 'Switch to Workspace'
sleep 0.3
xdotool key Down Return
await 'named workspace picker switches the desktop' desktop_is 1
await 'launcher dismissed after workspace switch' hidden "$launcher"

xdotool key ctrl+space
await 'retained launcher opened on the new workspace' active_is "$launcher"
desktop_is 1
same_launcher
search_command 'Switch Windows'
sleep 0.3
xdotool key ctrl+k
sleep 0.3
xdotool type --delay 45 'Move Window to Workspace'
xdotool key Return
sleep 0.3
xdotool key Return
await 'contextual workspace picker moves the chosen window' target_desktop_is 0
await 'contextual move leaves current workspace unchanged' desktop_is 1

xdotool key ctrl+space
await 'launcher reopened for Previous Workspace' active_is "$launcher"
xdotool key Escape
sleep 0.2
search_command 'Previous Workspace'
await 'Previous Workspace switches back' desktop_is 0
await 'Previous Workspace dismisses launcher' hidden "$launcher"

xdotool key ctrl+space
await 'launcher reopened for native close' active_is "$launcher"
xdotool key alt+F4
await 'application exits after WM close' closed
wait "$app"
echo "PASS: retained X11 launcher, XTest summon/toggle, nested Escape, focus, placement, workspace move/switch, and WM close"
