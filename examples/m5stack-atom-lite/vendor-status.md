# M5Stack ATOM Lite status

Checked live on 2026-12-07.

- Store page <https://shop.m5stack.com/products/atom-lite-esp32-development-kit>:
  "SKU:C008", "Regular price $7.50", "10+ In Stock", active "Add to cart".
  No sold-out, EOL, NRND or discontinued wording.
- Store JSON (`.../atom-lite-esp32-development-kit.json`): one variant,
  `"sku":"C008"`, `"price":"7.50"`, `"updated_at":"2026-12-07T19:28:11+08:00"`.
- Docs <https://docs.m5stack.com/en/core/ATOM%20Lite>: SoC "ESP32-PICO-D4 @
  Xtensa 32-bit LX6 dual-core processor, clock frequency up to 240MHz",
  4 MB flash, RGB LED "SK6812 3535 x 1". Pin map lists G27, G39, G12, G21,
  G25 against RGB, Button, IR, I2C SCL, SDA.
- M5Stack's own library [m5stack/M5Atom](https://github.com/m5stack/M5Atom)
  confirms the two pins this profile depends on:
  `src/utility/LED_DisPlay.h` has `#define DATA_PIN 27`, and `src/M5Atom.h`
  has `Button Btn = Button(39, true, 10);`.

The system profile models only the SK6812 on G27.
