#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

cd "$(dirname "$0")/.."
mkdir -p target/avr-tmp
export TMPDIR="$PWD/target/avr-tmp"
for mcu in atmega644p atmega168; do
    "${AVR_CC:-avr-gcc}" -mmcu="$mcu" -Os -Wall -Wextra -Werror \
        tests/fixtures/avr/mega-timer1-parity.c -o "tests/fixtures/avr/$mcu-parity.elf"
    "${AVR_CC:-avr-gcc}" -mmcu="$mcu" -Os -Wall -Wextra -Werror \
        tests/fixtures/avr/mega-buses.c -o "tests/fixtures/avr/$mcu-buses.elf"
done
