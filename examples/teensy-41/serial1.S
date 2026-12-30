// SPDX-License-Identifier: MIT
// Simulation only. The RT1062 profile enters the FlexSPI IVT directly.
.syntax unified
.thumb
.text
.space 0x1000
.word 0x432000d1, reset, 0, 0, 0, 0x60001000, 0, 0
.global reset
.thumb_func
reset:
    ldr r0, =0x40198000  // Serial1 = LPUART6
    mov r1, #(1 << 19)
    str r1, [r0, #0x18]  // CTRL.TE
    movs r2, #'O'
    bl putc
    movs r2, #'K'
    bl putc
    movs r2, #10
    bl putc
1:  b 1b

putc:
    ldr r1, [r0, #0x14]  // STAT.TDRE
    tst r1, #(1 << 23)
    beq putc
    str r2, [r0, #0x1c]  // DATA
    bx lr
