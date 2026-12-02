#!/usr/bin/env bash
# Shared helpers for the Linux/WSL native test scripts. Source only.
set -euo pipefail

ROOT=$(CDPATH= cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
LOG_BASE=${ANSA_LINUX_LOG_DIR:-"$ROOT/target/linux-test-logs"}
mkdir -p "$LOG_BASE"
LOG_DIR=$(mktemp -d "$LOG_BASE/run-XXXXXXXX")
bash "$ROOT/scripts/linux/source-state.sh" | tee "$LOG_DIR/source-state.log"
echo "Native run logs: $LOG_DIR"

require() {
    for tool in "$@"; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "missing required command: $tool" >&2
            exit 2
        fi
    done
}
