#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
dir="$root/examples/stm32h750zbt6-smoke/firmware"
out="${1:-$root/target/stm32h750zbt6.elf}"
mkdir -p "$(dirname "$out")"
arm-none-eabi-gcc -mcpu=cortex-m7 -pipe -mthumb -mfloat-abi=soft -Os \
  -ffreestanding -fno-builtin -fno-common -fdata-sections -ffunction-sections \
  -nostartfiles -nostdlib -Wl,--gc-sections -Wl,--build-id=none \
  -Wl,-T,"$dir/linker.ld" "$dir/main.c" -o "$out"
echo "firmware=$out"
sha256sum "$out"
