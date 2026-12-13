// SPDX-License-Identifier: MIT
// Exercise VALUE changing while EVENTS_VALRDY stays latched.
#include <stdint.h>
#define REG(a) (*(volatile uint32_t *)(a))
#define RNG 0x4000d000u
#define RESULT REG(0x2003ff00u)

void Reset(void) {
    REG(RNG + 0x000) = 1;
    for (unsigned i = 0; i < 10000 && !REG(RNG + 0x100); ++i) {}
    if (!REG(RNG + 0x100)) { RESULT = 0xbad00001u; for (;;) {} }
    uint32_t first = REG(RNG + 0x508);
#ifdef NEGATIVE_CONTROL
    REG(RNG + 0x004) = 1;
#endif
    for (unsigned i = 0; i < 10000; ++i) {
        if (REG(RNG + 0x508) != first) {
            RESULT = REG(RNG + 0x100) == 1 ? 0x600dcafeu : 0xbad00002u;
            for (;;) {}
        }
    }
    RESULT = 0xbad00003u;
    for (;;) {}
}
