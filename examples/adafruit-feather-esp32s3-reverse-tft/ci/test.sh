#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
out_dir="${1:-out/boards/adafruit-feather-esp32s3-reverse-tft}"
firmware="tests/fixtures/tier1/adafruit-feather-esp32s3-reverse-tft.elf"
system="configs/systems/adafruit-feather-esp32s3-reverse-tft.yaml"
cli="${LABWIRED_BIN:-target/debug/labwired}"
mkdir -p "$out_dir"

examples/adafruit-feather-esp32s3-reverse-tft/ci/verify-fixture.sh
scripts/onboarding_smoke.sh \
  --target-id adafruit-feather-esp32s3-reverse-tft \
  --prebuilt-firmware "$firmware" \
  --script examples/adafruit-feather-esp32s3-reverse-tft/smoke.yaml \
  --system "$system" \
  --out-dir "$out_dir"

"$cli" run \
  --chip configs/chips/esp32s3-feather-4m.yaml \
  --system "$system" \
  --firmware "$firmware" \
  --max-steps 12000000 \
  --stop-on FEATHER_S3_REVERSE_TFT_PIXELS_OK \
  --display-out "$out_dir/display.ppm" \
  >"$out_dir/display-run.log" 2>&1
grep -q FEATHER_S3_REVERSE_TFT_PIXELS_OK "$out_dir/display-run.log"
python3 examples/adafruit-feather-esp32s3-reverse-tft/ci/verify-display.py \
  positive "$out_dir/display.ppm"

negative_system="$(mktemp configs/systems/.reverse-tft-negative.XXXXXX)"
trap 'rm -f "$negative_system"' EXIT
sed 's/dc_pin: "GPIO39"/dc_pin: "GPIO4"/' "$system" >"$negative_system"
"$cli" run \
  --chip configs/chips/esp32s3-feather-4m.yaml \
  --system "$negative_system" \
  --firmware "$firmware" \
  --max-steps 12000000 \
  --stop-on FEATHER_S3_REVERSE_TFT_PIXELS_OK \
  --display-out "$out_dir/negative.ppm" \
  >"$out_dir/negative-run.log" 2>&1
grep -q FEATHER_S3_REVERSE_TFT_PIXELS_OK "$out_dir/negative-run.log"
python3 examples/adafruit-feather-esp32s3-reverse-tft/ci/verify-display.py \
  negative "$out_dir/negative.ppm"
