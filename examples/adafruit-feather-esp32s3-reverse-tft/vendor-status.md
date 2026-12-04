# Adafruit ESP32-S3 Reverse TFT Feather (PID 5691) status

Checked live on 2026-11-30.

- Adafruit's [product listing](https://www.adafruit.com/product/5691) identifies
  product 5691 as the ESP32-S3 Reverse TFT Feather with 4 MB flash and 2 MB
  PSRAM, but currently marks both antenna options **Out of stock**.
- Adafruit links this exact product to DigiKey. DigiKey's [live product
  listing](https://www.digikey.com/en/products/detail/adafruit-industries-llc/5691/18627502)
  reports manufacturer part number **5691**, part status **Active**, **1,377 in
  stock**, a 4-week manufacturer lead time, and an Add to Cart control.
  Availability is therefore verified through the authorized distributor even
  though Adafruit's direct store is out of stock.
- Adafruit's [Reverse TFT Feather guide](https://learn.adafruit.com/esp32-s3-reverse-tft-feather/pinouts)
  documents the 240x135 ST7789, 4 MB flash / 2 MB PSRAM, TFT power on GPIO21,
  backlight GPIO45, and STEMMA QT support.
- Espressif's official Arduino-ESP32
  [`adafruit_feather_esp32s3_tft` pin definitions](https://github.com/espressif/arduino-esp32/blob/master/variants/adafruit_feather_esp32s3_tft/pins_arduino.h)
  give TFT_CS GPIO7, TFT_DC GPIO39, TFT_RST GPIO40, TFT_BACKLITE GPIO45,
  SPI MOSI GPIO35, and SPI SCK GPIO36.

The system profile selects the 4 MB flash / 2 MB PSRAM SKU and models only its
onboard ST7789 SPI path. It does not imply support for the other listed board
features.
