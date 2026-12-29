// STM32L475VET6, reset MSI 4 MHz. RM0351 and DS10969, PA2 AF7.
#include <stdint.h>
#define REG(addr) (*(volatile uint32_t *)(addr))
#define RCC_AHB2ENR  REG(0x4002104c)
#define RCC_APB1ENR1 REG(0x40021058)
#define GPIOA_MODER  REG(0x48000000)
#define GPIOA_AFRL   REG(0x48000020)
#define USART2_CR1   REG(0x40004400)
#define USART2_BRR   REG(0x4000440c)
#define USART2_ISR   REG(0x4000441c)
#define USART2_TDR   REG(0x40004428)

extern uint32_t _stack_top;
void Reset_Handler(void);
__attribute__((used, section(".isr_vector")))
const uintptr_t vectors[] = { (uintptr_t)&_stack_top, (uintptr_t)Reset_Handler };

void Reset_Handler(void) {
    REG(0x10007ffc) = 0x475e; // Last word of the separate 32 KiB SRAM2 bank.
    RCC_AHB2ENR |= 1U;
    RCC_APB1ENR1 |= 1U << 17;
    GPIOA_AFRL = (GPIOA_AFRL & ~(15U << 8)) | (7U << 8);
    GPIOA_MODER = (GPIOA_MODER & ~(3U << 4)) | (2U << 4);
    USART2_BRR = 35; // 4 MHz / 115200, rounded
    USART2_CR1 = (1U << 3) | 1U; // TE, UE
    for (const char *p = "STM32L475VET6_OK\n"; *p; ++p) {
        while (!(USART2_ISR & (1U << 7))) {}
        USART2_TDR = *p;
    }
    for (;;) {}
}
