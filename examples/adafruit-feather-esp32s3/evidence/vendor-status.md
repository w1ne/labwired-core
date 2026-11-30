# Adafruit ESP32-S3 Feather availability

Checked 2026-11-30 UTC against the live manufacturer and authorized distributor listings:

- [Adafruit ESP32-S3 Feather, product 5477](https://www.adafruit.com/product/5477)
  lists the selected **4 MB flash / 2 MB PSRAM** variant at **$17.50**, but now
  marks that variant **out of stock**. Its 8 MB variants are separate SKUs.
- [DigiKey listing 1528-5477-ND](https://www.digikey.com/en/products/detail/adafruit-industries-llc/5477/16583982)
  identifies manufacturer product **5477** as **ESP32-S3 FEATHER 4MB/2MB PSRAM**,
  marks it **Active**, and showed **106 in stock** at **$17.50** with an Add to Cart
  control when checked. This distributor listing establishes current purchase
  availability for the exact profile SKU; its inventory can change.
- The manufacturer page describes an ESP32-S3 dual-core 240 MHz module with 4 MB
  flash and 2 MB PSRAM, plus an onboard MAX17048 battery monitor and a NeoPixel.
- The [Adafruit pinout guide](https://learn.adafruit.com/adafruit-esp32-s3-feather/pinouts)
  and the [Espressif Arduino board pin map](https://github.com/espressif/arduino-esp32/blob/master/variants/adafruit_feather_esp32s3/pins_arduino.h)
  identify the NeoPixel on GPIO33, its active-high supply enable on GPIO21, the
  user LED on GPIO13, BOOT on GPIO0, I2C on GPIO3/GPIO4, and UART0 on GPIO39/GPIO38.

Demand position: **ESP32 family rank 1**, 38% of respondents in the measured
embedded MCU survey. Adafruit Feather boards are not individually ranked by that
survey.
