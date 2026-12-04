#!/usr/bin/env bash
# Alias for the full UART + RGB board smoke.
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
exec examples/esp32s2-devkitc-1-n8r2/ci/test.sh
