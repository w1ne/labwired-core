# M5Stack AtomS3U status

Checked live on 2026-12-07.

- Store page <https://shop.m5stack.com/products/atoms3u>: "SKU:K125",
  "10+ In Stock", active "Add to cart". No sold-out, EOL, NRND or
  discontinued product tag.
- Store JSON (`.../products/atoms3u.js`): title "AtomS3U ESP32S3 Development
  Kit with USB-A", `"available": true`, one variant `K125`, price $12.50,
  tags `ATOM`, `ESP32-S3`.
- Docs <https://docs.m5stack.com/en/core/AtomS3U>: SoC "ESP32-S3FN8 @
  Xtensa 32-bit LX7 dual-core processor, clock frequency 240MHz", "RGB Light
  WS2812". The pin map lists "IR & WS2812 & BUTTON: G12 G35 G41 — IR TX,
  WS2812 DIN, BUTTON SW" and "SPM1423 PDM: G38 G39".

Rejected in the same check: AtomS3 Lite (C124) is not purchasable
(`"available": false`); ATOM Matrix (C008-B) and AtomS3 (C123) carry the
`EOL` tag.

The system profile models only the WS2812 on G35.
