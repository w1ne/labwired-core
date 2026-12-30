# Teensy 4.1 validation

Build and run the [two smoke checks](README.md) from the repository root.
Both must reach the step limit. Check for `OK` on LPUART6 and at least two
edges on GPIO7 bit 3. To exercise the canonical system, repeat both runs
with `--system configs/systems/teensy-41.yaml`.

For a negative control, rebuild a copy of `serial1.S` with the UART base
changed to LPUART1 (`0x40184000`). Override `--firmware` with that ELF.
The UART assertion must fail with empty output at the same step limit.

The RT1064 survival fixture uses DTCM vectors and a different UART layout.
It cannot validate this board. The smokes skip the boot ROM, clock setup
and pad muxing. They are unsuitable for flashing to hardware.

## RT1062 audio and peripheral evidence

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
