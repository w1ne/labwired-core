#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
firmware_dir="$repo_root/examples/esp32s2-devkitc-1-n8r2/firmware"
fixture="$repo_root/tests/fixtures/esp32s2-devkitc-1-n8r2-rgb.elf"
compiler="${CC:-$HOME/.platformio/packages/toolchain-xtensa-esp-elf/bin/xtensa-esp32s2-elf-gcc}"

if [[ ! -x "$compiler" ]]; then
    echo "Xtensa ESP32-S2 GCC not found at $compiler; install the Espressif Xtensa toolchain or set CC." >&2
    exit 1
fi

"$compiler" -mabi=call0 -mlongcalls -ffreestanding -fno-builtin \
    -fno-stack-protector -Os -Wall -Wextra -nostdlib -nostartfiles \
    -Wl,--gc-sections -Wl,-T,"$firmware_dir/esp32s2.ld" \
    "$firmware_dir/rgb.c" -o "$fixture"

echo "Built ESP32-S2 DevKitC-1 RGB fixture: $fixture"
sha256sum "$fixture"
