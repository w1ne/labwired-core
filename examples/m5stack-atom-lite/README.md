# M5Stack ATOM Lite (ESP32-PICO-D4)

**Demand rank:** ESP32 family, rank 1 (38% of reported MCU use). The survey
does not score this board separately. This is board depth on existing silicon,
and the first classic-ESP32 (LX6) board profile with an onboard addressable
LED.

The ATOM Lite has one SK6812 RGB LED on G27. The SK6812 uses the WS2812 GRB
wire format, so the system profile attaches the generic `neopixel` decoder to
GPIO27. The firmware sends one pixel (R=0x12, G=0x34, B=0x56) from RMT channel
0 through the GPIO matrix, with the divider on the APB clock at the 100 ns
tick that Arduino-ESP32 uses.

## Copy-paste Arduino example

Arduino-ESP32 3.x drives the LED with its built-in RMT helper:

```cpp
constexpr int RGB_PIN = 27;  // SK6812 data, M5Stack ATOM Lite

void setup() {
  rgbLedWrite(RGB_PIN, 0x12, 0x34, 0x56);  // red, green, blue
}

void loop() {}
```

The smoke does not run this sketch. Its fixture writes the same RMT registers
directly (see "Not claimed").

## Run and inspect the smoke

```bash
examples/m5stack-atom-lite/firmware/build-fixture.sh   # optional: rebuild fixture
examples/m5stack-atom-lite/ci/build.sh
examples/m5stack-atom-lite/ci/test.sh
```

The test requires the UART marker `ATOM_LITE_SK6812_G27_TX_DONE` and one
decoded pixel with wire bytes GRB = 34 12 56 in `result.json`. A negative
control moves the LED input to G26 and requires zero lit pixels. Logs and both
`result.json` files are under [`evidence/`](evidence/).

## Engine fix in this change

The classic ESP32 RMT model counted `DIV_CNT` in 240 MHz core cycles. Real
silicon divides the clock that CONF1 `ref_always_on` (bit 17) selects: APB
(80 MHz) or REF_TICK (1 MHz). ESP-IDF selects APB, so every classic RMT
waveform was 3x too short. The model now applies the selected source clock,
like the ESP32-S2 model. The same change moves `ref_cnt_rst` in the CONF1
self-clearing mask from bit 10 (inside `rx_filter_thres`) to bit 16, so the
reset value 0xF20 reads back intact.

## Not claimed

The fast-boot fixture enters `labwired_entry` and bypasses Arduino/IDF
startup. The G39 button, G12 IR LED, Grove port, USB-serial bridge, LED
current and RF are outside the profile. No physical board was attached.
