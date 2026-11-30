#!/usr/bin/env bash
# Run the UART + onboard RGB LED board smoke and check the decoded pixel.
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
exec examples/esp32s2-devkitc-1-n8r2/ci/test-rgb.sh
