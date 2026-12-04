# Adafruit ESP32-S3 Reverse TFT Feather (PID 5691)

**Demand rank:** ESP32 family, rank 1 (38% of reported MCU use). The survey does
not score this specific Feather separately. This adds an onboard display path
to the existing ESP32-S3 model.

The board's ST7789 is connected to SPI2/FSPI. The local firmware smoke sends
ST7789 commands and three RGB565 color blocks over the modeled SPI bus, then
checks the rendered framebuffer as well as the UART completion marker.

## Copy-paste Arduino example

Install Adafruit's `Adafruit ST7735 and ST7789 Library`, then use the board's
dedicated display pins:

```cpp
#include <Adafruit_GFX.h>
#include <Adafruit_ST7789.h>
#include <SPI.h>

constexpr int TFT_CS = 7;
constexpr int TFT_DC = 39;
constexpr int TFT_RST = 40;
constexpr int TFT_POWER = 21;
constexpr int TFT_BACKLIGHT = 45;

Adafruit_ST7789 display(TFT_CS, TFT_DC, TFT_RST);

void setup() {
  pinMode(TFT_POWER, OUTPUT);
  digitalWrite(TFT_POWER, HIGH);
  pinMode(TFT_BACKLIGHT, OUTPUT);
  digitalWrite(TFT_BACKLIGHT, HIGH);
  SPI.begin(36, 37, 35, TFT_CS);  // SCK, MISO, MOSI, CS
  display.init(135, 240);
  display.setRotation(3);
  display.fillScreen(ST77XX_BLACK);
  display.fillRect(8, 8, 32, 24, ST77XX_RED);
  display.fillRect(48, 8, 32, 24, ST77XX_GREEN);
  display.fillRect(88, 8, 32, 24, ST77XX_BLUE);
}

void loop() {}
```

## Run and inspect the smoke

```bash
examples/adafruit-feather-esp32s3-reverse-tft/firmware/build-fixture.sh
examples/adafruit-feather-esp32s3-reverse-tft/ci/test.sh
```

The test verifies that the display artifact contains 768 red, 768 green, and
768 blue pixels. A negative control routes D/C to the wrong GPIO and requires
the display artifact to stay black. Committed logs and the positive framebuffer
are under [`evidence/`](evidence/).

## Verified scope and gaps

The profile covers the ESP32-S3 4 MB-flash variant, SPI2/FSPI traffic, and the
ST7789 command/RAM-write behavior used by this smoke. The model retains the
controller's 240x320 framebuffer. No glass offset is configured because the
vendor sources do not document the panel's frame-memory crop. The smoke does
not validate the physical glass orientation or visible crop, reset electricals,
backlight output, or the GPIO21 switched-power path.

The board profile omits the NeoPixel, buttons, MAX17048 battery monitor,
charger, USB, RF, STEMMA QT bus and its power switch, and the board's 2 MB
PSRAM. UART0 is the simulator's console abstraction; no physical Feather was
attached. See [`vendor-status.md`](vendor-status.md) for the live availability
receipt and exact SKU.
