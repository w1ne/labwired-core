/* RV32F hardware floating point smoke for the CH32V307VCT6 (QingKe V4F).
 *
 * Every line printed on USART1 is the IEEE 754 bit pattern of a
 * single-precision result, or an integer derived from one. The same file
 * builds for the host (cc -O2 -ffp-contract=off fpu_math.c), where the
 * compiler's own IEEE arithmetic gives the reference output: see
 * build-ch32fun-examples.sh, which writes it to fpu_math.expected.
 *
 * On the target, ch32fun supplies the QingKe V4 startup (mstatus.FS on) and
 * the vector table. The SysTick handler does floating point of its own
 * while main is in the middle of a float loop, so a result here also depends
 * on the handler prologue saving and restoring the f registers it uses.
 */
#include <stdint.h>
#include <string.h>

static void put_char(char c);

static void put_text(const char *text) {
    while (*text != '\0') {
        put_char(*text++);
    }
}

static void put_hex(const char *name, uint32_t value) {
    put_text(name);
    put_char('=');
    for (int shift = 28; shift >= 0; shift -= 4) {
        put_char("0123456789abcdef"[(value >> shift) & 0xF]);
    }
    put_text("\r\n");
}

static uint32_t bits(float value) {
    uint32_t raw;
    memcpy(&raw, &value, sizeof raw);
    return raw;
}

#define TICKS 16u

static volatile uint32_t ticks;
static volatile float tick_acc = 1.0f;

/* The work of one SysTick interrupt: fmul, fadd, fdiv on the f registers. */
static void tick_work(void) {
    float n = (float)(ticks + 1u);
    tick_acc = tick_acc * 1.0625f + n / 3.0f;
    ticks = ticks + 1u;
}

static void wait_for_ticks(void);

/* Nilakantha series for pi: fcvt.s.w, fmul, fdiv, fadd, fsub. */
static float series_pi(int terms) {
    float pi = 3.0f;
    float sign = 4.0f;
    for (int k = 1; k <= terms; ++k) {
        float n = (float)(2 * k);
        pi += sign / (n * (n + 1.0f) * (n + 2.0f));
        sign = -sign;
    }
    return pi;
}

/* First-order low-pass over a sawtooth: the classic sensor filter. */
static float low_pass(int steps) {
    float y = 0.0f;
    for (int i = 0; i < steps; ++i) {
        float x = (float)(i % 17) * 0.25f - 2.0f;
        y = 0.875f * y + 0.125f * x;
    }
    return y;
}

int main(void);

static void run(void) {
    volatile float two = 2.0f, three = 3.0f, tenth = 0.1f, big = 3.0e38f;
    volatile float tiny = 1.0e-38f, neg = -7.75f, zero = 0.0f;

    put_hex("pi", bits(series_pi(2000)));
    put_hex("lowpass", bits(low_pass(500)));
    put_hex("sqrt2", bits(__builtin_sqrtf(two)));
    put_hex("third", bits(two / three - 1.0f / three));
    put_hex("fma", bits(__builtin_fmaf(tenth, three, -0.3f)));
    put_hex("fnmsub", bits(-__builtin_fmaf(tenth, three, -0.3f)));
    put_hex("overflow", bits(big * two));
    put_hex("subnormal", bits(tiny * tenth * tenth));
    put_hex("divzero", bits(neg / zero));
    put_hex("nan", bits(zero / zero) & 0x7fffffffu);
    put_hex("min", bits(__builtin_fminf(neg, two)));
    put_hex("max", bits(__builtin_fmaxf(neg, two)));
    put_hex("abs", bits(__builtin_fabsf(neg)));
    put_hex("copysign", bits(__builtin_copysignf(three, neg)));
    put_hex("trunc", (uint32_t)(int32_t)(neg * 1000.0f / three));
    put_hex("unsigned", (uint32_t)(big / 1.0e29f));
    put_hex("compare", (uint32_t)((neg < two) | ((two <= two) << 1) |
                                  ((tenth == three) << 2) |
                                  ((zero / zero != zero / zero) << 3)));
    put_hex("u2f", bits((float)0xfffffe7fu));

    wait_for_ticks();
    put_hex("ticks", ticks);
    put_hex("tickacc", bits(tick_acc));
    /* Run again after the interrupts: the main-context result must not move. */
    put_hex("pi2", bits(series_pi(2000)));
    put_text("FPU_DONE\r\n");
}

#ifdef __riscv

#include "ch32fun.h"

static void put_char(char c) {
    while ((USART1->STATR & USART_FLAG_TXE) == 0) {
    }
    USART1->DATAR = (uint8_t)c;
}

void SysTick_Handler(void) __attribute__((interrupt));
void SysTick_Handler(void) {
    SysTick->CMP += DELAY_MS_TIME;
    SysTick->SR = 0;
    if (ticks < TICKS) {
        tick_work();
    } else {
        SysTick->CTLR &= ~SYSTICK_CTLR_STIE;
    }
}

/* Keep the f registers busy while the 16 interrupts arrive. */
static void wait_for_ticks(void) {
    volatile float spin = 1.0f;
    SysTick->CTLR = 0;
    SysTick->CMP = DELAY_MS_TIME - 1;
    SysTick->CNT = 0;
    /* HCLK/8, the clock ch32fun's DELAY_MS_TIME assumes: one tick per ms. */
    SysTick->CTLR = SYSTICK_CTLR_STE | SYSTICK_CTLR_STIE;
    NVIC_EnableIRQ(SysTick_IRQn);
    float a = 1.0f, b = 0.5f, c = 0.25f, d = 0.125f;
    while (ticks < TICKS) {
        a = a * spin;
        b = b * spin;
        c = c * spin;
        d = d * spin;
    }
    put_hex("spin", bits(a + b + c + d));
}

int main(void) {
    SystemInit();
    funGpioInitAll();

    /* USART1 default pads: PA9 TX. 144 MHz / 115200. */
    funPinMode(PA9, GPIO_CFGLR_OUT_10Mhz_AF_PP);
    RCC->APB2PCENR |= RCC_APB2Periph_USART1;
    USART1->BRR = 0x04E2u;
    USART1->CTLR1 = USART_Mode_Tx | CTLR1_UE_Set;

    run();

    while ((USART1->STATR & USART_FLAG_TC) == 0) {
    }
    for (;;) {
    }
}

#else

#include <stdio.h>

static void put_char(char c) {
    if (c != '\r') {
        putchar(c);
    }
}

static void wait_for_ticks(void) {
    while (ticks < TICKS) {
        tick_work();
    }
    put_hex("spin", bits(1.0f + 0.5f + 0.25f + 0.125f));
}

int main(void) {
    run();
    return 0;
}

#endif
