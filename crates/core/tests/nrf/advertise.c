// arm-none-eabi-gcc -mcpu=cortex-m33 -mthumb -Os -c advertise.c
// arm-none-eabi-objcopy -O binary -j .text advertise.o advertise.bin
// Position-independent reset handler. RAM byte 0 selects the PHY.
#define REG(offset) (*(volatile unsigned *)(0x5008a000u + (offset)))
void reset(void) {
    volatile unsigned *packet = (volatile unsigned *)0x20001000;
    packet[0] = 0x02010942;
    packet[1] = 0xc6050403;
    packet[2] = 0x060102;
    REG(0x500) = *(volatile unsigned char *)0x20000000;
    REG(0x708) = 2;
    REG(0x540) = 0x00890065;
    REG(0xe20) = 0x108;
    REG(0xe28) = 0x02030025;
    REG(0xe2c) = 0x89bed600;
    REG(0xe34) = 0x8e;
    REG(0xe44) = 0x103;
    REG(0xe48) = 0x65b;
    REG(0xe4c) = 0x555555;
    REG(0xed0) = (unsigned)packet;
    REG(0) = 1;
    while (!REG(0x200)) {}
    REG(8) = 1;
    while (!REG(0x218)) {}
    *(volatile unsigned *)0x20000004 = 1;
    for (;;) {}
}
