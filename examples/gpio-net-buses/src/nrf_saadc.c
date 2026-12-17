/* SPDX-License-Identifier: MIT
 * nRF52840. Record AIN3 conversion changes in SRAM via single-sample EasyDMA. */
#include "nrf52.h"

__attribute__((section(".vectors"), used))
const uintptr_t vectors[16] = {0x20040000u, (uintptr_t)reset,
    (uintptr_t)default_handler, (uintptr_t)default_handler};

#define SAADC(off) REG(0x40007000u + (off))

void reset(void) {
    SAADC(0x510) = 4;          /* CH0.PSELP = AIN3 */
    SAADC(0x518) = 0x20000;    /* gain 1/6, internal 600 mV reference */
    SAADC(0x5F0) = 2;          /* 12 bits */
    SAADC(0x62C) = (uint32_t)RXBUF;
    SAADC(0x630) = 1;
    SAADC(0x500) = 1;          /* ENABLE */
    RESULT[0] = 0;
    unsigned last = ~0u, changes = 0;
    for (;;) {
        SAADC(0x100) = 0;      /* clear STARTED and END */
        SAADC(0x104) = 0;
        SAADC(0x000) = 1;      /* START */
        while (!SAADC(0x100)) {}
        SAADC(0x004) = 1;      /* SAMPLE */
        while (!SAADC(0x104)) {}
        unsigned value = *(volatile uint16_t *)RXBUF;
        if (value != last) {
            if (changes < 4) RESULT[2 + changes] = value;
            RESULT[1] = ++changes;
            last = value;
        }
        RESULT[0]++;
    }
}
