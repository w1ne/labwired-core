#pragma once
#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
#include <assert.h>
#include <string.h>
#define CPU_MCXE31BMLL
#include "PERI_CAN.h"
#define FSL_SDK_DISABLE_DRIVER_CLOCK_CONTROL 1
#define FSL_FEATURE_SOC_FLEXCAN_COUNT 1
#define FSL_FEATURE_FLEXCAN_HAS_MESSAGE_BUFFER_MAX_NUMBERn(x) 96
#define FSL_FEATURE_FLEXCAN_HAS_FLEXIBLE_DATA_RATE 1
#define FSL_FEATURE_FLEXCAN_HAS_MORE_THAN_64_MB 1
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_FLEXIBLE_DATA_RATEn(x) 1
#define FSL_FEATURE_FLEXCAN_HAS_ENHANCED_BIT_TIMING_REG 1
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_DOZE_MODE_SUPPORTn(x) 0
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_RX_FIFO_DMAn(x) 0
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_PN_MODEn(x) 0
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_EXTERNAL_TIME_TICKn(x) 0
#define FSL_FEATURE_FLEXCAN_INSTANCE_HAS_ENHANCED_RX_FIFOn(x) 0
#define FSL_FEATURE_FLEXCAN_SUPPORT_ENGINE_CLK_SEL_REMOVE 1
#define CAN0 ((CAN_Type *)CAN_BASE)
#define CAN_BASE_PTRS {CAN0}
#define CAN_ORed_Message_buffer_IRQS {0} /* polling only */
#define ARRAY_SIZE(x) (sizeof(x)/sizeof((x)[0]))
#define MAKE_STATUS(g,c) ((g)*100+(c))
#define kStatusGroup_FLEXCAN 1
typedef int32_t status_t;
typedef int32_t IRQn_Type;
enum { kStatus_Success, kStatus_Fail, kStatus_InvalidArgument, kStatus_Timeout };
#define FSL_FEATURE_FLEXCAN_HAS_NO_SLFWAK_SUPPORT 1
#define MSDK_REG_NONSECURE_ADDR(x) ((uintptr_t)(x))
#define __NOP() __asm volatile("nop")
#define SDK_ISR_EXIT_BARRIER __asm volatile("dsb")
enum {kStatus_Busy=4, kStatus_NoTransferInProgress};
static inline unsigned DisableGlobalIRQ(void) {
    unsigned mask;
    __asm volatile("mrs %0, primask\n cpsid i" : "=r"(mask) :: "memory");
    return mask;
}
static inline void EnableGlobalIRQ(unsigned mask) {
    __asm volatile("msr primask,%0" :: "r"(mask) : "memory");
}
static inline int EnableIRQ(int irq) {
    ((volatile uint32_t*)0xe000e100u)[irq/32] = 1u << (irq % 32);
    return 0;
}
