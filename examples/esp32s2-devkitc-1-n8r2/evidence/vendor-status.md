# ESP32-S2-DevKitC-1-N8R2 status check

Checked 2026-11-30 for the exact board suffix used by this profile.

- Espressif's current ESP32-S2-DevKitC-1 guide lists `ESP32-S2-DevKitC-1-N8R2`
  with the recommended ESP32-S2-SOLO-2 module, 8 MiB flash and 2 MiB PSRAM.
- The same guide marks older unsuffixed / `-1R` / `-1RU` variants EOL; this
  profile does not target those variants.
- Espressif continues to list retail sample ordering for the N8R2 SKU. Its live
  guide describes the N8R2 as the recommended variant; the older 4 MiB and
  4 MiB / 2 MiB PSRAM versions are explicitly EOL.
- The 2026-11-12 DigiKey check reported **Part Status: Active** and zero on
  hand. On 2026-11-30, Mouser's exact MPN page showed **133 in stock, can ship
  immediately**, plus **392 on order, expected 2026-12-10**.

Sources:

- Espressif board ordering information and variant lifecycle: <https://documentation.espressif.com/esp-dev-kits/en/latest/esp32s2/esp32-s2-devkitc-1/index.html>
- Espressif's board page and authorized seller links: <https://www.espressif.com/en/dev-board/esp32-s2-devkitc-1-en>
- DigiKey exact MPN status: <https://www.digikey.com/en/products/detail/espressif-systems/ESP32-S2-DEVKITC-1-N8R2/16688755>
- Mouser exact MPN availability: <https://www.mouser.com/en/ProductDetail/Espressif-Systems/ESP32-S2-DevKitC-1-N8R2>
