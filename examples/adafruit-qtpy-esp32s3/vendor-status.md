# Adafruit QT Py ESP32-S3 (PID 5426) vendor status

Checked live on 2026-12-07.

| Source | URL | Result |
| --- | --- | --- |
| Adafruit product page | https://www.adafruit.com/product/5426 | Title "Adafruit QT Py ESP32-S3 WiFi Dev Board with STEMMA QT - 8 MB Flash / No PSRAM". "42 in stock", active "Add to Cart", USD 12.50 (USD 11.25 at 10-99, USD 10.00 at 100+). No discontinued or EOL notice. |
| Adafruit Learn pinouts | https://learn.adafruit.com/adafruit-qt-py-esp32-s3/pinouts | "The STEMMA QT connector IO pins in Arduino are `40` (SCL1) and `41` (SDA1) and are available on `Wire1`". "There is a NeoPixel power pin that needs to be pulled high for the NeoPixel to work." |

Pin numbers not printed on the Learn page come from the arduino-esp32 board
variant `variants/adafruit_qtpy_esp32s3_nopsram/pins_arduino.h` (PlatformIO
`espressif32@8.0.0`): `PIN_NEOPIXEL 39`, `NEOPIXEL_POWER 38`, `SDA 7`,
`SCL 6`, `SDA1 41`, `SCL1 40`.

The BME280 breakout is the Adafruit STEMMA QT BME280 (default address 0x77),
the same part used by the other BME280 rows in this repository.
