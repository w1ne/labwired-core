/* H563 environment test: enable FDCAN and request one unsupported FD frame.
 * Build with: arm-none-eabi-gcc -nostdlib -mcpu=cortex-m33 -mthumb
 *   -Wl,-Ttext=0x08000000 -Wl,--build-id=none -Wl,-e,reset firmware.S -o sender.elf
 * Add -DRECEIVER to build receiver.elf. */
.syntax unified
.cpu cortex-m33
.thumb
.section .text
.word 0x20010000
.word reset + 1
.global reset
.thumb_func
reset:
    ldr r0, =0x44020ca0  /* RCC_APB1HENR */
    movs r1, #1
    lsls r1, r1, #9
    str r1, [r0]
    ldr r0, =0x4000a418  /* FDCAN_CCCR */
    movs r1, #0
    str r1, [r0]
#ifndef RECEIVER
    ldr r0, =0x4000ae78  /* TX element 0 */
    ldr r1, =0x0c840000 /* standard ID 0x321 */
    str r1, [r0]
    ldr r1, =0x00210000 /* FDF, DLC 1 */
    str r1, [r0, #4]
    movs r1, #0xa5
    str r1, [r0, #8]
    ldr r0, =0x4000a4cc  /* TXBAR */
    movs r1, #1
    str r1, [r0]
#endif
1:  b 1b
