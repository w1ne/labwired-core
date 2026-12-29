// SPDX-License-Identifier: MIT
#include "fsl_flexcan.h"

#define STATUS (*(volatile uint32_t *)0x2040f000u)
#define CHECK(x) do { if (!(x)) { STATUS = __LINE__; for (;;) {} } } while (0)
#define PGN_EEC1 0x18f00480u
#define REQ FLEXCAN_ID_STD(0x7e0)
#define RESP FLEXCAN_ID_STD(0x7e8)
typedef flexcan_fd_frame_t Frame;

static void listen(unsigned mb, uint32_t id, flexcan_frame_format_t format) {
    flexcan_rx_mb_config_t filter = {.id = id, .format = format, .type = kFLEXCAN_FrameTypeData};
    FLEXCAN_SetFDRxMbConfig(CAN0, mb, &filter, true);
}

static bool receive(unsigned mb, Frame *f) {
    unsigned mask = 1u << mb;
    for (unsigned tries = 0; tries < 500; ++tries) {
        if (FLEXCAN_GetMbStatusFlags(CAN0, mask)) {
            CHECK(FLEXCAN_ReadFDRxMb(CAN0, mb, f) == kStatus_Success);
            FLEXCAN_ClearMbStatusFlags(CAN0, mask);
            return true;
        }
    }
    return false;
}

static void send(Frame *f) {
#ifndef CLIENT
    // CAN8 mailboxes 0..31 share IRQ60. Poll NVIC pending without enabling entry.
    volatile uint32_t *const pending = (volatile uint32_t *)0xe000e204u;
    volatile uint32_t *const clear = (volatile uint32_t *)0xe000e284u;
    const uint32_t irq = 1u << (60 - 32);
    CHECK(!(*pending & irq));
    FLEXCAN_EnableMbInterrupts(CAN0, 1);
#endif
    CHECK(FLEXCAN_WriteFDTxMb(CAN0, 0, f) == kStatus_Success);
    CHECK(FLEXCAN_GetMbStatusFlags(CAN0, 1));
#ifndef CLIENT
    CHECK(*pending & irq);
#endif
    FLEXCAN_ClearMbStatusFlags(CAN0, 1);
#ifndef CLIENT
    *clear = irq;
    CHECK(!(*pending & irq));
#endif
}

int main(void) {
    STATUS = 1;
    CAN0->MCR = CAN_MCR_FRZ_MASK | CAN_MCR_HALT_MASK | CAN_MCR_FDEN_MASK |
                CAN_MCR_SRXDIS_MASK | CAN_MCR_MAXMB(6);
    CHECK(CAN0->MCR & CAN_MCR_FRZACK_MASK);
    CAN0->FDCTRL = CAN_FDCTRL_MBDSR0(3) | CAN_FDCTRL_FDRATE_MASK;
    CAN0->RXMGMASK = 0x1fffffffu;
    FLEXCAN_SetFDTxMbConfig(CAN0, 0, true);
#ifdef CLIENT
    listen(1, RESP, kFLEXCAN_FrameFormatStandard);
#else
    listen(1, REQ, kFLEXCAN_FrameFormatStandard);
    listen(2, PGN_EEC1, kFLEXCAN_FrameFormatExtend);
#endif
    CAN0->MCR &= ~CAN_MCR_HALT_MASK;
    CHECK(!(CAN0->MCR & CAN_MCR_NOTRDY_MASK));
    STATUS = 2;
    Frame reply = {0};
#ifdef CLIENT
    for (volatile int i = 0; i < 80; ++i) {}
    Frame engine = {.id = PGN_EEC1, .format = kFLEXCAN_FrameFormatExtend,
                    .length = 8, .dataWord = {0xffffff80, 0x25ffffff}};
    send(&engine);
    Frame request = {.id = REQ, .length = 8, .dataWord = {0x0322f190, 0}};
    send(&request);
    CHECK(!receive(1, &reply));  // first response lost in transit
    STATUS = 3;
    send(&request);
    CHECK(receive(1, &reply) && reply.id == RESP && reply.dataWord[0] == 0x037f2231);
    request.edl = request.brs = 1;
    request.length = 15;
    for (unsigned seq = 0; seq < 8; ++seq) {
        for (unsigned j = 0; j < 16; ++j) request.dataWord[j] = 0x12340000 | (seq << 8) | j;
        send(&request);
        CHECK(receive(1, &reply) && reply.id == RESP && reply.edl && reply.brs && reply.length == 15);
        for (unsigned j = 0; j < 16; ++j) CHECK(reply.dataWord[j] == request.dataWord[j]);
    }
#else
    CHECK(receive(2, &reply) && reply.format && reply.id == PGN_EEC1 &&
          reply.dataWord[0] == 0xffffff80 && reply.dataWord[1] == 0x25ffffff);
    for (unsigned i = 0; i < 10; ++i) {
        CHECK(receive(1, &reply) && reply.id == REQ);
        if (i < 2) {
            CHECK(!reply.edl && reply.dataWord[0] == 0x0322f190);
            reply.dataWord[0] = 0x037f2231;  // unsupported DID
        }
        reply.id = RESP;
        send(&reply);
    }
#endif
    STATUS = 0x600d;
    return 0;
}
