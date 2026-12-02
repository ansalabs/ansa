#!/usr/bin/env bash
# Unix process supervision: real /bin/sh scripts, cancellation and descendants.
set -eu
. "$(dirname "$0")/common.sh"
require cargo sh

cd "$ROOT"
echo "== ansa-scripts =="
cargo test -p ansa-scripts --locked "$@"
