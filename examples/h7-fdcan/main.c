// SPDX-License-Identifier: MIT
// Two bare-metal nodes using the STM32CubeH7 FDCAN driver as shipped.
#include "stm32h7xx_hal.h"

static void log_line(const char *s) {
    while (*s) USART3->TDR = *s++;
    USART3->TDR = '\n';
}
#define REQUIRE(expr) do { if (!(expr)) { log_line("FAIL " #expr); for (;;) {} } } while (0)

uint32_t HAL_GetTick(void) {
    static uint32_t tick;
    return tick++;
}

static void start(FDCAN_HandleTypeDef *h, FDCAN_GlobalTypeDef *instance,
                  uint32_t offset, uint32_t id) {
    h->Instance = instance;
    h->Init = (FDCAN_InitTypeDef){
        .FrameFormat = FDCAN_FRAME_FD_BRS, .Mode = FDCAN_MODE_NORMAL,
        .AutoRetransmission = ENABLE, .NominalPrescaler = 1,
        .NominalSyncJumpWidth = 1, .NominalTimeSeg1 = 13, .NominalTimeSeg2 = 2,
        .DataPrescaler = 1, .DataSyncJumpWidth = 1, .DataTimeSeg1 = 5, .DataTimeSeg2 = 2,
        .MessageRAMOffset = offset, .StdFiltersNbr = 1, .RxFifo0ElmtsNbr = 2,
        .RxFifo0ElmtSize = FDCAN_DATA_BYTES_64, .RxFifo1ElmtSize = FDCAN_DATA_BYTES_8,
        .RxBufferSize = FDCAN_DATA_BYTES_8, .TxEventsNbr = 2,
        .TxFifoQueueElmtsNbr = 4, .TxFifoQueueMode = FDCAN_TX_FIFO_OPERATION,
        .TxElmtSize = FDCAN_DATA_BYTES_64
    };
    REQUIRE(HAL_FDCAN_Init(h) == HAL_OK);
    FDCAN_FilterTypeDef filter = {
        .IdType = FDCAN_STANDARD_ID, .FilterType = FDCAN_FILTER_MASK,
        .FilterConfig = FDCAN_FILTER_TO_RXFIFO0, .FilterID1 = id, .FilterID2 = 0x7ff
    };
    REQUIRE(HAL_FDCAN_ConfigFilter(h, &filter) == HAL_OK);
    REQUIRE(HAL_FDCAN_ConfigGlobalFilter(h, FDCAN_REJECT, FDCAN_REJECT,
             FDCAN_REJECT_REMOTE, FDCAN_REJECT_REMOTE) == HAL_OK);
    REQUIRE(HAL_FDCAN_Start(h) == HAL_OK);
}
static uint8_t payload[64];

static void send(FDCAN_HandleTypeDef *h, unsigned id, unsigned seq) {
    const unsigned fd = seq & 1;
    FDCAN_TxHeaderTypeDef tx = {
        .Identifier = id, .DataLength = fd ? FDCAN_DLC_BYTES_64 : FDCAN_DLC_BYTES_8,
        .FDFormat = fd ? FDCAN_FD_CAN : FDCAN_CLASSIC_CAN,
        .BitRateSwitch = fd ? FDCAN_BRS_ON : FDCAN_BRS_OFF,
        .TxEventFifoControl = FDCAN_STORE_TX_EVENTS, .MessageMarker = seq
    };
    for (unsigned i = 0; i < sizeof payload; i++) payload[i] = seq + i;
    REQUIRE(HAL_FDCAN_AddMessageToTxFifoQ(h, &tx, payload) == HAL_OK);
    while (!(h->Instance->TXEFS & FDCAN_TXEFS_EFFL)) {}
    FDCAN_TxEventFifoTypeDef event;
    REQUIRE(HAL_FDCAN_GetTxEvent(h, &event) == HAL_OK);
    REQUIRE(event.Identifier == id && event.MessageMarker == seq);
}

static void receive(FDCAN_HandleTypeDef *h, unsigned id, unsigned seq) {
    FDCAN_RxHeaderTypeDef rx;
    while (!HAL_FDCAN_GetRxFifoFillLevel(h, FDCAN_RX_FIFO0)) {}
    REQUIRE(HAL_FDCAN_GetRxMessage(h, FDCAN_RX_FIFO0, &rx, payload) == HAL_OK);
    REQUIRE(rx.Identifier == id && rx.FilterIndex == 0 && !rx.IsFilterMatchingFrame);
    REQUIRE(rx.DataLength == ((seq & 1) ? FDCAN_DLC_BYTES_64 : FDCAN_DLC_BYTES_8));
    REQUIRE(rx.FDFormat == ((seq & 1) ? FDCAN_FD_CAN : FDCAN_CLASSIC_CAN));
    REQUIRE(rx.BitRateSwitch == ((seq & 1) ? FDCAN_BRS_ON : FDCAN_BRS_OFF));
    for (unsigned i = 0; i < ((seq & 1) ? 64u : 8u); i++) REQUIRE(payload[i] == seq + i);
}

int main(void) {
    RCC->APB1LENR |= RCC_APB1LENR_USART3EN;
    RCC->APB1HENR |= RCC_APB1HENR_FDCANEN;
    USART3->CR1 = USART_CR1_UE | USART_CR1_TE;
    static FDCAN_HandleTypeDef a, b;
    start(&a, FDCAN1, 16, 0x321);
    start(&b, FDCAN2, 256, 0x123);
    REQUIRE(*(volatile uint32_t *)a.msgRam.StandardFilterSA != *(volatile uint32_t *)b.msgRam.StandardFilterSA);
    log_line("READY");
#ifdef STM32H753xx
    send(&a, 0x111, 0); // rejected at the receiver
    for (unsigned seq = 0; seq < 3; seq++) send(&a, 0x123, seq);
    receive(&a, 0x321, 0);
#else
    while (!(FDCAN2->IR & FDCAN_IR_RF0L)) {}
    FDCAN2->IR = FDCAN_IR_RF0L;
    receive(&b, 0x123, 0);
    receive(&b, 0x123, 1);
    REQUIRE(!HAL_FDCAN_GetRxFifoFillLevel(&b, FDCAN_RX_FIFO0));
    send(&b, 0x321, 0);
#endif
    for (unsigned seq = 0; seq < 32; seq++) {
#ifdef STM32H753xx
        send(&a, 0x123, seq);
        receive(&a, 0x321, seq);
#else
        receive(&b, 0x123, seq);
        send(&b, 0x321, seq);
#endif
    }
    log_line("PASS");
    for (;;) {}
}
