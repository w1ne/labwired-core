#!/usr/bin/env bash
set -euo pipefail
repo_root="$(git rev-parse --show-toplevel)"
cd "${repo_root}"
examples/adafruit-feather-esp32s3/ci/verify-fixture.sh
cargo build -q -p labwired-cli
