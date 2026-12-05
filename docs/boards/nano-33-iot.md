# Arduino Nano 33 IoT (Microchip SAMD21G18A) — UART/LED smoke

A Cortex-M0+ board in the Arduino Nano form factor, built on the same
ATSAMD21G18A silicon as the Zero. On-board NINA-W102 WiFi, ATECC608A crypto
and the LSM6DS3 IMU are **not attached**; this page covers what the engine
models: the core, PORT, MCLK/PM+GCLK, SERCOM5 as Serial1, the ADC, and SysTick.

## Status at a glance

| Aspect             | Status                                                              |
|--------------------|---------------------------------------------------------------------|
| Chip yaml          | [`configs/chips/atsamd21.yaml`](../../configs/chips/atsamd21.yaml)   |
| System yaml        | [`configs/systems/nano-33-iot.yaml`](../../configs/systems/nano-33-iot.yaml) |
| Committed ELF      | `tests/fixtures/atsamd21-nano33-smoke.elf`                           |
| Validation         | `firmware_survival::test_atsamd21_nano33_smoke_survival`             |
| Tier               | **smoke-manual** — boots firmware and prints, **no silicon diff**    |

## What is proven

A bare-metal firmware performs the real SAM D21 bring-up in datasheet order —
NVMCTRL wait states, SYSCTRL.PCLKSR ready poll, GCLK SYNCBUSY spins,
PM.APBCMASK, WRCONFIG, then `CTRLB` before `CTRLA.ENABLE` on SERCOM5 — and its
`OK\n` console reaches the capture sink. The chip descriptor builds through
`Session`/`SystemBus::from_config` (`board_config_gates`), and the board LED is
declared on PA17 per ArduinoCore-samd `variants/nano_33_iot/variant.cpp`.

The ADC (`samd21_adc`) converts solved analog nets. The test
`nano_33_iot_header_a0_a1_a2_convert_the_generic_decks`
(`crates/core/tests/analog/cosim_samd21_family_analog.rs`) drives a Beta NTC
divider on A0 (PA2, AIN0), a diode load line on A1 (PB2, AIN10) and a resistor
divider on A2 (PA11, AIN19), and reads each solved voltage back from
`ADC.RESULT`. No firmware runs in that test: it writes the registers that
`analogRead()` writes (PM.APBCMASK, PORT PMUX function B, 12-bit, GAIN DIV2,
INTVCC1).

## What is not proven

No silicon diff (no Nano 33 IoT has been benched against an SWD oracle), and
no executing-fidelity differential of its own. Clock gating is a register
bank, so firmware that forgets `APBCMASK` works here and fails on hardware.
The ADC is the exception: it checks `APBCMASK` bit 16, and `sam_pm` resets the
register to 0 (silicon resets it with the ADC bit set), so firmware must set
the bit as the Arduino core does.
SERCOM SPI/I²C modes, EIC, USB, TCC/TC and DMAC are unmodelled. The ADC has
no averaging, freerun, scan, window, external reference or differential mode.

## How to run

```bash
labwired test --system configs/systems/nano-33-iot.yaml \
  --firmware tests/fixtures/atsamd21-nano33-smoke.elf
```

The onboarding smoke lives in [`examples/nano-33-iot/`](../../examples/nano-33-iot/) —
the same bring-up a user runs without a toolchain.

## Stock Arduino sketches

This page covers the bare-metal smoke on the narrow `atsamd21.yaml`
descriptor. Stock ArduinoCore-samd sketches for this board, with `Serial` on
the native USB port, run on the `atsamd21g18a` descriptor:
[`examples/arduino-nano-33-iot-bme280/`](../../examples/arduino-nano-33-iot-bme280/README.md)
and the Arduino matrix row `validation/arduino-matrix/boards/nano-33-iot.yaml`.

## Related

- [ATSAMD21G18A (Arduino Zero)](atsamd21g18a.md) — the deep SAM D21 model
