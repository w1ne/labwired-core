#include <stdint.h>

#define UART0_FIFO (*(volatile uint32_t *)0x3f400000u)
#define GPIO_ENABLE_W1TS (*(volatile uint32_t *)0x3f404024u)
#define GPIO_FUNC18_OUT_SEL_CFG (*(volatile uint32_t *)0x3f40459cu)
#define RMT_CH0_CONF0 (*(volatile uint32_t *)0x3f416010u)
#define RMT_CH0_CONF1 (*(volatile uint32_t *)0x3f416014u)
#define RMT_INT_RAW (*(volatile uint32_t *)0x3f416050u)
#define RMT_INT_CLR (*(volatile uint32_t *)0x3f41605cu)
#define RMT_CH0_MEM ((volatile uint32_t *)0x3f416400u)

static uint32_t ws2812_bit(uint32_t one) {
    const uint32_t high_ticks = one ? 6u : 3u;
    const uint32_t low_ticks = 5u;
    return high_ticks | (1u << 15) | (low_ticks << 16);
}

static int send_red_pixel(void) {
    const uint32_t red_grb = 0x00ff00u;

    GPIO_ENABLE_W1TS = 1u << 18;
    GPIO_FUNC18_OUT_SEL_CFG = 87u; /* ESP32-S2 RMT_SIG_OUT0_IDX */

    for (uint32_t bit = 0; bit < 24; ++bit) {
        const uint32_t shift = 23u - bit;
        RMT_CH0_MEM[bit] = ws2812_bit((red_grb >> shift) & 1u);
    }
    RMT_CH0_MEM[24] = 0; /* zero duration terminates the modeled TX stream */

    RMT_INT_CLR = 1u; /* CH0_TX_END */
    RMT_CH0_CONF0 = 10u; /* APB/10 gives a 125 ns RMT tick */
    RMT_CH0_CONF1 = 1u; /* TX_START */

    for (uint32_t cycles = 0; cycles < 100000u; ++cycles) {
        if ((RMT_INT_RAW & 1u) != 0) {
            RMT_INT_CLR = 1u;
            return 1;
        }
    }
    return 0;
}

__attribute__((noreturn)) void main(void) {
    static const char success[] = "ESP32S2_DEVKITC_N8R2_RGB_OK\r\n";
    static const char timeout[] = "ESP32S2_DEVKITC_N8R2_RGB_TIMEOUT\r\n";
    const char *marker = send_red_pixel() ? success : timeout;
    for (const char *p = marker; *p; ++p) {
        UART0_FIFO = (uint8_t)*p;
    }
    for (;;) {
        __asm__ volatile("nop");
    }
}
