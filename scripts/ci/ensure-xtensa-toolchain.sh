#!/usr/bin/env bash
# Resolve an Xtensa ESP GCC binary and print its path. Honour CC, then the
# PlatformIO toolchain-xtensa-esp-elf package; install that package when absent.
set -euo pipefail

binary="${1:?usage: ensure-xtensa-toolchain.sh <binary-name, e.g. xtensa-esp32s2-elf-gcc>}"

if [[ -n "${CC:-}" ]]; then
    if [[ -x "$CC" ]]; then
        echo "$CC"
        exit 0
    fi
    echo "CC is set to '$CC' but it is not executable; unset CC or point it at $binary." >&2
    exit 1
fi

compiler="$HOME/.platformio/packages/toolchain-xtensa-esp-elf/bin/$binary"
if [[ -x "$compiler" ]]; then
    echo "$compiler"
    exit 0
fi

# Same PlatformIO pin as .github/workflows/core-onboarding-smoke.yml.
# A private venv avoids PEP 668 refusals from the runner's system Python.
if ! command -v pio >/dev/null 2>&1; then
    venv="$HOME/.cache/labwired-platformio-venv"
    python3 -m venv "$venv" >&2
    "$venv/bin/python" -m pip install --quiet platformio==6.2.0 >&2
    export PATH="$venv/bin:$PATH"
fi
# Pin the version the committed tests/fixtures/esp32s2-*.elf were built with.
pio pkg install -g -t "platformio/toolchain-xtensa-esp-elf@14.2.0+20260121" >&2

if [[ -x "$compiler" ]]; then
    echo "$compiler"
    exit 0
fi

echo "Xtensa GCC '$binary' not found at $compiler after 'pio pkg install'; install the Espressif Xtensa toolchain or set CC." >&2
exit 1
