#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail
cd "$(dirname "$0")"
build() {
  arm-none-eabi-gcc -nostdlib -mcpu="$2" -mthumb -D"$3" \
    -Wl,--build-id=none,-s,-N,-e,reset,-Ttext,"$4" led.S \
    -o "../../tests/fixtures/board-smoke/$1.elf"
}
build stm32c031c6 cortex-m0plus C031 0x08000000
build stm32h753zi cortex-m7 H753 0x08000000
build mimxrt1062-teensy41 cortex-m7 TEENSY41 0x60000000
