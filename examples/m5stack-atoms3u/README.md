# M5Stack AtomS3U (ESP32-S3FN8)

**Demand rank:** ESP32 family, rank 1 (38% of reported MCU use). The survey
does not score this board separately. This is board depth on existing
silicon (ESP32-S3, LX7) plus an engine fix that affects every ESP32-S3 RMT
waveform.

The AtomS3U has one WS2812 RGB LED on G35. The system profile attaches the
generic `neopixel` decoder to GPIO35. The firmware sends one pixel
(R=0x12, G=0x34, B=0x56) from RMT channel 0 through the GPIO matrix. It sets
the RMT group clock to APB 80 MHz / 1 and `DIV_CNT` 8, the 100 ns tick that
Arduino-ESP32 uses.

## Copy-paste Arduino example

Arduino-ESP32 3.x drives the LED with its built-in RMT helper:

```cpp
constexpr int RGB_PIN = 35;  // WS2812 DIN, M5Stack AtomS3U

void setup() {
  rgbLedWrite(RGB_PIN, 0x12, 0x34, 0x56);  // red, green, blue
}

void loop() {}
```

The smoke does not run this sketch. Its fixture writes the same RMT registers
directly (see "Not claimed").

## Run and inspect the smoke

```bash
examples/m5stack-atoms3u/firmware/build-fixture.sh   # optional: rebuild fixture
examples/m5stack-atoms3u/ci/build.sh
examples/m5stack-atoms3u/ci/test.sh
```

The test requires the UART marker `ATOMS3U_WS2812_G35_TX_DONE` and one
decoded pixel with wire bytes GRB = 34 12 56 in `result.json`. A negative
control moves the LED input to G36 and requires zero lit pixels. Logs and both
`result.json` files are under [`evidence/`](evidence/).

## Engine fix in this change

The ESP32-S3 RMT model counted `DIV_CNT` in 240 MHz core cycles. Real silicon
divides `RMT_SCLK`, which SYS_CONF sets:
`source / (sclk_div_num + 1 + sclk_div_a / sclk_div_b)`, with `sclk_sel`
1 = APB 80 MHz, 2 = RC_FAST 17.5 MHz, 3 = XTAL 40 MHz. ESP-IDF selects APB
with divider 1, so every S3 RMT waveform was 3x too short. The model now
applies SYS_CONF, and `DIV_CNT` 0 means 256. The ESP32-S3-DevKitC-1 and
Adafruit Feather ESP32-S3 RGB fixtures used `DIV_CNT` 30 to suit the old
model. With the fix, the old Feather fixture decodes no pixel. Both fixtures
now use the ESP-IDF clock setup, `DIV_CNT` 8 and WS2812 timings, and their
committed evidence is refreshed.

## Not claimed

The fast-boot fixture enters `labwired_entry` and bypasses Arduino/IDF
startup. The G41 button, G12 IR LED, SPM1423 microphone, Grove port, USB,
LED current and RF are outside the profile. No physical board was attached.
