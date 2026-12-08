# Adafruit QT Py ESP32-S3 (PID 5426, ESP32-S3FN8) + BME280

**Demand rank:** ESP32 family, rank 1 (38% of reported MCU use). The survey
does not score this board separately. This is board depth on existing
silicon (ESP32-S3, LX7). It adds no engine code. It is the first committed
board smoke that reaches a sensor through the S3 I2C1 controller.

The profile claims three things:

- UART0 console.
- The STEMMA QT port. Arduino maps it to `Wire1` (SDA1 = GPIO41,
  SCL1 = GPIO40). An Adafruit BME280 STEMMA QT breakout (address 0x77) is
  attached there through I2C1.
- The onboard NeoPixel on GPIO39 (`PIN_NEOPIXEL`). Its supply switch is
  GPIO38 (`NEOPIXEL_POWER`). The generic `neopixel` decoder reads GPIO39.

## Copy-paste Arduino example

```cpp
#include <Wire.h>

void setup() {
  Serial.begin(115200);
  Wire1.begin(SDA1, SCL1, 100000);  // STEMMA QT: GPIO41 / GPIO40
  Wire1.beginTransmission(0x77);
  Wire1.write(0xD0);                // BME280 CHIP_ID
  Wire1.endTransmission(false);
  Wire1.requestFrom(0x77, 1);
  Serial.printf("BME280_ID=0x%02X\n", Wire1.read());  // 0x60

  pinMode(NEOPIXEL_POWER, OUTPUT);
  digitalWrite(NEOPIXEL_POWER, NEOPIXEL_POWER_ON);
  rgbLedWrite(PIN_NEOPIXEL, 0x12, 0x34, 0x56);  // red, green, blue
}

void loop() {}
```

The smoke does not run this sketch. Its fixture does the same I2C1 and RMT
register writes directly (see "Not claimed").

## Run and inspect the smoke

```bash
examples/adafruit-qtpy-esp32s3/firmware/build-fixture.sh   # optional: rebuild fixture
examples/adafruit-qtpy-esp32s3/ci/build.sh
examples/adafruit-qtpy-esp32s3/ci/test.sh
```

The test requires these UART markers:

- `QTPY_S3_BME280_ID=0x60`
- `QTPY_S3_BME280_TEMP_RAW=0x082DC0` (after a forced ctrl_meas write and a
  status poll)
- `QTPY_S3_NEOPIXEL_GPIO39_TX_DONE`

It also requires one decoded pixel with wire bytes GRB = 34 12 56 in
`result.json`. The negative control uses the same firmware. It moves the
breakout to the Wire pads (GPIO7/GPIO6) and the LED input to GPIO38. It then
requires `QTPY_S3_BME280_I2C_ERROR` (the I2C1 model NACKs a sensor that the
GPIO matrix does not reach) and zero lit pixels. Logs and both `result.json`
files are under [`evidence/`](evidence/).

## Not claimed

The fast-boot fixture enters `labwired_entry` and bypasses Arduino/IDF
startup. The GPIO38 power switch is driven by the firmware, but the model
does not gate the LED on it. The BOOT button, the castellated pads, the I2C0
pads, USB, LED current and RF are outside the profile. No physical board was
attached.

The smoke runs on the programmatic ESP32-S3 machine that `labwired test`
builds. The chip-YAML bus path (`SystemBus::from_config`, used by the analog
co-simulation tests) now declares `esp32s3_i2c` for both I2C0 and I2C1, so it
accepts this profile's `connection: "i2c1"`. That path is proven by
`crates/core/tests/bus/esp32s3_i2c_from_config.rs`, which loads each S3
descriptor, attaches a BME280 to I2C1 through the manifest and reads chip id
`0x60`. The profile is in the S3 analog co-simulation list.

The bus-visibility gate still lists S3 I2C as an exclusion: it has no S3 I2C
bring-up arm and `from_config` builds no `esp32s3_gpio` matrix to route SCL/SDA
to a pad. Only the transfer path is proven here, not captured SCL/SDA edges.
