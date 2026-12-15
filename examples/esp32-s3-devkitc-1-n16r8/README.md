# ESP32-S3-DevKitC-1 v1.1 N16R8 ADC input

This narrow board profile boots register-level ESP32-S3 firmware and reads a
centered potentiometer on GPIO4 / ADC1_CH3 (J1 pin 4). The system model drives
1650 mV. At the default 12 dB attenuation, the model's ESP-IDF V1 calibration
curve maps raw code 1878 to 1650 mV. Firmware checks both the conversion-done
bit and the exact raw code. This test checks the simulation. Physical ADC
readings vary with calibration and input noise.

Connect a 10 kΩ potentiometer between 3V3 and GND, with its wiper on J1 pin 4.
Copy-paste Arduino example for a 12-bit reading:

```cpp
#include <Arduino.h>

void setup() {
  Serial.begin(115200);
  analogReadResolution(12);
  Serial.printf("GPIO4_ADC1_CH3=%d\n", analogRead(4));
}

void loop() {}
```

The local register-level firmware and board profile are in
[`firmware/adc_smoke.c`](firmware/adc_smoke.c),
[`configs/chips/esp32s3-devkitc-1-n16r8-adc.yaml`](../../configs/chips/esp32s3-devkitc-1-n16r8-adc.yaml),
and [`configs/systems/esp32-s3-devkitc-1-n16r8-adc.yaml`](../../configs/systems/esp32-s3-devkitc-1-n16r8-adc.yaml).
The smoke uses a committed ELF. Run it from the repository root without a
cross compiler.

```sh
RUSTC_WRAPPER= cargo run -q -p labwired-cli -- test \
  --script examples/esp32-s3-devkitc-1-n16r8/adc-smoke.yaml \
  --output-dir target/esp32s3-adc-smoke \
  --no-uart-stdout
```

To rebuild and compare the fixture with the committed binary, use PlatformIO
Core 6.2.0 and the pinned toolchain.

```sh
pio pkg install -g -t 'platformio/toolchain-xtensa-esp-elf@14.2.0+20260121'
examples/esp32-s3-devkitc-1-n16r8/ci/build-adc-firmware.sh
cmp target/xtensa-esp32s3-none-elf/release/firmware-esp32s3-devkitc-n16r8-adc-smoke \
  tests/fixtures/tier1/esp32s3-devkitc1-n16r8-adc.elf
```

The [November 2026 capture](evidence/adc/) predates calibration and records
the original linear model's code 2047. Espressif's [live DevKits catalog](https://www.espressif.com/products/devkits)
lists the N16R8 SKU; the [current v1.1 guide](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32s3/esp32-s3-devkitc-1/user_guide_v1.1.html)
maps GPIO4 / J1 pin 4 to ADC1_CH3 and marks older N8/N8R2 SKUs EOL.
