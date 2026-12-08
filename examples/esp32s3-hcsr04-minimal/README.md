# ESP32-S3 minimal sonar fixture

This small Arduino sketch measures an HC-SR04 on an ESP32-S3 and prints the
measured range over UART0. The LabWired scripts run the same firmware against
the generic `hc-sr04` GPIO device: the positive case moves the target from 25 cm
to 90 cm while the firmware is running, and the negative control moves the
sensor's TRIG connection to the wrong MCU pin and expects a timeout.

## Wiring

| HC-SR04 | ESP32-S3-DevKitC-1 |
| --- | --- |
| VCC | 5 V |
| GND | GND |
| TRIG | GPIO4 |
| ECHO | GPIO5 through a 5 V to 3.3 V level shifter or resistor divider |

Do not connect the HC-SR04's 5 V ECHO output directly to an ESP32-S3 GPIO.

## Build and run the regression

PlatformIO Core 6.2.0, Espressif32 8.0.0 and the package versions in
`firmware/platformio.ini` build the firmware.
From the repository root run:

```sh
examples/esp32s3-hcsr04-minimal/ci/test.sh
```

The script verifies the committed ELF, partition-table, DROM and source
checksums and runs both tests through `labwired test`. Keeping the table beside
this Arduino app lets the existing S3 test runner select the factory partition
layout without changing the layout used by other S3 firmware fixtures. To
rebuild both artifacts and their manifest:

```sh
examples/esp32s3-hcsr04-minimal/ci/build-firmware.sh
```

The build starts clean, fixes the build timestamp, normalizes source paths and
omits debug information while retaining symbols needed by the simulator. CI
rebuilds with the pinned toolchain and byte-compares both artifacts and the
manifest against the committed fixture. Run the same check locally with
`examples/esp32s3-hcsr04-minimal/ci/verify-rebuild.sh`.

The baseline `system.yaml` placement explicitly sets 240 MHz, matching the
firmware's clock; `system-default-clock.yaml` and
`sonar-distance-change-default-clock.yaml` omit the device-level `cpu_hz` so
the test suite also verifies generic propagation of the system/chip clock to
attached external devices (plus an 80 MHz mismatch control).
The fast-boot harness uses ROM thunks and the checked-in Espressif S3 DROM
image documented in `crates/core/roms/esp32s3/README.md`; the test pins that
image so a host environment override cannot change the dependency.
The positive test checks that a 90 cm stimulus was applied and parses the
firmware's timestamped UART measurements within 1 cm: the 25 cm reading must
precede the stimulus and the 90 cm reading must follow it. The negative control
requires multiple `SONAR_TIMEOUT` lines and no `SONAR_CM` output when
the sensor's TRIG is miswired. This is regression evidence for the simulator's
generic HC-SR04 attachment and GPIO timing path; it does not measure a physical
sensor or establish real-board distance accuracy.
