// SPDX-License-Identifier: MIT
// nRF52840 raw RADIO peer for scripts/ci/c3-ble/node.cpp.
#include <stdint.h>

#define RADIO(off) (*(volatile uint32_t *)(0x40001000u + (off)))
static volatile uint8_t packet[40] __attribute__((aligned(4)));
#define RESULT ((volatile uint32_t *)0x20001000u)

static void disable(void) {
    RADIO(0x110) = 0; // EVENTS_DISABLED
    RADIO(0x010) = 1; // TASKS_DISABLE
    while (!RADIO(0x110)) {}
}

static void start(unsigned channel, unsigned task) {
    RADIO(0x508) = channel == 37 ? 2 : channel == 38 ? 26 : 80;
    RADIO(0x554) = 64 | channel; // DATAWHITEIV
    RADIO(0x10c) = 0; // EVENTS_END
    RADIO(task) = 1;
}

void reset(void) {
    RESULT[0] = 1;
    RADIO(0x504) = (uintptr_t)packet;
    RADIO(0x510) = 3;          // BLE 1 Mbit/s
    RADIO(0x514) = 0x108;      // one S0 byte and eight length bits
    RADIO(0x518) = 0x02030025; // whitening, three base bytes, max 37
    RADIO(0x51c) = 0x89bed600; // advertising access address
    RADIO(0x524) = 0x8e;
    RADIO(0x530) = 1;          // RXADDRESSES
    RADIO(0x534) = 0x103;      // three-byte CRC excluding address
    RADIO(0x538) = 0x65b;
    RADIO(0x53c) = 0x555555;
    RADIO(0x200) = 1;          // READY_START

    for (;;) {
        start(RX_CHANNEL, 4); // RXEN
        while (!RADIO(0x10c)) {}
        unsigned valid = RADIO(0x400) && packet[1] >= 12 && packet[8] == 5 &&
            packet[9] == 0xff && packet[10] == 0xe5 && packet[11] == 2;
        disable();
        if (valid) break;
    }
    RESULT[1] = packet[12];
    RESULT[2] = packet[13];
    RESULT[0] = 0x600d;

    // ADV_NONCONN_IND from c6:05:04:03:02:01. Echo transformed manufacturer data.
    packet[0] = 0x42;
    packet[1] = 12;
    for (unsigned i = 1; i <= 5; ++i) packet[1 + i] = i;
    packet[7] = 0xc6;
    packet[12] ^= 0xff;
    packet[13]++;
    for (;;) {
        for (unsigned ch = 37; ch <= 39; ++ch) {
            start(ch, 0); // TXEN
            while (!RADIO(0x10c)) {}
            disable();
        }
        for (volatile unsigned i = 0; i < 42000; ++i) {}
    }
}

__attribute__((section(".vectors"), used))
const uintptr_t vectors[] = {0x20010000, (uintptr_t)reset};
