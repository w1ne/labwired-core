# LabWired - Firmware Simulation Platform
# SPDX-License-Identifier: MIT
#
# Rebuild from the repository root using binutils-xtensa-lx106 2.41:
# xtensa-lx106-elf-as -o /tmp/uart.o examples/esp8266-uart-smoke/uart.S
# xtensa-lx106-elf-ld -n -s -Ttext=0x40100000 -e _start -o tests/fixtures/esp8266-uart-smoke.elf /tmp/uart.o
#
# LX106 IRAM entry. Write "OK\n" directly to UART0's TX FIFO, then spin.
.text
.align 4
uart0: .word 0x60000000
.global _start
_start:
    l32r a2, uart0
    movi a3, 79
    s32i a3, a2, 0
    movi a3, 75
    s32i a3, a2, 0
    movi a3, 10
    s32i a3, a2, 0
1:  j 1b
