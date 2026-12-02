#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
out_dir="${1:-out/boards/lilygo-t-display-esp32}"
firmware="tests/fixtures/tier1/lilygo-t-display-esp32.elf"
system="configs/systems/lilygo-t-display-esp32.yaml"
cli="${LABWIRED_BIN:-target/debug/labwired}"
mkdir -p "$out_dir"

examples/lilygo-t-display-esp32/ci/verify-fixture.sh
scripts/onboarding_smoke.sh \
  --target-id lilygo-t-display-esp32 \
  --prebuilt-firmware "$firmware" \
  --script examples/lilygo-t-display-esp32/smoke.yaml \
  --system "$system" \
  --out-dir "$out_dir"

"$cli" run \
  --chip configs/chips/esp32.yaml \
  --system "$system" \
  --firmware "$firmware" \
  --max-steps 12000000 \
  --display-out "$out_dir/display.ppm" \
  >"$out_dir/display-run.log" 2>&1
grep -q "^T_DISPLAY_ST7789_PIXELS_OK$" "$out_dir/display-run.log"
python3 examples/lilygo-t-display-esp32/ci/verify-display.py \
  positive "$out_dir/display.ppm"

negative_system="$(mktemp configs/systems/.t-display-negative.XXXXXX)"
trap 'rm -f "$negative_system"' EXIT
sed 's/dc_pin: "GPIO16"/dc_pin: "GPIO17"/' "$system" >"$negative_system"
"$cli" run \
  --chip configs/chips/esp32.yaml \
  --system "$negative_system" \
  --firmware "$firmware" \
  --max-steps 12000000 \
  --display-out "$out_dir/negative.ppm" \
  >"$out_dir/negative-run.log" 2>&1
grep -q "^T_DISPLAY_ST7789_PIXELS_OK$" "$out_dir/negative-run.log"
python3 examples/lilygo-t-display-esp32/ci/verify-display.py \
  negative "$out_dir/negative.ppm"
