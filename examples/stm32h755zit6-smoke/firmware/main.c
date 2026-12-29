// STM32H755ZIT6, HSI64, PA2 AF7 USART2_TX and PA5 output.
#include <stdint.h>
#define REG(addr) (*(volatile uint32_t *)(addr))
#define RCC(offset) REG(0x58024400 + (offset))
#define GPIOA(offset) REG(0x58020000 + (offset))
#define USART2(offset) REG(0x40004400 + (offset))
extern uint32_t _stack_top;
void Reset_Handler(void);
__attribute__((used, section(".isr_vector")))
const uintptr_t vectors[] = { (uintptr_t)&_stack_top, (uintptr_t)Reset_Handler };
void Reset_Handler(void) {
    RCC(0xdc) |= 7U << 29; // AHB2ENR SRAM1/2/3
    RCC(0xe0) |= 1U;       // AHB4ENR GPIOA
    RCC(0xe8) |= 1U << 17; // APB1LENR USART2
    REG(0x0000fffc) = 0x7551; // ITCM
    REG(0x20000000) = 0x7552; // DTCM below stack
    REG(0x2407fffc) = 0x7553; // AXI
    REG(0x3001fffc) = 0x7554; // SRAM1
    REG(0x3003fffc) = 0x7555; // SRAM2
    REG(0x30047ffc) = 0x7556; // SRAM3
    REG(0x3800fffc) = 0x7557; // SRAM4
    GPIOA(0x20) = (GPIOA(0x20) & ~0xf00U) | 0x700U;
    GPIOA(0x00) = (GPIOA(0x00) & ~0xc30U) | 0x420U;
    GPIOA(0x18) = 1U << 5; // BSRR
    USART2(0x0c) = 556; // BRR divisor rounded from 64 MHz / 115200
    USART2(0x00) = 9;   // TE, UE
    for (const char *p = "STM32H755ZIT6_OK\n"; *p; ++p) {
        while (!(USART2(0x1c) & (1U << 7))) {}
        USART2(0x28) = *p;
    }
    for (;;) {}
}
