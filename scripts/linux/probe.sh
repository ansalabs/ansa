#!/usr/bin/env bash
# Records the Linux runtime this checkout was tested on.
set -eu
. "$(dirname "$0")/common.sh"

echo "distribution: $(. /etc/os-release && echo "$PRETTY_NAME")"
echo "kernel: $(uname -srm)"
echo "rust: $(rustc --version 2>/dev/null || echo missing)"
echo "cargo: $(cargo --version 2>/dev/null || echo missing)"
echo "cc: $(cc --version 2>/dev/null | head -1 || echo missing)"
echo "clang: $(clang --version 2>/dev/null | head -1 || echo missing)"
echo "pkg-config: $(pkg-config --version 2>/dev/null || echo missing)"
echo "sqlite: $(sqlite3 --version 2>/dev/null || echo missing)"
echo "memory: $(awk '/MemTotal/ {printf "%.1f GiB", $2/1048576}' /proc/meminfo)"
echo "cpus: $(nproc)"
echo "disk: $(df -h / | awk 'NR==2 {print $4" free on "$6}')"
echo "wsl: $(cat /proc/sys/kernel/osrelease)"
for tool in Xvfb openbox xauth xprop xdpyinfo xdotool wmctrl wayland-info sway dbus-run-session gnome-keyring-daemon; do
    printf '%-24s %s\n' "$tool" "$(command -v "$tool" 2>/dev/null || echo missing)"
done
