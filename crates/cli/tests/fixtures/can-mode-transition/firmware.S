/* arm-none-eabi-gcc -nostdlib -mcpu=cortex-m33 -mthumb
 * -Wl,-Ttext=0x08000000 -Wl,--build-id=none -Wl,-e,reset
 * Define FD for FDF and OFF_BUS to request in monitor mode. */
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
#ifdef OFF_BUS
    movs r1, #32          /* monitor mode: off the bus */
#else
    movs r1, #0
#endif
    str r1, [r0]
    ldr r0, =0x4000ae78  /* TX element 0 */
    ldr r1, =0x0c840000
    str r1, [r0]
#ifdef FD
    ldr r1, =0x00280000  /* FDF, DLC 8 */
#else
    ldr r1, =0x00080000  /* classic, DLC 8 */
#endif
    str r1, [r0, #4]
    ldr r0, =0x4000a4cc  /* TXBAR */
    movs r1, #1
    str r1, [r0]
    ldr r0, =0x4000a418  /* enter INIT before the round boundary */
    str r1, [r0]
1:  b 1b
