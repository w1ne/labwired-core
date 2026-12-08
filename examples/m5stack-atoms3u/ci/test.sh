#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
out_dir="${1:-out/boards/m5stack-atoms3u}"
system="configs/systems/m5stack-atoms3u.yaml"
script="examples/m5stack-atoms3u/smoke.yaml"
firmware="tests/fixtures/tier1/m5stack-atoms3u.elf"
mkdir -p "$out_dir"

examples/m5stack-atoms3u/ci/verify-fixture.sh
scripts/onboarding_smoke.sh \
  --target-id m5stack-atoms3u \
  --prebuilt-firmware "$firmware" \
  --script "$script" \
  --system "$system" \
  --out-dir "$out_dir"
python3 examples/m5stack-atom-lite/ci/verify-pixel.py \
  positive "$out_dir/simulation-output/result.json"

# Negative control: the same firmware with the LED input moved to G36.
# The smoke runner reads the system from the script, so both are temporary.
negative_system="$(mktemp configs/systems/.atoms3u-negative.XXXXXX)"
negative_script="$(mktemp examples/m5stack-atoms3u/.negative-smoke.XXXXXX)"
trap 'rm -f "$negative_system" "$negative_script"' EXIT
sed 's/data_pin: "GPIO35"/data_pin: "GPIO36"/' "$system" >"$negative_system"
sed "s#m5stack-atoms3u.yaml#$(basename "$negative_system")#" \
  "$script" >"$negative_script"
scripts/onboarding_smoke.sh \
  --target-id m5stack-atoms3u-negative \
  --prebuilt-firmware "$firmware" \
  --script "$negative_script" \
  --system "$negative_system" \
  --out-dir "$out_dir/negative"
python3 examples/m5stack-atom-lite/ci/verify-pixel.py \
  negative "$out_dir/negative/simulation-output/result.json"
