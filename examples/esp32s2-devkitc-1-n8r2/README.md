# ESP32-S2-DevKitC-1-N8R2

Demand rank: **#1 — ESP32 family (38% of respondents use ESP32)**. This is
board-depth maintenance for the ESP32-S2 DevKitC-1-N8R2: the board was already
in the tree with a UART0 smoke, and this slice adds its onboard RGB LED path.
The selected live N8R2 SKU has 8 MiB flash and 2 MiB PSRAM.

## Pin map and modeled path

| Board signal | MCU signal | LabWired connection |
| --- | --- | --- |
| USB-to-UART bridge TX/RX | UART0 RX/TX (module nets U0RXD/U0TXD) | UART0 ↔ `host_console` |
| Addressable RGB LED | GPIO18 via RMT channel 0 | GPIO matrix → RMT → modeled WS2812 |

The official schematic labels U0TXD/U0RXD on the module and the J3 header and
shows the USB-to-UART bridge. The bridge is represented by `host_console`; the
CP2102N is not a separate device model.

### Copy-paste RGB example

With the Arduino `Adafruit_NeoPixel` library installed:

```cpp
#include <Adafruit_NeoPixel.h>

Adafruit_NeoPixel pixel(1, 18, NEO_GRB + NEO_KHZ800);

void setup() {
  pixel.begin();
  pixel.setPixelColor(0, pixel.Color(255, 0, 0));
  pixel.show();
}

void loop() {}
```

The committed local fixture writes one red WS2812 frame through the modeled
S2 RMT channel and GPIO matrix, then emits a UART completion marker. Run the
full board check, including the decoded pixel assertion, with:

```sh
examples/esp32s2-devkitc-1-n8r2/ci/test-rgb.sh
```

This fixture enters directly at `main`; it exercises the RMT/GPIO/LED path but
does not claim that Arduino startup or the bootloader runs in the simulator.
Rebuild the RGB ELF fixture with
`examples/esp32s2-devkitc-1-n8r2/build-rgb-firmware.sh`. The RGB smoke checks
both the UART completion marker and one decoded red pixel artifact.

## Limits

This is a direct ELF fast-boot profile. It models the S2 LX7 execution path,
internal SRAM windows, UART0 TX FIFO, GPIO18 output-matrix selection and RMT
TX waveform used by the onboard LED. The mask ROM, flash-cache/MMU boot, UART
baud timing and RX, general IO_MUX behavior, USB OTG, Wi-Fi, PSRAM controller,
ADC, buttons and board power behavior are outside this profile. The USB-UART
bridge is represented by the host-console endpoint. The smoke is simulator
evidence, not a physical-board test.

The exact N8R2 variant and current buyability check are recorded in
[`evidence/vendor-status.md`](evidence/vendor-status.md).
