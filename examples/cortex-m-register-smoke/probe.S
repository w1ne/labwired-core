/* SPDX-License-Identifier: MIT
 * Copy one device register to RAM. On MG22 write through the nonsecure
 * radio RAM alias first, then read the same word from its secure view.
 */
.syntax unified
.thumb
.section .isr_vector,"a"
.word 0x20008000
.word Reset_Handler
.text
.global Reset_Handler
.thumb_func
Reset_Handler:
#ifdef RADIO_ALIAS
    ldr r0, =0xb0000000
    ldr r1, =0x22abcdef
    str r1, [r0]
#endif
    ldr r0, =PROBE
    ldr r1, [r0]
    ldr r2, =0x20000000
    str r1, [r2]
    b .
