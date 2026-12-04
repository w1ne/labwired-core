# LilyGO T-Display (ESP32) status

Checked live on 2026-12-01.

- LilyGO's store JSON for the [T-Display product](https://lilygo.cc/products/t-display)
  (`https://lilygo.cc/products/t-display.js`) returned these variants:

  | Variant | `available` | Price (USD) |
  |---|---|---|
  | 4MB [Q224] | true | 8.04 |
  | 16MB [Q125] | true | 8.94 |
  | 4MB With Shell [K163]-下架 | false | 11.99 |
  | 16MB With Shell Soldered [K198] | true | 12.99 |
  | 16MB With Shell Non-Soldered [K164] | true | 12.99 |

  The product page has no discontinued or end-of-life wording. Only the
  shelled 4 MB variant is withdrawn (下架 = removed from sale).
- The product page specifies an ESP32 dual-core LX6, CH9102 USB-serial,
  4 MB / 16 MB flash, and a 1.14 inch ST7789V IPS LCD at 135 x 240 on 4-wire
  SPI.
- LCD pins: the vendor repository
  [Xinyuan-LilyGO/TTGO-T-Display](https://github.com/Xinyuan-LilyGO/TTGO-T-Display)
  README gives TFT_MOSI 19, TFT_SCLK 18, TFT_CS 5, TFT_DC 16, TFT_RST 23,
  TFT_BL 4. The product page lists TFT_RST as N/A. Bodmer's TFT_eSPI
  `User_Setups/Setup25_TTGO_T_Display.h` agrees with the README (RST 23), so
  the smoke drives GPIO23 as reset. The engine does not model the reset line,
  so this difference does not change the result.

The system profile selects the 4 MB [Q224] variant and models only its onboard
ST7789 SPI path. It does not imply support for the other board features.
