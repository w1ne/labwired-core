#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
arm-none-eabi-gcc -mcpu=cortex-m3 -mthumb -Os -ffreestanding -fno-builtin -nostdlib -Wl,-T,link.ld -Wl,--build-id=none -Wall -Wextra -Werror main.c -o cc2538-mixed.elf
