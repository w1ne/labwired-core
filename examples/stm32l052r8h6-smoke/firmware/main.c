// STM32L052R8H6, ST RM0376 and DS10182 tables 16-17.
#include <stdint.h>
#define REG(addr) (*(volatile uint32_t *)(addr))
#define RCC_IOPENR   REG(0x4002102c)
#define RCC_APB1ENR  REG(0x40021038)
#define GPIOA_MODER  REG(0x50000000)
#define GPIOA_BSRR   REG(0x50000018)
#define GPIOA_AFRL   REG(0x50000020)
#define USART2_CR1   REG(0x40004400)
#define USART2_BRR   REG(0x4000440c)
#define USART2_ISR   REG(0x4000441c)
#define USART2_TDR   REG(0x40004428)

extern uint32_t _stack_top;
extern volatile uint32_t _sram_last;
void Reset_Handler(void);
__attribute__((used, section(".isr_vector")))
const uintptr_t vectors[] = { (uintptr_t)&_stack_top, (uintptr_t)Reset_Handler };

void Reset_Handler(void) {
    _sram_last = 0x0528;
    if (_sram_last != 0x0528) for (;;) {}

    RCC_IOPENR |= 1U;
    RCC_APB1ENR |= 1U << 17;
    GPIOA_AFRL = (GPIOA_AFRL & ~(15U << 8)) | (4U << 8);
    // PA2 alternate function, PA5 output high.
    GPIOA_MODER = (GPIOA_MODER & ~((3U << 4) | (3U << 10))) | (2U << 4) | (1U << 10);
    GPIOA_BSRR = 1U << 5;
    USART2_BRR = 218; // Reset MSI ~2.097 MHz / 9600, rounded.
    USART2_CR1 = (1U << 3) | 1U; // TE, UE
    for (const char *p = "STM32L052R8H6_OK\n"; *p; ++p) {
        while (!(USART2_ISR & (1U << 7))) {}
        USART2_TDR = *p;
    }
    for (;;) {}
}
