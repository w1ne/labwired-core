/* SPDX-License-Identifier: MIT
 * Software SPI and I2C controller. Record pad reads in SRAM, including
 * unselected clocks, address failures, and bytes returned on each bus. */
#include "g0.h"
#ifndef FIRST_ADDR
#define FIRST_ADDR 0x42
#endif

__attribute__((section(".vectors"), used))
const uintptr_t vectors[16] = {0x20009000u, (uintptr_t)reset,
    (uintptr_t)default_handler, (uintptr_t)default_handler};

#define A_IN REG(0x50000010u)
#define B_IN REG(0x50000410u)
#define B_SET REG(0x50000418u)
enum { PWM = 1, CS = 2, SCK = 32, MISO = 64, MOSI = 128, SCL = 64, SDA = 128 };

static unsigned spi(unsigned tx) {
    unsigned rx = 0;
    for (unsigned mask = 128; mask; mask >>= 1) {
        GPIOA_BSRR = tx & mask ? MOSI : MOSI << 16;
        delay(10);
        GPIOA_BSRR = SCK;
        delay(10);
        rx = (rx << 1) | !!(A_IN & MISO);
        GPIOA_BSRR = SCK << 16;
        delay(10);
    }
    return rx;
}

static void line(unsigned pin, unsigned high) {
    B_SET = high ? pin : pin << 16;
    delay(10);
    if (pin == SCL && high) {
        while (!(B_IN & SCL)) {} /* respect clock stretch */
        delay(10);
    }
}

static void start(void) {
    line(SDA, 1); line(SCL, 1); line(SDA, 0); line(SCL, 0);
}

static void stop(void) {
    line(SDA, 0); line(SCL, 1); line(SDA, 1);
}

static unsigned bit(unsigned out) {
    line(SDA, out); line(SCL, 1);
    unsigned in = !!(B_IN & SDA);
    line(SCL, 0);
    return in;
}

static unsigned write_byte(unsigned tx) {
    for (unsigned mask = 128; mask; mask >>= 1) bit(tx & mask);
    return bit(1); /* ninth bit, 1 = NACK */
}

static unsigned read_byte(unsigned nack) {
    unsigned rx = 0;
    for (unsigned i = 0; i < 8; ++i) rx = (rx << 1) | bit(1);
    bit(nack);
    return rx;
}

void reset(void) {
    RCC_IOPENR |= 3;
    RCC_APBENR1 |= 1u << 29;
    REG(0x40007408u) = 1024; /* DAC1 DHR12R1 */
    REG(0x40007400u) = 1;    /* EN1 */
    GPIOA_BSRR = CS;
    set_mode(&GPIOA_MODER, 0, 1);
    set_mode(&GPIOA_MODER, 1, 1);
    set_mode(&GPIOA_MODER, 5, 1);
    set_mode(&GPIOA_MODER, 6, 0);
    set_mode(&GPIOA_MODER, 7, 1);
    GPIOB_OTYPER |= SDA | SCL;
    B_SET = SDA | SCL;
    set_mode(&GPIOB_MODER, 6, 1);
    set_mode(&GPIOB_MODER, 7, 1);
    delay(400);
    for (unsigned i = 0; i < 10; ++i) {
        GPIOA_BSRR = PWM; delay(45);
        GPIOA_BSRR = PWM << 16; delay(135);
    }
    REG(0x40007408u) = 3072;
    RESULT[4] = spi(0xff); /* deliberately deselected */
    GPIOA_BSRR = CS << 16;
    delay(20);
    RESULT[0] = spi(0xa5); RESULT[1] = spi(0x3c);
    RESULT[2] = spi(0x5a); RESULT[3] = spi(0xc3);
    GPIOA_BSRR = CS;

    for (unsigned i = 0; i < 2; ++i) {
        unsigned addr = (i ? 0x43 : FIRST_ADDR) << 1;
        start();
        RESULT[5 + i] = write_byte(addr);
        if (!RESULT[5 + i]) {
            if (write_byte(0x10) || write_byte(0xde + i) || write_byte(0xad - i)) goto error;
            stop();
            start();
            if (write_byte(addr) || write_byte(0x10)) goto error;
            start(); /* repeated START */
            if (write_byte(addr | 1)) goto error;
            RESULT[8 + i*2] = read_byte(0);
            RESULT[9 + i*2] = read_byte(1);
        }
        stop();
    }
    start(); RESULT[7] = write_byte(0x50 << 1); stop();
    RESULT[12] = 1; /* finished, address results are in words 5..7 */
    for (;;) __asm__ volatile("wfi");
error:
    stop();
    RESULT[12] = 2;
    for (;;) __asm__ volatile("wfi");
}
