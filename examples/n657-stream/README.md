# STM32N657 Neural-ART direct streaming

Run `make` and `labwired test --script test.yaml` here with Arm GNU GCC and a current LabWired CLI. The guest programs two single-frame epochs over the secure ATON interface. Each routes a raw signed 8-bit stream from STRENG0 through the scalar arithmetic unit to STRENG1. Firmware polls the destination event and clears both events before reusing the engines.

The input runs through every byte in order, interpreted as signed. For each value x, the first layer computes h = clamp(17 − 3x, 0, 127). The second computes y = clamp(2h − 91, −128, 127). Inspect the 256-byte arrays at 0x341c0100, 0x341c0200 and 0x341c0300. The CPU writes the input and programs coefficients. The peripheral reads and writes AXISRAM.

For a disconnected route, rebuild with `make -B CPPFLAGS=-DLINK=19`. The output stays unwritten and the completion assertion must fail. Restore with `make -B`.

Register references are ST's [N6 device header](https://github.com/STMicroelectronics/cmsis-device-n6/blob/main/Include/stm32n657xx.h) and [ATON register definitions](https://github.com/STMicroelectronics/STM32N6-GettingStarted-ImageClassification/blob/420336424f05e1320ea46a5ec8ac6b1d23c8464e/Middlewares/stedgeai-lib/Npu/Devices/STM32N6xx/ATON.h). The guest and peripheral are standalone. No ST runtime or compiled network is included.

This functional subset assumes open clocks, non-overlapping data buffers and one context. A transfer runs in a bus tick. No silicon timing, epoch blobs, cache maintenance, convolution, interrupt delivery or general generated-network support. Unsupported routes do not complete.
