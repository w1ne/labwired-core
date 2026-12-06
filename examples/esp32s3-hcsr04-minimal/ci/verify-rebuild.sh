#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
committed_dir="${repo_root}/tests/fixtures/esp32s3-hcsr04-minimal"
rebuilt_dir="$(mktemp -d)"
trap 'rm -rf "${rebuilt_dir}"' EXIT

# Exercise clean and rebuild with no previously installed packages.
export PLATFORMIO_PACKAGES_DIR="${rebuilt_dir}/packages"
"${repo_root}/examples/esp32s3-hcsr04-minimal/ci/build-firmware.sh" "${rebuilt_dir}"
for artifact in firmware.elf partitions.bin MANIFEST.json; do
  if ! cmp "${committed_dir}/${artifact}" "${rebuilt_dir}/${artifact}"; then
    echo "Rebuilt ${artifact} differs from the committed fixture" >&2
    exit 1
  fi
  echo "Rebuilt ${artifact} matches the committed fixture"
done
