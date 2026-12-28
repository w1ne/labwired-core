# Teensy 4.1 Validation Runbook

Run all commands from `core/`.

## 1) Optional: ensure soft-float target installed

```bash
rustup target add thumbv7em-none-eabi
```

Do **not** use `thumbv7em-none-eabihf` for this smoke.

## 2) Build smoke firmware

```bash
cargo build -p firmware-imxrt1064-demo --release --target thumbv7em-none-eabi
```

## 3) Run deterministic UART smoke

```bash
cargo run -q -p labwired-cli -- test \
  --script examples/teensy-41/uart-smoke.yaml \
  --output-dir out/teensy-41/uart-smoke \
  --no-uart-stdout
```

Pass criteria:
1. exit code is `0`
2. UART contains `OK`

## 4) Run firmware survival gate

```bash
cargo test -p labwired-core --test gates firmware_survival::test_imxrt1064_teensy41_smoke_survival -- --nocapture
```

Pass criteria:
1. test passes
2. UART sink contains `OK` (fixture: `tests/fixtures/imxrt1064-teensy41-smoke.elf`)

## 5) Run config-build gate

```bash
cargo test -p labwired-core --test gates board_config_gates::imxrt1064_from_config_builds -- --nocapture
```

## 6) Run direct simulation for PC/SP evidence

```bash
cargo run -q -p labwired-cli -- \
  --firmware target/thumbv7em-none-eabi/release/firmware-imxrt1064-demo \
  --system configs/systems/teensy-41.yaml \
  --max-steps 32 \
  --json
```

## 7) RT1062 audio and peripheral evidence

The RT1062 configuration maps the existing eDMA and SAI1–3 models, with
declarative DMAMUX CHCFG storage. The existing PIT model is also mapped.

Run the simulation-only mapping and audio DMA regression:

```bash
cargo test -p labwired-core --test bus imxrt_teensy41_audio_map
```

**SIM-DERIVED:** no physical capture is attached for these mappings.
DMAMUX periodic PIT triggering, SPDIF RX/TX, board-specific audio PLL timing,
and LPUART RS-485 direction gating are not validated by these tests.
A [MIMXRT1060-EVKB](https://mcuxpresso.nxp.com/mcuxsdk/latest/boards/RT/evkbmimxrt1060/index.html)
with applicable RT1062 silicon revision may provide peripheral-register
evidence; record exact part/revision, clock/reset/pin setup and probe firmware.
The Teensy's own USB checkpoint output can evidence observed behavior but
not a missing PC trace. See [the modeling guide](../../docs/peripherals.md#when-the-target-board-has-no-accessible-debug-port).
