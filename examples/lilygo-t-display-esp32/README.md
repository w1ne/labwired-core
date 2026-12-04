# LilyGO T-Display (ESP32, 4 MB [Q224])

**Demand rank:** ESP32 family, rank 1 (38% of reported MCU use). The survey does
not score this board separately. This is the first classic-ESP32 (LX6) board
profile with an onboard display; earlier display boards used ESP32-S3 or C3.

The board's 1.14 inch ST7789V is connected to SPI3/VSPI. The firmware smoke
sends ST7789 commands and three RGB565 color blocks over the modeled SPI bus,
then checks the rendered framebuffer as well as the UART completion marker.

## Copy-paste Arduino example

Install Adafruit's `Adafruit ST7735 and ST7789 Library`, then use the vendor
display pins:

```cpp
#include <Adafruit_GFX.h>
#include <Adafruit_ST7789.h>
#include <SPI.h>

constexpr int TFT_MOSI = 19;
constexpr int TFT_SCLK = 18;
constexpr int TFT_CS = 5;
constexpr int TFT_DC = 16;
constexpr int TFT_RST = 23;
constexpr int TFT_BL = 4;

Adafruit_ST7789 display(TFT_CS, TFT_DC, TFT_RST);

void setup() {
  pinMode(TFT_BL, OUTPUT);
  digitalWrite(TFT_BL, HIGH);
  SPI.begin(TFT_SCLK, -1, TFT_MOSI, TFT_CS);  // SCK, MISO, MOSI, CS
  display.init(135, 240);
  display.fillScreen(ST77XX_BLACK);
  display.fillRect(8, 8, 32, 24, ST77XX_RED);
  display.fillRect(48, 8, 32, 24, ST77XX_GREEN);
  display.fillRect(88, 8, 32, 24, ST77XX_BLUE);
}

void loop() {}
```

## Run and inspect the smoke

```bash
examples/lilygo-t-display-esp32/firmware/build-fixture.sh
examples/lilygo-t-display-esp32/ci/test.sh
```

The test verifies that the display artifact contains 768 red, 768 green, and
768 blue pixels. A negative control routes D/C to the wrong GPIO and requires
the display artifact to stay black. Committed logs and both framebuffers are
under [`evidence/`](evidence/).

This board also fixes the classic-ESP32 `labwired run` path: before this
change it dropped `--system` silently, so `--display-out` reported "no
parallel panel is attached" for this exact firmware. The LX6 path now attaches
manifest devices through `attach_esp32_external_devices`, the same resolver as
the ESP32-S3 path. `--stop-on` is still not implemented on the LX6 path, so
the test runs to `--max-steps`.

## Verified scope and gaps

The profile covers the ESP32 classic chip descriptor, SPI3/VSPI traffic, and
the ST7789 command/RAM-write behavior used by this smoke. The model retains
the controller's 240x320 framebuffer. No glass offset is configured, so the
smoke does not validate the 135x240 visible crop, physical orientation, reset
electricals, or backlight output.

The board profile omits the two buttons (GPIO0, GPIO35), the battery-voltage
ADC on GPIO34 and its enable on GPIO14, the CH9102 USB-serial bridge, RF, and
the I2C header. UART0 is the simulator's console abstraction; no physical
board was attached. See [`vendor-status.md`](vendor-status.md) for the live
availability receipt and the reset-pin source note.
