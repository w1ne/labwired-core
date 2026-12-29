// SPDX-License-Identifier: MIT
// Two signed, fully connected layers on the Cortex-M55 CPU.
#include "arm_nnfunctions.h"

static const int8_t input[] = {-4, 7, 1, -3, 5, 2, -8, 6};
static const int8_t w1[] = {
    2, -3, 1, 4, 0, 1, -2, 2,
    -2, 1, 4, -1, 2, 0, 3, 1,
    1, 3, -2, 0, 2, 1, -1, -1,
    0, 2, -4, 2, 1, -2, 0, 3,
};
static const int8_t w2[] = {
    1, -2, 3, 1,   2, 1, -1, 2,
    -1, 2, 1, -3,  1, 1, -2, 1,
};

static int dense(const int8_t *x, const int8_t *weights, int cols, int8_t *y, int min) {
    const cmsis_nn_context ctx = {0};
    const cmsis_nn_dims in = {.n = 1}, filter = {.n = cols}, out = {.c = 4};
    const cmsis_nn_fc_params params = {.activation = {.min = min, .max = 127}};
    const cmsis_nn_per_tensor_quant_params q = {.multiplier = 1 << 30, .shift = 0};
    return arm_fully_connected_s8(&ctx, &params, &q, &in, x, &filter, weights,
                                 &out, NULL, &out, y);
}

void Reset_Handler(void) {
    int8_t *hidden = (int8_t *)0x341c0000;
    int8_t *output = hidden + 4;
    int status = dense(input, w1, 8, hidden, 0);
    if (!status) status = dense(hidden, w2, 4, output, -128);
    *(volatile uint32_t *)0x341c0008 = status ? 0xbad : 0x600d0657;
    for (;;) {}
}

__attribute__((section(".isr_vector"), used))
const uintptr_t vectors[] = {0x34200000, (uintptr_t)Reset_Handler};
