// CH32V307V-EVT-R1 LED1 smoke.
// The board needs a jumper from LED1 on J3 to PD0 on J4.
#include "ch32fun.h"
#include <stdint.h>

#define RCC_APB2PCENR_REG (*(volatile uint32_t *)0x40021018u)
#define GPIOD_CFGLR_REG   (*(volatile uint32_t *)0x40011400u)
#define GPIOD_BSHR_REG    (*(volatile uint32_t *)0x40011410u)
#define GPIOD_BCR_REG     (*(volatile uint32_t *)0x40011414u)

int main(void) {
    SystemInit();
    funGpioInitAll();

    RCC_APB2PCENR_REG |= 1u << 5; // GPIOD clock
    GPIOD_BSHR_REG = 1u;          // inactive level for active-low LED1
    GPIOD_CFGLR_REG = (GPIOD_CFGLR_REG & ~0xFu) | 0x2u; // PD0, push-pull output

    for (;;) {
        GPIOD_BCR_REG = 1u; // LED1 on
        Delay_Ms(100);
        GPIOD_BSHR_REG = 1u; // LED1 off
        Delay_Ms(100);
    }
}
