#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
out_dir="${1:-out/boards/adafruit-qtpy-esp32s3}"
system="configs/systems/adafruit-qtpy-esp32s3.yaml"
script="examples/adafruit-qtpy-esp32s3/smoke.yaml"
firmware="tests/fixtures/tier1/adafruit-qtpy-esp32s3.elf"
mkdir -p "$out_dir"

examples/adafruit-qtpy-esp32s3/ci/verify-fixture.sh
scripts/onboarding_smoke.sh \
  --target-id adafruit-qtpy-esp32s3 \
  --prebuilt-firmware "$firmware" \
  --script "$script" \
  --system "$system" \
  --out-dir "$out_dir"
python3 examples/m5stack-atom-lite/ci/verify-pixel.py \
  positive "$out_dir/simulation-output/result.json"

# Negative control: the same firmware with the breakout moved to the Wire
# pads (SDA GPIO7, SCL GPIO6) and the LED input moved to GPIO38. The I2C1
# model must NACK the unrouted sensor and no pixel may decode.
negative_system="$(mktemp configs/systems/.qtpy-s3-negative.XXXXXX)"
negative_script="$(mktemp examples/adafruit-qtpy-esp32s3/.negative-smoke.XXXXXX)"
trap 'rm -f "$negative_system" "$negative_script"' EXIT
sed -e 's/data_pin: "GPIO39"/data_pin: "GPIO38"/' \
  -e 's/sda: "GPIO41"/sda: "GPIO7"/' -e 's/scl: "GPIO40"/scl: "GPIO6"/' \
  "$system" >"$negative_system"
sed -e "s#adafruit-qtpy-esp32s3.yaml#$(basename "$negative_system")#" \
  -e '/uart_contains/d' "$script" >"$negative_script"
cat >>"$negative_script" <<'YAML'
  - uart_contains: "QTPY_S3_BME280_I2C_ERROR"
  - uart_contains: "QTPY_S3_NEOPIXEL_GPIO39_TX_DONE"
YAML
scripts/onboarding_smoke.sh \
  --target-id adafruit-qtpy-esp32s3-negative \
  --prebuilt-firmware "$firmware" \
  --script "$negative_script" \
  --system "$negative_system" \
  --out-dir "$out_dir/negative"
python3 examples/m5stack-atom-lite/ci/verify-pixel.py \
  negative "$out_dir/negative/simulation-output/result.json"
