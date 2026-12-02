#!/usr/bin/env bash
# Build the real Linux desktop binary in this checkout.
set -eu
. "$(dirname "$0")/common.sh"
require cargo

cd "$ROOT"
echo "Building ansa-desktop for $(uname -srm) with $(rustc --version)"
cargo build --locked -p ansa-desktop "$@"
