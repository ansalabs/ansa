#!/usr/bin/env bash
# Linux workspace gates: formatting, Clippy and the full test suite.
set -eu
. "$(dirname "$0")/common.sh"
require cargo rustfmt

cd "$ROOT"
echo "== rustfmt =="
cargo fmt --all -- --check 2>&1 | tee "$LOG_DIR/fmt.log"
echo "== clippy =="
cargo clippy --workspace --all-targets --locked -- -D warnings 2>&1 | tee "$LOG_DIR/clippy.log"
echo "== workspace tests =="
cargo test --workspace --locked "$@" 2>&1 | tee "$LOG_DIR/workspace.log"
