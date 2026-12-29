/* Qualia JP1 pin 5 (CS) follows the BOOT0_B4 switch level. */
#define REG(addr) (*(volatile unsigned *)(addr))
#define GPIO(offset) REG(0x60004000u + (offset))
#define CS (1u << 15)

void _start(void) {
    REG(0x60009004) = (1u << 12) | (1u << 9) | (1u << 8); /* GPIO0 input, pull up */
    REG(0x60009040) = 1u << 12; /* GPIO15 digital function */
    GPIO(0x08) = CS; /* OUT_W1TS */
    GPIO(0x24) = CS; /* ENABLE_W1TS */
    while (!(GPIO(0x3c) & 1u)) {} /* wait for released */
    while (GPIO(0x3c) & 1u) {}
    GPIO(0x0c) = CS; /* OUT_W1TC on press */
    while (!(GPIO(0x3c) & 1u)) {}
    GPIO(0x08) = CS; /* deassert on release */
    REG(0x60000000) = 'R';
    REG(0x60000000) = '\n';
    for (;;) { __asm__ volatile("nop"); }
}
