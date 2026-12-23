/* SPDX-License-Identifier: MIT
 * Capture the observed range of both analog inputs using SAR1 one-shots at
 * 12 dB attenuation, the only setting that spans the 3.3 V DAC range. */
#include "esp32c.h"

int main(void) {
    delay_us(20);
    RESULT[0] = RESULT[2] = 4095;
    for (;;) {
        for (unsigned ch = 0; ch < 2; ++ch) {
            REG(0x60040020u) = (1u << 31) | (1u << 29) | (ch << 25) | (3u << 23);
            while (!(REG(0x60040044u) & (1u << 31))) {}
            unsigned value = REG(0x6004002cu) & 4095;
            REG(0x6004004cu) = 1u << 31;
            if (value < RESULT[2*ch]) RESULT[2*ch] = value;
            if (value > RESULT[2*ch+1]) RESULT[2*ch+1] = value;
        }
        RESULT[4]++;
    }
}
