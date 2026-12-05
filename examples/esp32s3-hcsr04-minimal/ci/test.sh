#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "${repo_root}"

examples/esp32s3-hcsr04-minimal/ci/verify-fixture.sh
RUSTC_WRAPPER='' cargo test -p labwired-cli --test esp32s3_hcsr04_minimal
