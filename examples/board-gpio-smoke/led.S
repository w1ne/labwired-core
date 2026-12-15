// SPDX-License-Identifier: MIT
// Minimal CPU-to-pad firmware. No HAL, host writes or simulated stimuli.
.syntax unified
.thumb
.section .text
#ifdef TEENSY41
// FlexSPI NOR IVT, IMXRT1060RM 9.7.1. The boot path reads the header and entry.
.space 0x1000
.word 0x402000d1, reset, 0, 0, 0, 0x60001000, 0, 0
#else
.word 0x20001000, reset
#endif
.global reset
.thumb_func
reset:
#ifdef TEENSY41
    // D13, GPIO7_IO03. GDIR at +4 and DR at +0.
    ldr r0, =0x42004000
    movs r1, #8
    str r1, [r0, #4]
#else
#ifdef C031
    // RM0490, RCC_IOPENR and PA5 (LD4).
    ldr r0, =0x40021034
    movs r1, #1
    ldr r2, =0x50000000
    movs r3, #32
    ldr r4, =0x400
#else
    // RM0433, RCC_AHB4ENR and PB0 (LD1).
    ldr r0, =0x580244e0
    movs r1, #2
    ldr r2, =0x58020400
    movs r3, #1
    movs r4, #1
#endif
    str r1, [r0]
    ldr r1, [r0]
    ldr r5, [r2]
    bics r5, r4
    lsls r6, r4, #1
    bics r5, r6
    orrs r5, r4
    str r5, [r2]
    mov r0, r2
    adds r0, #0x14
    mov r1, r3
#endif
    movs r2, #0
1:  str r1, [r0]
    nop
    str r2, [r0]
    b 1b
