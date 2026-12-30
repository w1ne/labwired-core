// SPDX-License-Identifier: MIT
// Direct ATON streaming epochs. No CPU inference or interrupt emulation.
#include <stdint.h>
#define REG(offset) (*(volatile uint32_t *)(0x580e0000u + (offset)))
#define INPUT 0x341c0100u
#define HIDDEN 0x341c0200u
#define OUTPUT 0x341c0300u
#define COUNT 256u
#define RAW8 ((8u << 16) | (1u << 8) | (1u << 2))
#ifndef WEIGHT
#define WEIGHT -3
#endif
#ifndef LINK
#define LINK 18u
#endif

static void layer(uint32_t x, uint32_t y, int16_t weight, int16_t bias, int relu) {
    // One raw frame, STRENG0 -> ARITH0.X -> STRENG1.
    REG(0x5008) = x;
    REG(0x6008) = y;
    REG(0x500c) = REG(0x600c) = COUNT;
    REG(0x5030) = REG(0x6030) = 6;
    REG(0x5034) = REG(0x6034) = 1;
    REG(0x1701c) = (uint16_t)weight | ((uint32_t)(uint16_t)bias << 16);
    REG(0x17034) = (1u << 12) | 1u;
    REG(0x4008 + 4*28) = 1u;
    REG(0x4008 + 4*1) = (LINK << 1) | 1u;
    REG(0x4000) = 1;
    // Signed one-byte scalar Ax+C, saturation and optional ReLU.
    REG(0x17000) = (1u << 26) | ((uint32_t)relu << 25) | (1u << 6) | 1u;
    REG(0x6000) = RAW8 | 8u | 1u;
    REG(0x5000) = RAW8 | 1u;
    while (!(REG(0x1008) & 2u)) {}
    REG(0x1010) = 3;
    REG(0x5000) = REG(0x6000) = REG(0x17000) = REG(0x4000) = 0;
}

void Reset_Handler(void) {
    for (unsigned i=0; i<COUNT; ++i)
        ((volatile uint8_t *)INPUT)[i] = i;
    *(volatile uint32_t *)0x56028a60 = 1u << 31;
    REG(0) = 1;
    REG(8) = REG(12) = REG(16) = UINT32_MAX;
    REG(0x2000) = REG(0x3000) = REG(0x1000) = 1;
    layer(INPUT, HIDDEN, WEIGHT, 17, 1);
    layer(HIDDEN, OUTPUT, 2, -91, 0);
    *(volatile uint32_t *)0x341c0000 = 0x600d0657;
    for (;;) {}
}

__attribute__((section(".isr_vector"), used))
const uintptr_t vectors[] = {0x34200000, (uintptr_t)Reset_Handler};
