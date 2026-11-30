#!/usr/bin/env bash
# Build and run the committed S2 RGB smoke, then check the decoded pixel artifact.
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
EVIDENCE_DIR="${ESP32S2_RGB_EVIDENCE_DIR:-out/boards/esp32s2-devkitc-1-n8r2/rgb}"
scripts/onboarding_smoke.sh \
  --target-id esp32s2-devkitc-1-n8r2-rgb \
  --system configs/systems/esp32s2-devkitc-1-n8r2.yaml \
  --script examples/esp32s2-devkitc-1-n8r2/rgb-smoke.yaml \
  --out-dir "$EVIDENCE_DIR" \
  --firmware-build-script examples/esp32s2-devkitc-1-n8r2/build-rgb-firmware.sh
python3 examples/esp32s2-devkitc-1-n8r2/ci/verify-rgb-evidence.py \
  "$EVIDENCE_DIR/simulation-output/result.json" | tee "$EVIDENCE_DIR/logs/verify_rgb.log"
