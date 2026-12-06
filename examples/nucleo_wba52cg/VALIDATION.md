# Validation

Run from `core/`:

```bash
cargo build --manifest-path examples/nucleo_wba52cg/board_firmware/Cargo.toml --release --target thumbv8m.main-none-eabi
cargo run -q -p labwired-cli -- test \
  --script examples/nucleo_wba52cg/uart-smoke.yaml \
  --output-dir out/nucleo_wba52cg/uart-smoke \
  --no-uart-stdout
./scripts/unsupported_instruction_audit.sh \
  --firmware examples/nucleo_wba52cg/board_firmware/target/thumbv8m.main-none-eabi/release/firmware-nucleo_wba52cg-demo \
  --system configs/systems/nucleo_wba52cg.yaml \
  --max-steps 200000 \
  --out-dir out/unsupported-audit/nucleo_wba52cg
```

Expected evidence:

- PC/SP initialize correctly
- UART smoke output is deterministic
- LED/button paths are mapped and exercised

## Analog co-simulation

ADC4 is the generic `adc` model on the `stm32wba` profile (regular
software-started conversion of the first `CHSELR` channel only). The nine
UFQFPN48 ADC pads are in the chip descriptor's `analog_pins:` map, so a
solved circuit can name `board.analog.<pad>_volts`.

```bash
cargo test -p labwired-core --test analog cosim_stm32wb_g4_l0
```

The test solves the generic NTC divider and diode load line on PA0 (IN9) and
PA1 (IN8) and reads the ADC4 data register through a parked guest. The tier-1
fixture (`tests/fixtures/tier1/stm32wba52.elf`) is the firmware that drives
ADC4: clock gate, regulator, calibration, enable, and a conversion at 12 and
10 bits. No silicon capture exists for these values.
