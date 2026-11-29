# Adafruit ESP32-S3 Feather (4 MB flash / 2 MB PSRAM)

This example targets Adafruit product 5477, the Feather-format ESP32-S3 board.
The board has an onboard WS2812 NeoPixel on GPIO33 with a GPIO21 power enable,
a user LED on GPIO13, a BOOT button on GPIO0, and UART0 TX/RX on GPIO39/GPIO38.
The simulator profile exposes the UART0 console and models the NeoPixel frame.

Demand position: **ESP32 family rank 1** (38% in the embedded MCU survey).
This is board coverage for that high-demand family; the survey does not rank
Adafruit's Feather board separately.

## Copy-paste RGB smoke

```cpp
#include <Adafruit_NeoPixel.h>

constexpr int kPixelPower = 21;
constexpr int kPixelData = 33;
Adafruit_NeoPixel pixel(1, kPixelData, NEO_GRB + NEO_KHZ800);

void setup() {
  pinMode(kPixelPower, OUTPUT);
  digitalWrite(kPixelPower, HIGH);
  pixel.begin();
  pixel.setPixelColor(0, pixel.Color(255, 0, 0));
  pixel.show();
}

void loop() {}
```

The committed register-level smoke uses the ESP32-S3 RMT0 model to transmit the
same red frame, after setting GPIO21 high. The test checks both the UART
completion marker and the decoded one-pixel NeoPixel artifact:

```bash
cargo run -q -p labwired-cli -- test \
  --script examples/adafruit-feather-esp32s3/rgb-smoke.yaml \
  --output-dir /tmp/feather-s3-rgb --no-uart-stdout
python3 examples/adafruit-feather-esp32s3/ci/verify-rgb-evidence.py \
  /tmp/feather-s3-rgb/result.json
```

The sketch is compiled for Adafruit's 4 MB flash / 2 MB PSRAM Arduino variant.
The local fast-boot fixture enters a small test function directly so
that the evidence isolates the register-level RMT-to-NeoPixel path; it does
not claim that Arduino startup, PSRAM, or the bootloader was simulated.

## Scope and remaining gaps

- The chip profile records the 4 MB flash and 240 MHz S3 core. The board's 2 MB
  PSRAM is not mapped or tested.
- The NeoPixel model receives the board's GPIO33 data stream. The simulator
  does not electrically gate that model with the board's GPIO21 supply switch;
  the firmware sets GPIO21 high as the hardware requires.
- This system has no modeled board power rails. The smoke result records
  `unpowered_rail_assumed`, so it does not validate rail sequencing or brownout
  behavior.
- The profile does not model the MAX17048 battery monitor, charger, battery
  path, STEMMA QT power/bus, USB CDC/JTAG connector, Wi-Fi, or BLE.
- `system`, `rtc_cntl_stub`, and `efuse_stub` remain declared placeholders in
  the inherited ESP32-S3 map. The verified smoke does not access them.
- UART output is the simulator's UART0 console abstraction. No physical board
  has been tested.

Live availability and the selected SKU are recorded in
[`evidence/vendor-status.md`](evidence/vendor-status.md). The test result and
committed smoke log are under [`evidence/rgb/`](evidence/rgb/).
