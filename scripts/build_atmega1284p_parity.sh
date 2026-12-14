#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

cd "$(dirname "$0")/.."
fixture=tests/fixtures/avr/atmega1284p-parity
flags=(-mmcu=atmega1284p -Os -Wall -Wextra -Werror)
"${AVR_CC:-avr-gcc}" "${flags[@]}" "$fixture.c" -o "$fixture.elf"
"${AVR_CC:-avr-gcc}" "${flags[@]}" -DWRONG_PORT "$fixture.c" -o "$fixture-wrong-port.elf"
