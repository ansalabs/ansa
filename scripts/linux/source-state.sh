#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
export LC_ALL=C
printf 'source_sha256='
find . -type d \( -name target -o -name node_modules -o -name .git \) -prune -o -type f -print0 |
    sort -z | xargs -0 -r sha256sum | sha256sum | cut -d ' ' -f1
