#!/usr/bin/env bash
set -euo pipefail
repo_root="$(git rev-parse --show-toplevel)"
cd "${repo_root}"
out_dir="out/boards/adafruit-feather-esp32s3"
CARGO_BUILD_RUSTC_WRAPPER='' scripts/onboarding_smoke.sh \
  --target-id adafruit-feather-esp32s3-rgb \
  --prebuilt-firmware tests/fixtures/tier1/adafruit-feather-esp32s3-rgb.elf \
  --script examples/adafruit-feather-esp32s3/rgb-smoke.yaml \
  --system configs/systems/adafruit-feather-esp32s3-4m.yaml \
  --out-dir "${out_dir}"
python3 examples/adafruit-feather-esp32s3/ci/verify-rgb-evidence.py \
  "${out_dir}/simulation-output/result.json"
