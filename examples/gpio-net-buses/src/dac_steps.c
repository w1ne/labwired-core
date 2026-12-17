/* SPDX-License-Identifier: MIT
 * STM32G071 DAC1_OUT2 on PA5. Leave OUT1 disabled for the broken wire test. */
#include "g0.h"

__attribute__((section(".vectors"), used))
const uintptr_t vectors[16] = {0x20009000u, (uintptr_t)reset,
    (uintptr_t)default_handler, (uintptr_t)default_handler};

#define DAC_CR      REG(0x40007400u)
#define DAC_DHR12R2 REG(0x40007414u)

void reset(void) {
    RCC_IOPENR |= 1;
    set_mode(&GPIOA_MODER, 5, 3); /* analog */
    RCC_APBENR1 |= 1u << 29;
    DAC_DHR12R2 = 0;
    DAC_CR = 1u << 16; /* EN2, no trigger */
    delay(600);
    DAC_DHR12R2 = 1024;
    delay(600);
    DAC_DHR12R2 = 3072;
    delay(600);
    DAC_CR = 0; /* release the pin while the output register is nonzero */
    RESULT[0] = 1;
    for (;;) __asm__ volatile("wfi");
}
