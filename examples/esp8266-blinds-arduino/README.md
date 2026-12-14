# ESP8266 smart blinds

This NodeMCU v2 sketch drives four simulated stepper inputs. The test presses
FLASH (D3, GPIO0) at cycle 300000 and releases it at cycle 700000. The sketch
advances eight half steps, switches off the coils, commits position 8 to
EEPROM and calls `ESP.restart()`. A fresh simulation starts with erased flash.
A software restart keeps that flash and reinitializes the sketch's RAM.

## Run

From this directory, with PlatformIO and the locally built `labwired` on PATH,
run the following commands. Use the ELF with its symbols intact. The SDK
handoff and restart use the symbols in the ELF.

```sh
pio run -e nodemcuv2 -e no_commit -e wrong_coil
labwired test -c test.yaml --output-dir /tmp/blinds
```

The local 80 MHz run passed 10 checks. Its UART transcript was

```text
BOOT POS=255 BTN=1
MOVE 1 3 2 6 4 C 8 9
ELAPSED_US=16284
SAVED POS=8
RESTART
BOOT POS=8 BTN=1
RESTORED POS=8
```

The `logic_edges` capture in `result.json` independently showed the following
transitions, with no dropped edges. Each row corresponds to one bit of the
mask, starting with the least significant bit.

| Output | GPIO | Rising cycles | Falling cycles |
| --- | ---: | --- | --- |
| D5 | 14 | 332155, 1464708 | 655749, 1626496 |
| D6 | 12 | 494025 | 979403 |
| D7 | 13 | 817679 | 1303057 |
| D8 | 15 | 1141333 | 1626706 |

In cycle order the masks were `1 3 2 6 4 C 8 9`. The two final writes released
D5 and D8 separately, taking the mask through `8` to `0`.

## Negative controls

Both commands below should exit with status 1 against the same assertions.

```sh
labwired test -c test.yaml -f .pio/build/no_commit/firmware.elf --output-dir /tmp/blinds-no-commit
labwired test -c test.yaml -f .pio/build/wrong_coil/firmware.elf --output-dir /tmp/blinds-wrong-coil
```

* `no_commit` printed `SKIPPED COMMIT` and rebooted with `BOOT POS=255 BTN=1`.
  All four GPIO checks passed and three UART assertions failed.
* `wrong_coil` drove D1 instead of D8. Position 8 survived restart, but GPIO15
  recorded zero edges. Only the GPIO15 assertion failed.
