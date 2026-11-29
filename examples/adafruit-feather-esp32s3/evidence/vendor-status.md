# Adafruit ESP32-S3 Feather availability

Checked 2026-11-29 22:26 UTC against Adafruit's live product listing:

- [Adafruit ESP32-S3 Feather, product 5477](https://www.adafruit.com/product/5477)
  showed the **4 MB flash / 2 MB PSRAM** version at **$17.50**, **99 in stock**,
  and an **Add to Cart** control. This is the selected SKU modeled by this board
  profile; the product page lists other variants separately.
- The product page describes an ESP32-S3 dual-core 240 MHz module with 4 MB flash
  and 2 MB PSRAM, plus an onboard MAX17048 battery monitor and a NeoPixel.
- The [Adafruit pinout guide](https://learn.adafruit.com/adafruit-esp32-s3-feather/pinouts)
  and the [Espressif Arduino board pin map](https://github.com/espressif/arduino-esp32/blob/master/variants/adafruit_feather_esp32s3/pins_arduino.h)
  identify the NeoPixel on GPIO33, its active-high supply enable on GPIO21, the
  user LED on GPIO13, BOOT on GPIO0, I2C on GPIO3/GPIO4, and UART0 on GPIO39/GPIO38.

Demand position: **ESP32 family rank 1**, 38% of respondents in the measured
embedded MCU survey. Adafruit Feather boards are not individually ranked by that
survey.
