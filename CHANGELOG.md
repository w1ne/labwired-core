# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.29.0] - 2026-12-31

See the [release notes](docs/releases/v0.29.0.md) for scope and upgrade checks.

### Added

- DBC decoding, shared H7 FDCAN message RAM, S32K3 FlexCAN and H7 Ethernet DMA.
- STM32H747 and RT1176 secondary-core startup and shared memory.
- STM32L476 composite USB enumeration and loopback USB/IP.
- Cross-vendor BLE advertising, PCAP export and radio replay with clock drift.
- Selected Ethos-U55 and U85 operators and EFR32 radio startup registers.

### Changed

- Skip redundant pending-frame scans during synchronized radio bursts.

### Removed

- **Breaking change.** The CPU-free Flex runtime, `flex-host`, Rust Flex APIs,
  `WasmFlexRuntime` and `wasm_block` execution have left Core. Keep dependent
  projects on v0.28.0 until migrated.

### Fixed

- Missing SysTick mappings, RP2040 fixture PLL initialization and STM32L476
  USB PHY configuration readback.
- Cortex-M instruction fetch faults, Nordic BLE wire order and SPI selection
  on repeated high chip-select levels.

## [0.28.0] - 2026-12-26

See the [release notes](docs/releases/v0.28.0.md) for installation and migration.

### Added
- ESP32-S31 (`esp32s31`): two RV32 harts with CLIC and dual interrupt
  matrices, Zba/Zbb/Zbs, Zcb, Zcmp and RV32F. The
  [ESP-Mosaico example](examples/esp32s31-mosaico-button-led/README.md) boots
  Espressif's unmodified button and LED app. The ROM and app ELFs are supplied
  by the user. Radio and PIE execution are not modeled (#2596, #2598, #2599,
  #2600).
- ATmega168, ATmega644P and ATmega1284P chip descriptors, on extended classic
  AVR peripherals (#2591, #2593).
- nRF54L15 firmware can transmit legacy BLE 1M advertising through the secure
  RADIO. Reception, connections, 2M and Coded PHY are not modeled (#2615).
- A World can run several classic ESP32 nodes with `profile: arduino-esp32`
  (#2594). DAC voltages propagate to other nodes (#2585). Environment results
  include `world_signals`, with timed GPIO transitions and motor observations
  (#2584, #2587).
- A part pack can carry its behavior as a WebAssembly module with the
  [`wasm_block`](docs/part-packs.md#parts-that-are-code) primitive on Flex I2C,
  SPI and UART buses (#2635). Only the I2C path has its own tests.
- Flex SPI buses accept a chip-select pad (`cs_signal`). Buses can name their
  pads, so transfers appear as SCK/MOSI/MISO, SDA/SCL or TX levels in the
  digital trace (#2639, #2640).
- `supply_mv` rescales ratiometric Flex analog parts, and
  `WasmFlexRuntime.device_artifacts` exposes display pixels to the browser
  (#2627, #2630).
- `result.json` records hobby servo pulses in `analog_series` as
  `servo.<id>.pulse_us` (#2626).
- ARM semihosting `SYS_EXIT_EXTENDED` ends native and browser runs with the
  firmware's exit code (#2621).
- `labwired_core::telemetry` defines one frame format for logic, analog and
  serial observations. See the [contract](docs/telemetry-contract.md) (#2618,
  #2619).
- VL53L0X supports back-to-back and timed ranging (#2636, #2638).

### Changed
- **Skipped sleep cycles now count toward `max_steps`.** A script whose firmware
  sleeps can stop earlier than on v0.27.0. If it ends on `max_cycles`, set
  `max_steps` above `max_cycles` (#2604).
- Sleeping ARM, RISC-V and Xtensa cores skip to the next event (#2604).
  GPIO devices that only use timers are serviced at their deadlines (#2608).
- ESP32-C3 ADC conversions use the selected attenuation. Raw counts at 0, 2.5
  and 6 dB change. Raw counts at 12 dB, the Arduino default, do not (#2629).
- A World rejects a UART cross-link that shares a port with a timed UART
  network. Rust callers that build UART link records with struct literals must
  add four new fields (#2586).

### Removed
- 7,810 repository files: old run logs, finished plans and unused scripts. They
  remain available in the v0.27.0 tag (#2633).

### Fixed
- nRF52 EGU, TIMER, TEMP, RTC, SAADC, GPIO, SPI chip select and legacy UART
  receive wake; the SAMD SPI clock; AVR software SPI chip-select release; and
  Cortex-M `SYSRESETREQ` readback and `ICSR.RETTOBASE`. Most of these fixes
  come from CrispStrobe and Oussama Kallel (#2621).
- RP2040 and RP2350 route a GPIO chip select to SPI devices (#2620). RP2040 I2C
  follows the SCL rate (#2610), and USB CDC requests reach the interface the
  device declares (#2617). RP2350 SPI and I2C edges appear on the pads at the
  cycles they occupy (#2641).
- Classic ESP32 Arduino sketches that call `WiFi.softAP()` reach `setup()`
  output (#2616). Wi-Fi radio traffic is not modeled.
- ESP32-C3 `analogReadMilliVolts` returns calibrated values at every
  attenuation (#2629). C3 boot snapshots keep SHA state (#2611).
- Serial sensors on ESP UARTs accept stimulus inputs, and an unconnected data
  pin no longer passes bytes (#2625).
- ST7789 and tri-color e-paper displays keep their data when firmware raises
  chip select between bytes (#2642, #2645). WS2812 strips show a frame when
  every LED has its data (#2597).
- STM32 inputs no longer follow a stale output latch (#2612). Analog inputs
  keep the divider gain (#2613).
- A Flex device input at its default value is no longer treated as a drive. An
  INA219 with both inputs bound now reports the applied current (#2624).

## [0.27.0] - 2026-12-15

See the [release notes](docs/releases/v0.27.0.md) for installation and migration.

### Added
- `World::from_resolved_with_machines` schedules prebuilt machines alongside
  resolved firmware nodes. Supply each node once and give every participant
  a positive clock frequency. Boot profiles apply only to resolved nodes (#2575).
- World can observe SPI, I2C and PWM on GPIO nets and sample a DAC or GPIO
  output at another node's ADC (#2573). ESP32 TWAI controllers can exchange
  timed CAN frames with STM32H563 FDCAN (#2569).
- The [IEEE 802.15.4 replay](tools/network-packet-replay/README.md) models
  60,000 sleeping sensors, 25 routers and 10 virtual hours. It records lost
  samples, retries and delivery latency. The [CC2538 fixture](tests/fixtures/ieee802154-mixed/README.md)
  tests firmware separately against a behavioral endpoint (#2349).
- `labwired test` can export SPI and I2C byte events with `--bus-trace-out`
  (#2011). Environment results include timed CAN frames and optional GPIO
  captures selected by `--world-gpio NODE:PERIPHERAL:PIN` (#2393).
- Flex runs portable WebAssembly firmware against shared device and circuit
  models (#2021). Use `inputs.flex` for portable tests and `inputs.system`
  or `inputs.chip` for target instructions. The [Flex UART](docs/flex-uart.md)
  transports 8N1 bytes and supports explicit console input.
- Native and browser hosts can run supported analog models through
  `config.solver: ngspice` (#2526). The [solver guide](docs/cosimulation_plugins.md)
  describes host dependencies, time limits and snapshot restrictions.
- ESP8266EX profiles cover NodeMCU v2/v3, D1 mini and ESP-01 (#2574).
  The [NodeMCU example](examples/esp8266-blinds-arduino/README.md) exercises
  GPIO sequencing and EEPROM persistence across a software restart.
- New firmware examples exercise [CH32V203C8T6](examples/ch32v203c8t6/README.md)
  GPIO, USART, SPI DMA, PWM, ADC and I2C, plus the [Arduino Nano 33 BLE Rev2](examples/arduino-nano-33-ble-bme280/README.md)
  USB CDC console with a BME280 sensor. CH32V003 adds I2C and SPI controller
  tests (#2201, #2218). ESP32-C3, C5, C6, C61 and S3 profiles add ADC pin
  mappings (#2248, #2264, #2255, #2251).
- The in-core/ngspice device differential now covers coupled inductors (`K`), a PNP stage, a CMOS inverter (PMOS against NMOS) and a P-channel JFET follower. Measured with ngspice-42 as a fraction of full scale: transformer 5.9·10⁻⁴ %, PNP follower 8.0·10⁻⁵ %, CMOS inverter 2.6·10⁻³ %, PJF follower 6.1·10⁻⁵ %. The PJF case fails by 21 % of full scale under the old `VTO` convention below, so it is also the negative control for that fix.
- The generic Beta NTC divider and Shockley diode load line that 16 board examples share now have a native ngspice reference variant on NUCLEO-F401RE: `examples/nucleo-f401re/analog-ntc-diode-ngspice.yaml` with `ntc-beta.cir` and `diode-load-line.cir`. `ngspice_solves_the_generic_ntc_and_diode_decks_the_in_core_engine_solves` compares the routed `board.analog.pa0_volts` and `pa1_volts` at 0, 25 and 60 °C. Measured with ngspice-42: the NTC route agrees to 4.4·10⁻¹⁶ V and the diode route to 2.1·10⁻⁷ V once the deck pins `.options temp=26.85 tnom=26.85` to the in-core engine's 300.00 K; ngspice's 27 °C default alone moves the diode by 0.3 mV. This extends replacement coverage beyond the Flex fixtures; it is one deck shape, not board-parity evidence.
- The source-pinned HeyPCB ESP32-S3 LDR sensor-network Flex project has the same reference-solver variant: `system-ngspice.yaml` with `ldr.cir` solves the U4/R6/C7 divider and transient on ngspice through the same `labwired test --script` workflow and named ports. `labwired_test_runs_the_heypcb_ldr_network_deck_on_ngspice` requires the same ADC counts and instrument counts as the in-core manifest, the `source.sha256` netlist pin, and the 0 / 0.5 / 100000 lx range stop on both engines. Measured: bright deviation 4·10⁻⁷ V at 3.95 ms and transient sample 3.6·10⁻³ V (in-core backward-Euler lag); the dim case is still 1.2·10⁻⁴ V from settling and reads the same ADC count.
- The source-pinned HeyPCB ESP32-S3 NTC Flex project now has a reference-solver variant: `system-ngspice.yaml` with `ntc.cir` solves the same R6/U4/C7 network on ngspice through the same `labwired test --script` workflow and named ports. `labwired-cli`'s `labwired_test_runs_the_heypcb_ntc_deck_on_ngspice` requires the same `loop` results, console text and instrument counts as the in-core manifest, the `source.sha256` netlist pin, and the 61 °C range stop on both engines. Measured: settled scope deviation ≤ 2·10⁻⁷ V, range-script fastest transient 1.05·10⁻² V (in-core backward-Euler lag).
- ngspice models declare their input domain: `config.input_ranges` (`min`, `max`, `unit`) on an `adapter: ngspice` model. The shared latch refuses a boundary outside it on both the native host and the browser callback, so a deck taken from one datasheet row no longer extrapolates. The committed LDR example declares 1-100 lx, and `cosim_ngspice::a_photoresistor_deck_matches_the_in_core_curve_within_its_range` proves the behavioural deck matches the in-core `photoresistors` curve at 1, 10 and 100 lx and refuses 150 lx on both engines.
- The second bounded element also has an ngspice deck: [`examples/cosim-ngspice-ntc`](examples/cosim-ngspice-ntc/README.md) writes the NCP18XH103F03RB beta curve as a behavioural current and declares 10-60 °C. `cosim_ngspice::a_thermistor_deck_matches_the_in_core_curve_within_its_range` proves it matches the in-core `thermistors` curve at 10, 25 and 60 °C and refuses 61 °C on both engines; `cosim_ngspice::flex_ntc_divider_runs_on_native_ngspice` runs the same network through `FlexRuntime` with its named ports, oscilloscope channel, source pin and range stop.
- Flex run reports pin the circuit they solved: each model whose adapter loaded a SPICE netlist carries `source.kind`, `origin`, `bytes`, `sha256` and, for a file, `path`. Editing an `adapter: ngspice` `model:` file now changes the report even when the manifest is unchanged.
- `labwired test --vcd` on a Flex project now writes one waveform file for both instruments: the logic-analyzer edges under scope `flex` and the oscilloscope samples under scope `analog`, each analog variable named for its port and unit. Previously the VCD held only digital edges, so opening it for an analog project showed no sensor voltage; `--analog-trace` still writes the analog-only export. A dropped analog capture is marked in a VCD comment and has no value before its oldest retained sample, matching the digital gap rule.

### Fixed
- Reprogramming the nRF52 RTC or rearming a single UART wake no longer
  leaves superseded events queued. Independent channels retain their events.
- Device output changes reach direct device-to-device wires. Releasing
  chip select on AVR discards partial software SPI bytes across GPIO ports.
- ESP8266 A0 and TOUT share the modeled external ADC channel. The model
  assumes an ideal 0–1 V input at the chip pin and excludes board dividers.
- Cortex-M now installs SysTick if the descriptor omits its register window.
  Explicit clock and calibration values remain in force (#2525, #2528).
- Linked ESP32 UARTs keep protocol bytes separate from console output
  (#2566, #2567). A one-way UART link retains its direction after a bus
  reset (#2563).
- The loader rejects flash offset and segment-end overflow before placement
  (#2537).
- A Flex manifest accepts `config.trace_samples` on an `adapter: analog` model, as the analog adapter and the oscilloscope documentation already promised. Flex refused the key as unknown, so a project could not raise its 20,000-sample capture depth. The value must be a positive u32; the ring is shared by every analog model and never shrinks below its default.

### Changed
- Set the optional `uart_cross_link` direction to `a_to_b` or `b_to_a` for a
  one-way connection. Omitting it preserves two-way traffic (#2562).
- Part packs that declare `pwm_servo` must provide `defaults`. Unknown
  calibration keys now fail validation. Presets may still override individual
  values from the defaults (#2412).
- Rust callers constructing configuration structs directly must account for
  new fields. To retain previous behavior, set `BoardIoBinding.emission`,
  `SystemManifest.max_peripheral_tick_interval` and the `GpioNetConfig` fields
  `protocol`, `bus`, `role`, `mode` and `lsb_first` to `None`. YAML manifests
  can omit these fields.
- **P-channel JFET `VTO` follows SPICE**: a `PJF` card's `VTO` is now read in the channel's own frame, as ngspice reads it, so a depletion PJF has `VTO < 0` and the default is -2 V for both `NJF` and `PJF`. Before, the in-core engine expected `VTO > 0` for `PJF` and negated it, so a vendor PJF card copied from a SPICE library was a different device in-core (measured: 2.53 V disagreement with ngspice on a source follower). Decks that wrote `PJF(VTO=+2)` for the old convention must now write `VTO=-2`.
- **CH32V003 pads read a driven voltage**: the F4P6 descriptor and its three package variants declare `io_voltage_v: 3.3` and the datasheet's affine `gpio_input_thresholds` (WCH CH32V003DS0 V1.8, Table 3-16). A co-simulation model that drives PC4/PC3 through `board.gpio_in` now binds and sets the pin, instead of refusing the deck with `NoInputThresholds`.
- **BMP280 is drivable**: `pressure` (hPa) and `temperature` (°C) SimInput channels. The raw ADC words are the exact inverse of Bosch's integer compensation at the part's calibration block (same derived-program path as BME280), so firmware running the standard Bosch math reads the stimulus back. Defaults 25 °C / 1013.25 hPa (was the constant raw word 0x80000).

## [0.26.0] - 2026-11-15

### Release highlights
- Multi-MCU systems now exchange timed GPIO, SPI, I2C, UART and CAN traffic;
  ESP32-C3 nodes can connect and exchange BLE GATT data. The Python SDK and
  pytest integration use the same core, including multi-node worlds.
- Source debugging, GDB watchpoints, firmware branch coverage and LCOV/Cobertura
  exports improve fault diagnosis and regression reporting.
- New CPU and board paths include PIC16/PIC18/PIC24, RV64, AArch64,
  Cortex-R5F, Renesas RX, MIPS32 and CH32V003. Coverage remains specific to the
  documented board and firmware tests. Native ARM system execution is opt-in.
- Analog work adds device models, supply-aware reset, motor winding circuits,
  routed resistance and INA219 circuit coupling. New parts include the
  STM32G0B1RE/TIOL112 IO-Link path, ACS712, joystick and limit-switch models,
  expanded sensor/display sets and OV3660 camera JPEG output.
- Recent compatibility fixes cover ESP32 Arduino/IDF 5 startup, NVS persistence,
  RP2040 boot ROM and flash operations, AVR EEPROM/watchdog behavior, servo pulse
  timing and AHT20 initialization.
- See [the release notes](docs/releases/v0.26.0.md) for migration details and
  links to the merged changes. The detailed entries below preserve each
  feature's scope and limitations.

### Added
- Stock Arduino cores on more boards: Arduino Zero (SAMD21, #1739), Teensy 4.1
  (i.MX RT1062, #1745), NUCLEO-C031C6 (first STM32C0, #1756), Arduino Mega 2560
  Timer0/1/2 PWM on its pads (#1737) and an executable NUCLEO-F446RE smoke
  (#1864). Each board's Arduino matrix row lists the levels that pass.
- nRF54L05 and nRF54L10 application-core subsets (#1865) and a CONTROLLINO MINI
  logic profile (#1886).
- One analog circuit can now be shared by several MCU nodes in a world (#1833).
  Resistors take temperature coefficients (#1900), external-device power rails
  switch atomically at analog boundaries (#1837), and BLDC shafts couple to
  shared analog worlds (#1836).
- STEP/DIR drivers get travel stops, a startup position and limit-switch
  outputs (#1866), and count real STM32 BSRR edges (#1906).
- Native firmware/physics co-simulation with typed PCA9685 telemetry (#1881).
- Classic ESP32 RMT transmit channels drive GPIO and NeoPixel/WS2812 LED
  strips, with decoded WS2812 output checks through the GPIO path (#1692).
- Batch 5: ten more declarative parts, closing the high-demand list. LoRa:
  `sx1276` (the LoRa register page with §6.4 reset values, RSSI / packet RSSI /
  SNR from stimulus, write-1-to-clear RegIrqFlags, TX → TxDone) and `sx1262`
  (the SX126x command interface: status byte, SetStandby/Fs/Rx/Tx/Sleep,
  Read/WriteRegister over Table 12-1, packet type, IRQ status with a DIO1 pin,
  RSSI, BUSY); neither has an RF air link. ADCs: `mcp3008` (Figure 6-1 SPI
  read, single-ended and differential) and `ads1256` (RREG/WREG/RDATA, MUX,
  PGA, DRDY pin). Sensors: `bmi160` (accel/gyro/temperature with CMD power
  modes), `bmm150` (suspend-mode Chip ID, data through a reference trim unit
  that Bosch's compensation recovers exactly) and `veml6075` (UVA/UVB).
  Drivers: `ht16k33` (I²C display RAM and setup commands), `sk6812` (RGBW,
  32 bits per LED) and `tm1638` (STB/CLK/DIO bit-bang, 8-digit artifact).
  `crates/core/tests/parts_batch5.rs` gives each a register-level smoke check
  and a negative control that must fail against a part answering only 0x00
  or 0xFF (a 24-bit decoder / deaf strip for the SK6812, a TM1637 / deaf
  panel for the TM1638), plus a stimulus test per part. Each part has a
  `docs/parts/` page.
- `behavior.spi.miso_var` for `spi_device` message parts: the reply byte is a
  variable read after that byte's `frame` rules ran, so MISO may depend on
  the byte being clocked in (the MCP3008's B9:B8) or on earlier command bytes
  (the ADS1256's two-byte RREG, the SX1262's ReadRegister). Validated at load:
  frames-only parts, a declared variable.
- `led_strip` `nrz_gpio` accepts `timing.bits_per_pixel: 32`: an RGBW part
  shifts four bytes per LED and carries the fourth as `LedPixel::white`;
  three-colour strips are unchanged. New artifact formats `sk6812_rgbw` and
  `tm1638_grid`.
- Three displays as declarative `configs/devices/*.yaml` descriptors on the
  existing `display` primitive, no engine change: `st7735` (Sitronix ST7735R,
  128x160 RGB565, 4-wire SPI), `gc9a01` (GalaxyCore GC9A01A, round 240x240
  RGB565, 4-wire SPI; the GC9A01A lists no SWRESET) and `oled-ssd1309`
  (Solomon Systech SSD1309, 128x64 mono, I²C; no charge pump, resets to page
  addressing). `crates/core/tests/everyday_display_set.rs` drives each through
  a real CASET/RASET/RAMWR (or page/column pointer) sequence and checks the
  exact frame-memory bytes. Its negative control requires every check to FAIL
  against a panel that reads all 0x00 or 0xFF, including one with live flags
  over mute memory. Each part has a `docs/parts/` page. SSD1327 remains unavailable because it needs a 4-bit grayscale pixel
  format. SK6812 RGBW support is included in the batch 5 entry above.
- Four more everyday I²C parts as declarative `configs/devices/*.yaml`
  descriptors: `mpu9250` (accel/gyro/temp; AK8963 magnetometer not modelled),
  `ens160` (TVOC/eCO2/AQI, live only in STANDARD mode), `ina260` (fixed-LSB
  current/power, integrated shunt) and `ina3221` (three channels, 13-bit
  left-aligned words, shunt-voltage sum). Each has a smoke check, a
  `*_tracks_stimulus` test and the 0x00/0xFF negative control in
  `everyday_sensor_set.rs`, plus a `docs/parts/` page. AM2320 and VL53L5CX
  were evaluated and not added: the `i2c_device` primitive cannot model them
  truthfully.
- Five more declarative parts on existing primitives, no Rust model:
  `mcp23017` (16-bit I²C GPIO expander; IODIR-gated output pads), `pcf8575`
  (16-bit quasi-bidirectional expander; byte-pair writes, alternating
  port 0 / port 1 reads), `ads1015` (12-bit sibling of the ADS1115;
  left-justified result, MUX + PGA), `uln2803` (8-channel inverting
  Darlington sink, `logic_gate`) and `rfm95` (RFM95W / SX1276 SPI register
  shell, no RF air link). Each is in `everyday_sensor_set.rs` with a smoke
  check, a negative control and a stimulus test; the SPI and GPIO parts get
  their own stand-ins. MCP3008 and ADS1256 are included in the batch 5 entry above,
  which adds the required SPI reply handling.
- Nine everyday I²C sensors as declarative `configs/devices/*.yaml` parts, no
  Rust model: `sht40`, `bme680` (T/P/H; gas not modelled), `icm42688`,
  `icm20948` (accel/gyro/temp; magnetometer not modelled), `sgp40`, `tsl2591`,
  `dht20`, `pmsa003i`, `ina226`. Each file header cites its datasheet
  sections, and each part has a page under `docs/parts/`.
  `crates/core/tests/everyday_sensor_set.rs` runs a register-level smoke check
  per part (device IDs, measurement words, CRC / check codes). It also runs a
  negative control that requires every check to FAIL against a part that
  answers only `0x00` or only `0xFF`. The BME680 is checked against a
  line-for-line port of Bosch's integer compensation over 480 T/P/H points.
- GDB watchpoints (`Z2`/`Z3`/`Z4`, write/read/access) on the RSP server,
  software-tracked by the bus accessors: ranges up to 4 KiB (a single 2 KiB
  object fits one request) and 16 concurrent ranges, debugger `M`/`m` never
  tripping them, and stops that are post-retirement (Thumb-16 `PC = store + 2`)
  with a bare SIGTRAP and no `watch:` annotation. `P` single-register writes
  really work now (the `reset $pc` path; before, the stub answered the empty
  envelope and changed nothing). Six pinned RSP conformance scenarios for
  renode #51/#52/#57/#70/#74/#978 run under
  `cargo test -p labwired-gdbstub` (`crates/gdbstub/tests/rsp_conformance.rs`),
  and `docs/gdb_integration.md` carries the honest client matrix backed by
  those runs: CI covers the RSP side, `scripts/gdb-conformance.sh` is an
  optional `gdb-multiarch` batch smoke that skips without the tool, and every
  other client (arm-none-eabi-gdb, CLion, cortex-debug, LLDB) stays `untested`
  until someone runs it.
- `--log-timestamps {none,virtual,real,both}` on `labwired run` and
  `labwired test` (default `none`): human-readable stderr event/log lines are
  prefixed `[t=virt=1.500000000s|real=+0.123456789s]` — only the components
  the selected mode asks for. Virtual time derives from committed
  cycles and the declared `cpu_hz` and is byte-stable across runs; real time
  is wall-clock and explicitly not comparable. `result.json` carries
  `virtual_time_ns` / `host_time_ns` only when the flag requests them, so
  default artifacts stay byte-identical (locked by the determinism guard,
  which now hashes stdout too).
- Read-only memory regions: `cpu_writes: allow|warn|fault` on a chip YAML
  `flash:` / `ram:` region (default `allow`). A CPU store into a `fault`
  region raises the existing precise BusFault and the fault verdict names the
  reason (`data access at 0x0800_1000 (BFAR valid; store to read-only
  flash)`); `warn` commits the store, counts it and logs once per region.
  Violation records land in `result.json` under `memory_policy` (absent on
  default configs, so existing runs stay byte-identical; the record names the
  store address plus the boundary PC and cycle). The Cortex-M RAM store fast
  paths, the RISC-V coalesced-store fold and the JIT lanes defer while a
  non-default RAM policy is in force, so the interpreter's gate owns every
  store; loader writes bypass by construction and the generic DMA request
  path bypasses (it is hardware, not the CPU). Proven end-to-end by
  `crates/cli/tests/readonly_flash_e2e.rs` on a CI fixture chip whose flash
  is `fault`, and runnable via `examples/readonly-flash/` (renode#787).
- Firmware branch coverage that counts every conditional branch, measured on
  the unmodified ELF (`docs/howto/firmware-coverage.md`,
  `examples/coverage-brake-ecu`). The branch list comes from decoding the ELF
  (Thumb `B<cond>`/`CBZ`/`CBNZ`, RISC-V `B*`/`C.BEQZ`/`C.BNEZ`; function
  symbols, `$t`/`$x`/`$d` mapping symbols and DWARF line sequences, so
  assembly with line info is included), so branches no test reached count
  against coverage (`BRDA:…,-`) instead of disappearing. The decoder was
  checked against llvm-objdump on all 81 committed ELFs with line info:
  18,195 of 18,195 two-outcome branches, no extras, no wrong targets
  (`crates/loader/tests/branch_sites_fixtures.rs`). Lines and functions now
  carry hit and call counts.
- `labwired coverage merge`: merge LCOV files from many runs (and from
  gcov/llvm-cov host tests), list every branch the tests never took with the
  tests that ran its line, write LCOV / Cobertura / JSON, and fail CI with
  `--fail-under-lines` / `--fail-under-branches`. Same counts as `lcov -a`
  once its per-test records are summed. `labwired test --coverage` also writes
  `coverage.cobertura.xml` (valid against `coverage-04.dtd`) and names each
  run's `TN:` after its script.
- STM32 DMA arbitration, F4 stream FIFOs, transfer errors, DMAMUX
  generators and synchronisation, GDMA descriptor errors. Each STM32 DMA
  controller (F1/L4/G0 `dma`, F4/F7 `stm32f4_dma`, H5/U5 `gpdma`) moves one
  item per arbitration slot, to the channel or stream with the highest
  software priority (`CCR.PL`, `SxCR.PL`, `CCR.PRIO`) and then the lowest
  number; a request that loses the slot stays latched. An item that faults
  on the bus sets `TEIF` (GPDMA `DTEF`) and disables the channel or stream
  (bus plumbing: the bus tells the issuing controller,
  `Peripheral::dma_transfer_error`). F4 streams model the 16-byte FIFO
  (`DMDIS`, `FTH`, live `FS`, `PBURST` / `MBURST` INCR4/8/16, packing when
  `PSIZE` ≠ `MSIZE`, `FEIF` for a forbidden `FTH` / `MBURST` / `MSIZE`
  combination, an overrun or an underrun, `FEIE`), force `MSIZE` = `PSIZE`
  and no bursts in direct mode, flush a P2M FIFO when `EN` is cleared (`EN`
  reads 1 until the stream stops, `TCIF` set), and run memory-to-memory
  through the FIFO (new `DmaDirection::Load` / `Store` items,
  `Peripheral::dma_load_data`). The G0 DMAMUX request generators
  (`RGxCR`) and synchronisation (`CxCR.SE`, `SYNC_ID`, `SPOL`, `NBREQ`,
  `EGE`, `CSR` / `RGSR` overruns) take EXTI lines 0..15 (the G0 EXTI now
  answers `exti_line_source`) and the channel events `dmamux_evt0..3`. The
  ESP32-C3 / C6 GP-SPI2 GDMA path raises `IN_DSCR_ERR` / `OUT_DSCR_ERR`
  (owner check, a descriptor, buffer or next link outside internal SRAM),
  `IN_DSCR_EMPTY`, and `OUT_EOF` only for a `suc_eof` descriptor. New
  end-to-end net test `env-spi-f4-dma.yaml` (F401 master: two streams
  complete by priority, then SPI1 through the FIFOs in INCR4 bursts, against
  the G071 DMA slave). Behaviour change: an F4 memory-to-memory transfer now
  takes its FIFO drains as extra slots, and an F4 stream disabled by
  software sets `TCIF` as on silicon.
- OV3660 JPEG output. With `PIXFORMAT_JPEG` the `ov3660` part streams real
  baseline JPEG frames (YCbCr 4:2:2, quantised by `COMPRESSION_CTRL07`)
  instead of no frames, sized so `esp32-camera` finds SOI and EOI the way it
  does on silicon (zero padding to the DMA block, a COM segment for the one
  length its PSRAM path cannot size). Espressif's `take_picture` runs in JPEG
  mode: 320x240 frames that decode with Pillow and `jpeg-decoder`. The encoder
  is `peripherals/jpeg_baseline.rs`; `jpeg-decoder` is a new dev-dependency
  for its tests.
- RTC IO MUX and RTC GPIO on the classic ESP32 and the ESP32-S3
  (`peripherals/esp_rtc_io.rs`, `esp32_rtc_io` at 0x3FF4_8400 replacing the
  round-trip stub, `esp32s3_rtc_io` at 0x6000_8400 in place of the RTC_CNTL
  catch-all). The SVD register map and reset values (unit-tested against the
  vendored SVDs); a pad whose `MUX_SEL` is set is driven by
  `RTC_GPIO_OUT` / `ENABLE` (+ `_W1TS` / `_W1TC`), `PAD_DRIVER` open drain
  and `RUE` / `RDE` pulls instead of `GPIO_OUT` / `GPIO_ENABLE` and the GPIO
  matrix, on a probe and on a world `gpio_net`; `RTC_GPIO_IN` and `GPIO_IN`
  read it through `FUN_IE`; `RTC_GPIO_PINn.INT_TYPE` latches
  `RTC_GPIO_STATUS` (no CPU interrupt: neither part routes it to one); the
  classic `HOLD` bits freeze the RTC output stage. Classic RTC GPIO numbers
  follow `rtc_io_desc` (GPIO0 is RTC_GPIO11, bit 25). The GPIO model of each
  part takes the shared state through `Peripheral::rtc_io_pads` /
  `attach_rtc_io_pads`, no downcast. `env-rtc-gpio-esp32-esp32s3.yaml` runs
  RTC GPIO between the two parts and hands a pad from the RTC domain back to
  the digital one.

### Changed
- Classic ESP32 RTC-capable pads (GPIO0, 2, 4, 12..15, 25..27, 32, 33) take
  their pull from RTC_IO `RUE` / `RDE` in the digital domain too (ESP32
  errata 3.6; ESP-IDF `gpio_pullup_en` writes them there), from the silicon
  reset values on: GPIO0, GPIO14 and GPIO15 pulled up, GPIO2, GPIO4, GPIO12
  and GPIO13 pulled down. A released input there now reads its pull and shows
  it on a net, where it read the last outside level (0) before.
- The `gpio-net-buses` Xtensa firmware clears RTC_IO `MUX_SEL` before using
  an RTC-capable pad digitally, as `gpio_config()` does (`RTC_DIGITAL` in
  `src/esp32x.inc`). The ELFs whose pads have an RTC function were rebuilt:
  the S3 GP-SPI2 / I2C0 ones (GPIO8..13) and the classic bank-1 ones
  (GPIO32..36, GPIO39); the rest are byte-identical.

### Performance
- Cortex-M skips fixed-point poll loops: a loop that waits for a RAM word only
  an interrupt changes (`HAL_Delay`, Arduino `delay()`, a `b .` park). At a
  loop head the core runs one iteration on a read-only view of plain memory;
  it is refused on any store, device access, pending or changed exception, or
  if it does not come back to the head in the state it left. The machine
  then skips whole iterations up to the next interrupt or event deadline, and
  the CLI counts them as steps, so `max_steps` stops where it did. Outputs are
  identical to a run with no skip (`LABWIRED_IDLE_FAST_FORWARD=0`). STM32
  Arduino blink labs: H563 24x, U545 10x, G474 7x, F401 4x less CPU.
- `labwired test` on a Cortex-M bare ELF (the hosted `labwired_run` path for
  STM32, RP2040, nRF and EFR32 boards) takes `cycles`/`instructions` from the
  machine's counters instead of a per-step observer. Where the bus's per-cycle
  tick has no work of its own (no CAN tester or bridge, no GPIO device needing
  service) it also plans CPU windows at the bus's max-safe interval with exact
  boundaries (`Machine::exact_batch_boundaries`): each batch ends after an
  instruction that touches a device, windows already end at scheduler and
  interrupt deadlines, every boundary ticks, and the bus keeps interval 1 so
  peripherals pace events as before. UART, GPIO edges, final CPU state and
  stop reason are identical with `LABWIRED_HOSTED_FAST=0`; result.json
  `cycles` becomes the machine clock (the observer over-counted Cortex-M
  cycles up to 10x) and `instructions` now counts exception-entry steps.
  STM32 and RP2040 labs run 1.5-5x faster.
- `labwired snapshot capture --profile arduino-esp32` (the hosted
  `labwired_run` path for a classic ESP32 without watches, stimuli or
  acceptance) advances in chunks with the idle and CCOUNT poll-loop skips
  instead of one instruction per call. A step is still a machine cycle, so
  `--steps`, `--progress-every` and the captured state land on the same
  cycle. `LABWIRED_IDLE_FAST_FORWARD=0` and `--trace-out` keep single steps.
  The four-servo lab: 10 s simulated in 1.3 s (was ~110 s).
- `labwired test` on a classic ESP32 (the hosted `labwired_run` /
  `labwired_verify` path, including the `arduino-esp32` profile with loopTask
  on PRO_CPU) runs the idle and CCOUNT poll-loop skips, as every other test
  path already did (`LABWIRED_IDLE_FAST_FORWARD=0` opts out). Metrics come
  from the machine's counters instead of a per-step observer, and a step is a
  machine cycle, retired or skipped, so every advance call, assertion check,
  settle window and `max_steps` lands on the same cycle as a run with no
  skip. result.json is unchanged except `metrics.pc_samples` and
  `metrics.peripheral_accesses`, which count retired work. The four-servo lab
  (d26Wk2eXNiFS): 10 s simulated in 1.4 s, was ~450 s.
- A dual-core machine no longer runs in lockstep while the secondary core
  busy-waits on CCOUNT and the primary is busy. The secondary's proven poll
  loop is deferred: the primary runs alone, and the secondary catches up
  when the deferral ends (before its CCOMPARE0 edge, when a byte its loop
  reads changes, when an interrupt it takes becomes pending, or at the end of
  the advance). Servo edge stamps are identical to a run without any skip.
  The four-servo lab's native browser-path harness goes from 3.75x to 5.4x
  real time.
- Beside a deferred secondary, the primary runs as one CPU batch instead of
  one instruction per tick, on a bus whose per-cycle tick does nothing. The
  batch ends right after the instruction that touches a device or stores
  into a byte the deferred loop reads (`bus::BatchStop`). Servo edge stamps
  are unchanged; the four-servo lab's native harness goes from 5.3x to 8.7x.
- Idle fast-forward also skips a proven CCOUNT busy-wait, on any core. A
  core in a loop that only reads CCOUNT, computes with it and compares it
  (`while (ESP.getCycleCount() - t0 < n) {}`, a servo pulse loop) counts as
  idle: the Xtensa core proves one iteration is a pure function of the
  CCOUNT value (read-only probe, taint per register, exact first change of
  every compare) and the machine skips the steady iterations. The skip is a
  whole number of iterations, ends on every core's CCOMPARE0 edge, and
  leaves the same state as running them: servo edge stamps are identical to
  a run without any skip. The four-servo trajectory lab (two cores, loopTask
  on APP_CPU) goes from 0.03x to 2.0x real time in WASM (Node, 12 s).
### Fixed
- STM32 USARTs with the v2 register layout transmit only with CR1.UE and TE
  set, as on silicon; the affected tier-1 fixtures now enable them (#1887,
  #1923). Firmware that wrote TDR without enabling the USART no longer prints.
- STM32 SPI, EFR32 timer and asserted NVIC level interrupts stay pending until
  cleared (#1895, #1894, #1897). STM32F1 GPIO configuration lock and reset are
  enforced (#1879). Timer alternate-function edges reach GPIO pad observers
  (#1927).
- ESP32-C3 GPIO input thresholds follow the supply voltage in mixed-signal
  runs (#1869). HX711 readings no longer tear when the weight changes
  mid-frame (#1847). Non-finite resistor conductance is rejected (#1902).
- Classic megaAVR parts use their own flash and SRAM sizes (#1912), and
  port-style pin names resolve on SAMD and AVR boards (#1913).
- An assertions-pass early stop waits for scheduled inputs (#1911); replay is
  refused only for attached air devices (#1867).
- Avoid central device-clock work before its next deadline. Empty Renesas RIIC
  controllers no longer advance a nonexistent device clock; late device
  attachment and absolute-counter reload behavior remain covered by tests.
- Preserve full untapped-console messages when UART and USB output share a
  character prefix. Remove only complete mirrored lines; keep distinct UART0
  and USB-Serial-JTAG application output intact in browser diagnostics. The
  full CI lane now runs all eight existing C3 browser API release regressions
  with the pinned BLE fixture required.
- Release publication now requires a tag push. Manual artifact dry-runs cannot
  publish even when dispatched against a tag. Release builds validate the
  workspace version and tracked notes, use the lockfile, and publish the
  reviewed release title and body.
- Move release builds to supported native macOS ARM64 and Intel runners.
  Require every packaged CLI to execute a UART firmware test and every DAP
  to complete an initialize/disconnect exchange. Run the Linux archives on
  Debian 12, Ubuntu 22.04 and AlmaLinux 9 with the GLIBC 2.31 floor preserved.
- Smoke-test Python wheels on every supported native architecture, including
  the cross-built Linux ARM64 wheel, before publication.
- Execute anonymous GHCR runner and installed-action smoke checks on native
  Linux amd64 and ARM64 runners after publication.
- Correct classic ESP32 RMT read-only status, address and interrupt register
  handling. Restore the documented CONF0, CONF1 and TX_LIM reset values and
  the 32-bit read/write DATE contract. Align the register coverage reference
  with the removal of false write-echo credits from the former stub.
- Include the four required RV1103 compile-time JSON inputs in Python source
  distributions. Rebuild an isolated wheel from the archive and execute UART
  firmware before publishing the source archive.
- Require sustained OLED updates in the RP2040 performance workload. Remeasure
  its invalid reference, which used a ROM that drew one frame and then stalled
  before enabling PWM. Keep the 25% regression tolerance and other workload
  baselines unchanged.
- Complete three onboarding profiles with shipped-board execution oracles:
  STM32F103RB BME280 SysTick, classic ESP32 GPIO and UART1. Correct the
  descriptors and validate interrupt delivery with disabled-interrupt controls.
  Replace their invalid performance waivers with six measured step/batch
  baselines; preserve all 186 pre-existing board baseline values (#1812).
- Parse secure-boot P-256 public keys by their DER/SPKI header and length, so
  a coordinate containing `0x04` cannot be mistaken for the point prefix (#1807).
- Use the machine clock for observer-path result cycles and resource budgets,
  matching the clock that enforces cycle limits (#1808).
- Update installed-CLI documentation fixtures for CH32V003 and STM32F4 paths
  that the v0.26.0 engine can run. The BlackPill entry uses its dedicated UART
  smoke fixture; it does not claim the broader family fixture passes.
- A WAITI-parked secondary core that an interrupt wakes in the middle of a
  quantum-1 window runs from the next cycle. The window stepped a secondary
  only while it was parked, so after a mid-window wake it sat unstepped
  until the window ended, and a dual-core run depended on where `advance`
  calls ended (with idle fast-forward on or off). On the four-servo ESP32
  lab the APP_CPU lost 776 cycles at its boot wake; every servo edge now
  lands 776 cycles earlier, the same for every call size.
- Idle fast-forward on a dual-core machine waits until BOTH cores are idle.
  It skipped on the primary's WAITI alone, so an ESP32 sketch whose
  `loopTask` runs on APP_CPU got about 1 % of the machine's cycles: a
  CCOUNT-timed 20 ms servo frame took about 2 s of machine time in the
  browser. A parked secondary's CCOUNT now moves with the skip.
- Browser (WASM) classic-ESP32 boot runs the real esp_flash chip driver and
  seeds `g_rom_flashchip`, as the shared Arduino profile does. Every
  classic-ESP32 lab printed `No core dump partition found` and
  `initArduino(): Failed to initialize NVS! Error: 261`; `Preferences` failed
  in the browser and worked on silicon.
- A servo without `ledc_channel` follows the LEDC channel the GPIO matrix
  routes to its pad. Before, it observed all 16 channels, so every
  `ledcWrite` moved every servo: four servos on GPIO25/26/27/33 (channels
  0..3) all showed the angle of the last write. The classic ESP32 GPIO
  reports each pad's source (`GpioObserver::on_pad_source`: latch, LEDC
  channel, other peripheral). A port that does not report sources keeps the
  old behaviour.
- Classic ESP32 Arduino fast boot: the BROM `gpio_matrix_out` thunk now
  writes `GPIO_FUNCn_OUT_SEL_CFG` (signal, `OUT_INV_SEL`, `OEN_INV_SEL`)
  instead of returning without effect. `ledcAttachPin`, `spiAttach*` and
  HardwareSerial pin attach call it through `pinMatrixOutAttach`, so on that
  path a pad attached to LEDC stayed a plain GPIO and showed 0 edges. A
  sketch with `ledcSetup(ch, 50, 14)` + `ledcAttachPin` + `ledcWrite` now
  shows its 20.032 ms frames on the attached pads in `labwired test
  --watch-gpio`.

### Added
- Every ESP32 / ESP32-S3 pad and bus controller instance on `gpio_net`s.
  Bank-1 pads join nets like bank 0: classic GPIO32..39 and S3 GPIO32..48
  take outside levels in `GPIO_IN1`, drive `GPIO_OUT1` / `GPIO_ENABLE1` (bit
  `pad - 32`), latch `GPIO_STATUS1` per `INT_TYPE` (`GPIO_ACPU_INT1` /
  `GPIO_PCPU_INT1`, the same GPIO interrupt source), and carry peripheral
  lines through the GPIO matrix, which indexes `FUNCn_OUT_SEL_CFG` and
  `FUNCn_IN_SEL_CFG`'s pad field by the pad number itself. Classic
  GPIO34..39 stay input-only: `ENABLE1` stores but never drives them, and
  they feed matrix inputs. The S3 GP-SPI3 (`SPI3_*` 66/67/68/71) and I2C1
  (`I2CEXT1_*` 91/92) and the classic I2C1 (`I2CEXT1_*` 95/96) now run the
  bit-level net engines S3 SPI2 / I2C0 and classic I2C0 host. The classic
  I2C1 is on the bus at 0x3FF6_7000 (interrupt source 50, AHB TX FIFO alias
  0x6002_701C); before, nothing answered there. Tested against an STM32G071
  both ways round on bank-1 pads (S3 SPI3 on GPIO34..37, I2C1 on GPIO41/42;
  classic I2C1 on GPIO32/33, VSPI / HSPI with GPIO34..36 taking lines in),
  and plain GPIO between a classic ESP32 and an ESP32-S3 on GPIO32/39 and
  GPIO40/41 (`examples/gpio-net-buses`, `docs/howto/gpio-nets.md`).
- OV3660 camera on the ESP32-S3 (`type: ov3660`, `docs/boards/esp32s3.md`
  "Camera (DVP)"). The part answers SCCB at 0x3C (16-bit register addresses,
  chip ID 0x3660, software reset) and streams frames over DVP into LCD_CAM's
  camera slave, which now feeds GDMA's IN channel (`PERI_SEL = 5`) with the
  VSYNC / `IN_SUC_EOF` sequence `esp32-camera`'s `cam_hal` counts. Frames
  follow the window and format the driver programs (RGB565, YUV422, Y8);
  the scene is synthetic and stimulus-driven (`pattern`, `brightness`,
  `motion`). Espressif's `take_picture` example runs unmodified apart from
  board pins. JPEG output is covered by the baseline-JPEG entry above.
  Under the event scheduler
  the camera's GDMA pump runs from its own wake-ups rather than the
  per-boundary bus-tick pass, so the CPU keeps batching while frames flow
  (camera-to-ST7789 preview: ~3x faster per frame). Tested in
  `tests/esp32s3_camera_dvp.rs`.
- ESP32-S3 I²C slaves reach the GPIO matrix: a part attached with a pad
  `route:` can ask for twins on the chip's other I²C controllers, which claim
  its address only while the firmware routes that controller's SCL/SDA to the
  part's pads. The `ov3660` uses it, so a camera the canvas names on `i2c0`
  answers `esp32-camera`'s I2C1 as on silicon.

- Hardware chip select on `gpio_net`s for more parts. The STM32L476 SPI pad
  table routes NSS (SPI1 PA4/PA15/PE12 and SPI2 PB9/PB12/PD0 on AF5, SPI3
  PA4/PA15 on AF6), and the STM32G474, STM32WB55 and STM32L073 get their own
  SPI tables with NSS (`pad_map: stm32g4` / `stm32wb` / `stm32l0`, read off
  ST's open pin data): until now the G4 and WB used the L4 table (whose
  PE12-PE15/AF5 rows are SPI4 on a G4) and the L073 the F4 AF5 one (its SPI1
  is on AF0). A FIFO master with `CR2.SSOE=1` drives NSS (with `NSSP`
  pulses) and a slave with `SSM=0` takes it from its pad. The nRF52840 gains
  SPIM3 at 0x4002F000 (`spi3`; the inert ACL stub that sat there moves to the
  reserved 0x4002E000), and SPIM3 on a net drives its own chip select and
  D/CX: `PSEL.CSN`, `CSNPOL`, `IFTIMING.CSNDUR` (CSN-to-SCK, SCK-to-CSN and
  CSN-high times) and `PSELDCX`/`DCXCNT`. The nRF52 SPIM register map now
  decodes `IFTIMING.RXDELAY`/`CSNDUR`, `CSNPOL`, `PSELDCX` and `DCXCNT`
  (0x560-0x570), and `PSEL.CSN`/`PSELDCX` reset disconnected, as the SVD
  says. Tested in `examples/gpio-net-buses` (`env-spi-l4-nss.yaml` on an L476
  and a G474 pair, `env-spi-nrf52-spim3.yaml` against a G071 on hardware
  NSS), each re-run with the nodes swapped and with 37 ns rounds.
- ESP32-S3 and classic ESP32 SPI and I²C on `gpio_net`s, bit by bit at the
  pads (`docs/howto/gpio-nets.md`, "Buses over nets";
  `examples/gpio-net-buses`, `tests/world_gpio_net_buses.rs`):
  - The S3 and classic GPIO matrices hand net levels to peripheral inputs
    through `FUNCn_IN_SEL_CFG` (S3 at 0x154, classic `GPIO_FUNCn_IN_SEL_CFG`
    at 0x130, now stored and masked to its 8 writable bits; pad [5:0], `SEL`
    bit 7 on both), and a pad routed out drives what the peripheral's line
    drives (released, input, open drain or push-pull), as the C3/C6 do.
  - The S3 GP-SPI2 and I2C0 run the chip-neutral `esp_gpspi_net` and
    `esp_i2c_net` engines (S3 signals `FSPICLK/D/Q/CS0` 101/103/102/110,
    `I2CEXT0_SCL/SDA` 89/90; I²C timing from `CLK_CONF` at a 240 MHz core).
  - The classic VSPI and HSPI answer `esp_gpspi_net` through a translated
    view of the classic SPI register file (`SPI_CMD.USR` 18, `SPI_USER`,
    `SPI_CTRL2`, `SPI_MOSI/MISO_DLEN`, `SPI_PIN`, `SPI_SLAVE.SLAVE_MODE` /
    `TRANS_DONE`, `SPI_SLV_RD_BIT`, `W0` at 0x80). HSPI (`spi2`,
    0x3FF6_4000) is now on the classic bus, bound to its own matrix signals
    (8..11) beside VSPI's (63..68); both SPI cells carry MISO.
  - The classic I2C0 runs `esp_i2c_net` with the classic opcodes and APB
    timing; with no `SCL_STRETCH_CONF` its target sends 0xFF from an empty
    TX FIFO rather than stretching.
  - Test firmware is hand-written Xtensa assembly (`src/esp32x_*.S`): LLVM 18
    assembles Xtensa but neither compiles C for it nor links it, so
    `build.sh` assembles with `llvm-mc` and `src/xtensa_elf.py` places the
    relocation-free object at IRAM. Tested against an STM32G071 both ways
    round on each part, including an address NACK, a slow G071 target
    holding either controller and a slow S3 target stretching the G071's
    clock, each re-run with the nodes swapped and with 37 ns rounds.
- SPI DMA, STM32 and ESP32-C3/C6, including over `gpio_net`s
  (`docs/howto/gpio-nets.md`, "SPI DMA"). The STM32 classic and FIFO SPI raise
  DMA requests from `CR2.TXDMAEN` (TXE; the FIFO port while its TX FIFO is at
  or below half full) and `RXDMAEN` (RXNE, following `FRXTH`), each held until
  the `DR` access that answers it; `LDMA_TX` sends one frame from the last
  packed half-word item and `LDMA_RX` requests the odd last byte below the
  16-bit threshold, both from the DMA's end-of-transfer notice
  (`DmaRequest::remaining`, `Peripheral::dma_access_notice`). Requests reach
  the chip's DMA through its own routing registers
  (`Peripheral::dma_route_request`): F1 fixed channels and L4 `CSELR`
  (`dma`, `config.requests`), F4 `SxCR.CHSEL` (`stm32f4_dma`), and the new
  G0 DMAMUX model (`dmamux`, `DMAMUX_CxCR.DMAREQ_ID`, 0x4002_0800 on the
  G071). Routes are declared for the G071, F103, F401, F407 and L476. The
  ESP32-C3 GDMA is a behavioral model now (`esp32c3_gdma`, was a declarative
  register file): descriptor lists in RAM, channels bound to the GP-SPI2
  (`PERI_SEL` = 0) feed `SPI_DMA_CONF.DMA_TX_ENA` / `DMA_RX_ENA`
  transactions, `MEM_TRANS_EN` copies memory to memory, `INT_RAW` / `ST` /
  `ENA` / `CLR` per channel on matrix sources 44..46. The ESP32-C6 GDMA
  couples its SPI2 channels the same way. A DMA transaction completes
  (`USR` clears, `SPI_TRANS_DONE`) once the IN link holds the data. Tested
  end to end over nets (`examples/gpio-net-buses`, `env-spi-dma.yaml`,
  `env-spi-esp32c3-dma*.yaml`, clang-built firmware): a G071 DMA master and
  a G071 DMA slave, and an ESP32-C3 / C6 GDMA master and slave against a
  G071 DMA slave and master, each with nodes swapped and 37 ns rounds.
- Classic ESP32 LEDC drives its pads. Each of the 16 channels generates its
  PWM waveform (TRM §14.2: REF_TICK / APB / RTC8M source, Q8 `DIV_NUM`,
  `2^DUTY_RES` period, `HPOINT`/`DUTY`, duty latched at the next overflow,
  `IDLE_LV` when `SIG_OUT_EN` is clear) on a 16-line pad wire, and the classic
  GPIO matrix routes it on signals 71..86 (`LEDC_HS_SIG_OUT0..7`,
  `LEDC_LS_SIG_OUT0..7`). A pad attached with `ledcAttachPin` now shows real
  edges to `read_gpio_pad`, the logic analyzer and `--watch-gpio`; before, it
  read 0 edges. `HSTIMERx_CONF.DIV_NUM` is decoded as the 18-bit field it is
  (was 13 bits), and `channel_freq_hz` honours `TICK_SEL` (REF_TICK when 0).
- nRF52 SPI and I²C over `gpio_net`s (`docs/howto/gpio-nets.md`, "Buses
  over nets"): the nRF52840 SPIM, SPIS, TWIM and TWIS talk to other chips
  bit by bit at the pads their `PSEL` registers name, with EasyDMA buffers
  (`TXD`/`RXD` `PTR`/`MAXCNT`/`AMOUNT`) and their events and interrupts
  (`STARTED`/`END`/`ENDRX`/`ENDTX`/`STOPPED`; SPIS semaphore `ACQUIRED`,
  `SEMSTAT`, `DEF`/`ORC`, `OVERREAD`/`OVERFLOW`; TWIM `LASTTX`/`LASTRX`
  shortcuts, `SUSPEND`/`RESUME`, `ERROR` with `ANACK`/`DNACK`; TWIS
  `WRITE`/`READ`, `PREPARERX`/`PREPARETX` with clock stretching until
  firmware prepares, `MATCH`). The serial instance at 0x40003000 gains its
  SPIS (`ENABLE = 2`) and TWIS (`ENABLE = 9`) personalities, and the window
  is one register file: what firmware programs before `ENABLE` reaches every
  personality (a SPIM whose `TXD.MAXCNT` was written while disabled used to
  clock nothing). A new chip-neutral SPI wire engine
  (`peripherals::spi_bitbus`) serves the SPIM and SPIS; the TWIM and TWIS use
  `peripherals::i2c_bitbus`. Tested against an STM32G071 both ways round on
  each bus (`examples/gpio-net-buses`, `env-spi-nrf52*.yaml`,
  `env-i2c-nrf52*.yaml`, clang-built firmware), including an address NACK,
  a slow G071 target stretching the TWIM's clock and a slow TWIS stretching
  the G071's, each re-run with the nodes swapped and with 37 ns rounds.
- ESP32-C3 and ESP32-C6 GP-SPI2 and I2C0 on `gpio_net`s, bit by bit at the
  pads (`docs/howto/gpio-nets.md`, "Buses over nets";
  `examples/gpio-net-buses`, `tests/world_gpio_net_buses.rs`):
  - The C3/C6 GPIO matrix hands net levels to peripheral inputs through
    `FUNCn_IN_SEL_CFG` (new shared `esp_gpio_net::MatrixInputs`) and a pad
    routed out through `FUNCn_OUT_SEL_CFG` drives what the peripheral's line
    drives (released, input, open drain or push-pull). A line becomes a net
    line when firmware routes it to a net pad. The C6 GPIO now uses its own
    matrix numbers (`I2CEXT0_SCL/SDA` 45/46, `IN_SEL.SEL` at bit 7) instead
    of the C3's.
  - GP-SPI2 as a bit-level master (`SPI_CMD.USR` at the `SPI_CLOCK` rate,
    CS0 with setup/hold, command/address/dummy phases, full and half duplex,
    MISO sampled into `W0..`, `TRANS_DONE`) and CPU-controlled slave (answers
    from `W0..W15` while CS0 is low, stores what it sampled and
    `SLAVE1.DATA_BITLEN` when CS0 rises), in the new chip-neutral
    `peripherals::esp_gpspi_net`.
  - I2C0 as a bit-level command-list master (`RSTART`/`WRITE`/`READ`/`STOP`/
    `END`, ACK checking with `NACK`, `command_done`, `SR.RESP_REC`) and slave
    (7-bit `SLAVE_ADDR`, RX/TX FIFOs, SCL stretching with `SLAVE_STRETCH`
    until `SLAVE_SCL_STRETCH_CLR`), on the shared `i2c_bitbus` wire engine,
    in the new chip-neutral `peripherals::esp_i2c_net`.
  - Tested against an STM32G071 both ways round on the C3 and the C6
    (register-level firmware), including a NACK and slow targets that
    stretch SCL on either side, and with esp-hal 1.1's blocking SPI and I2C
    master drivers on the C3 (`examples/gpio-net-buses/esp32c3-esp-hal`).
- ESP32-C3 debug trigger module: `tselect` / `tdata1` / `tdata2` / `tdata3` /
  `tinfo` / `tcontrol` (CSRs 0x7A0-0x7A5) with 8 `mcontrol` triggers, exact
  and NAPOT address match on load / store / execute, and action 0 (breakpoint
  exception, `mcause = 3`, `mtval` = the matched address) raised before the
  matching instruction retires. `tcontrol.mte` gates M-mode triggers and is
  saved to `mpte` on trap entry and restored by MRET. esp-hal's default stack
  guard (a store watchpoint on `__stack_chk_guard`) now arms instead of
  trapping on its first `csrw tselect`, and a write to the guard traps like
  silicon. The interpreter's loop-aggregating fast paths and the RV32 JIT
  stand down while a trigger is armed.
- Buses over `gpio_net`s, more of them (`docs/howto/gpio-nets.md`, "Buses
  over nets"; `examples/gpio-net-buses`, `tests/world_gpio_net_buses.rs`):
  - STM32 F1/F2/F4 legacy I²C (`SR1`/`SR2`/`CCR`) as a bit-level master and
    slave on open-drain nets: SB/ADDR/TXE/BTF/RXNE/AF/STOPF in the RM0008 /
    RM0368 sequences (POS two-byte reads, STOP after the byte in flight),
    slave address match on `OAR1`, `OAR2` (`ENDUAL`) and the general call
    (`ENGC`), SCL stretching while `ADDR` is up and while `DR` is full/empty,
    `NOSTRETCH`, CCR timing, event and error interrupts. Tested F103 ↔ F401
    both ways round (write, repeated-START read, single-byte read, NACK) and
    a G071 (modern) controller against an F103 target. The wire itself is a
    new shared engine, `peripherals::i2c_bitbus`.
  - Modern STM32 I²C: `RELOAD` (transfers above 255 bytes, `TCR`), 10-bit
    addressing as controller (`ADD10`, `HEAD10R`) and target (`OA1MODE`,
    ADDCODE `11110xx`), `OAR2` with `OA2MSK`, the general call (`GCEN`) and
    `NOSTRETCH` (OVR on underrun/overrun). Tested with 300 bytes each way
    over a 10-bit address.
  - RP2040 PL022 SPI as a bit-level master (TX FIFO clocked at
    `CPSDVSR × (1 + SCR)`, CSn pulsed between `SPH = 0` frames) and slave
    (`SSPCR1.MS`, TX FIFO answers, RX FIFO), with the `SPIn_RX` pads routed
    and the RP2040 SIO handing net levels to routed peripheral lines. Tested
    against an STM32G071 SPI both ways round.
  - RP2040 DW_apb_i2c as a bit-level master (command FIFO with STOP and
    RESTART, TX_ABRT on NACK, SCL held while the FIFO is empty) and slave
    (`IC_SAR`, RX FIFO with `FIRST_DATA_BYTE`, `RD_REQ` with SCL stretched).
    Tested against an STM32G071 both ways round.
  - Clock stretching tested end to end on the G071, F401 and RP2040 targets
    with firmware too slow for the clock.
  - STM32 SPI: end-to-end tests for modes 1-3, LSB-first and 16-bit frames
    (F401 pair), a slave fed from its TXE interrupt, and a slave underrun.
  - Every new exchange is checked for the same results and wire history
    with the nodes swapped and with 37 ns rounds.

### Changed
- Firmware coverage paths: LCOV `SF:`, Cobertura `filename` and the JSON's
  new `path` field carry the source's directory (`src/main.c`, not
  `main.c`), relative to the build directory most of the line table comes
  from; files of other compilation units (a registry crate, a vendor SDK)
  keep their absolute path. Update `genhtml --prefix` / editor path
  mappings that relied on bare names. The JSON's `file` keeps the bare name.
- The coverage JSON's `branches` lists every conditional branch in the ELF
  (unreached ones with `reached: false`), so UIs see more entries and a
  lower, honest branch percentage.
- `Session::restore` gives a coverage report equal to a straight run to the
  snapshot; the browser playground keeps accumulating across a rewind, as
  before.

### Fixed
- Firmware coverage branch numbers were wrong on every ISA but Thumb: the
  fall-through address came from a Thumb-only instruction-length rule, so a
  RISC-V run reported ~200 "branch sites" for firmware with 19. The observer
  now records `(from, to)` step counts with no ISA assumption.
- Branch coverage counted unconditional jumps, calls and returns as
  half-covered branches, and dropped branches the run never reached.
- Coverage source files are keyed by their path with directory
  (`src/main.c`), not the bare name: two `main.c` files no longer merge, and
  branch data is no longer lost when the compiler records the source with a
  directory (a clang build of `src/brake_ecu.c` produced LCOV with no `BRDA`
  at all).
- `Session::restore` replayed the run into the coverage observer on top of
  the counts it already had. The playground's restore no longer records the
  rewind as a jump, and on dual-core chips the two cores' instructions no
  longer chain into made-up jumps (new `SimulationObserver::on_core_switch`).
- Line-table sequences of functions the linker discarded (relocated to
  address 0) no longer count as statements or claim the live code that sits
  at low addresses; a sequence starting where another ends is found.
- Plain C function names were passed through the C++ demangler (`f` became
  `float`, `d` became `double`).
- ESP32-S3 LCD_CAM `CAM_CTRL1`: `CAM_START` is bit 29 and `CAM_RESET` bit 30
  (with `CAM_AFIFO_RESET` at 31), per the SVD. They were modelled swapped, so
  the camera driver's start was read as a reset pulse and capture never ran.
- GDMA IN descriptors are filled regardless of their owner bit when
  `IN_CHECK_OWNER` is clear, as on silicon, so a circular RX ring keeps
  filling after its first lap (used by the camera path).
- ESP32-S3 / C3 GP-SPI logic-analyzer narration no longer re-narrates a held
  burst on every cycle while it cannot fit (`LevelsOnly`); it waits for the
  cycles it was short. A large `SPI.writeBytes` (a camera frame to a
  display at 40 MHz) made the run quadratic in the burst length. A wire
  nobody records (no logic-capture tap, no `gpio_net`) now narrates only a
  burst's last byte, which leaves the lines exactly where the whole burst
  would; a tap or a net still gets every edge.
- STM32 DMA peripheral transfers move data. The channel (`dma`) and stream
  (`stm32f4_dma`) models emitted a memory-to-peripheral item as a write of 0
  and a peripheral-to-memory item as a read whose value was dropped; every
  item is now a copy at its `PSIZE` / `MSIZE` widths (one 16-bit access for a
  half-word item, so a FIFO SPI `DR` read pops two bytes). A peripheral
  channel no longer moves an item when it is enabled, only on its
  peripheral's request; the channel model's `PINC` / `MINC` strides decode
  `PSIZE` / `MSIZE` from the right bits; an F4 stream clears `SxCR.EN` at the
  end of a non-circular transfer; and a word (or half-word) store to a DMA
  register is one write, so a `CCR` with `EN` and `MEM2MEM` written together
  starts as memory-to-memory.
- A peripheral answering a `gpio_net` edge on a timed core (the nRF52's
  Cortex-M4) stamped its answer with the bus cycle, which lags the core
  between peripheral ticks: the answer's time then depended on the world's
  round size. The world brings the bus up to the core's cycle before it
  applies an edge.
- STM32G071 and STM32F767 SPI are the FIFO-type IP (RM0444 §35, RM0410
  §35: `CR2.DS` 4-16 bits, `FRXTH`, 32-bit RX/TX FIFOs, `FRLVL`/`FTLVL`,
  `NSSP`, `LDMA_TX`/`LDMA_RX`), not the classic F1/F4 one: both now load the
  `stm32_fifo` profile (`CR2` resets to 0x0700). The FIFO profile itself
  (G0/L4/G4/WB/F7) now models the FIFOs instead of one data register: frames
  queue in a 4-byte RX FIFO (one byte up to 8 bits, two above) and pop by
  `DR` access size (an 8-bit read one byte, a 16-bit read two — two packed
  frames at `DS` ≤ 8); RXNE follows the `FRXTH` byte threshold; TXE means the
  TX FIFO is at most half full and a write to a full one is lost (byte
  accounting: four 8-bit or two 16-bit frames); `SR.FRLVL`/`FTLVL` read the
  levels; a frame into a full RX FIFO sets OVR, cleared by a `DR` read then
  an `SR` read; a master with `NSSP=1`, `SSOE=1`, `CPHA=0` pulses NSS high
  for one SCK period between back-to-back frames (and the next frame waits
  for it). The classic F1/F4/L0 profile is unchanged. The F767 keeps its F4
  AF5 pinout through the new `pad_map: stm32f4`. On a `gpio_net` the FIFO
  slave queues its answers in the TX FIFO and its received frames in the RX
  FIFO. `examples/gpio-net-buses` G071 firmware now sets `FRXTH` (it relied
  on the classic RXNE-per-frame behaviour a real G0 does not have) and has
  4-, 12- and 16-bit `CR2.DS` variants and a no-`FRXTH` master that stalls,
  as on silicon; `spi_byte_level_golden`'s FIFO case was re-recorded for its
  `DR` reads only (a 16-bit read at `DS` = 8 now returns both packed frames;
  the wire is byte-identical).
- STM32F4 SPI hardware NSS on a `gpio_net`: the F4 AF5 table routes
  SPI1_NSS (PA4, PA15) and SPI2_NSS (PB9, PB12), so a slave with `SSM=0` is
  selected by its NSS pad and a master with `SSOE=1` drives it, as on the
  G071 (`examples/gpio-net-buses/env-spi16-nss.yaml`, tested on an F401
  pair).
- ESP32-C3 CPU snapshots carry the debug trigger module (`tselect`, each
  trigger's `tdata1`/`tdata2` including its `hit` bit, `tcontrol`), so a
  resumed machine keeps its breakpoints and watchpoints — both the JSON
  `RiscVCpuSnapshot` (optional `triggers` field) and the bincode runtime
  snapshot (`RiscVRuntimeSnapshotV2`, read newest-layout first). Snapshots
  written before still load, with the trigger module at reset.
- STM32 SPI slave on a net: a frame that starts with nothing written to
  `DR` shifts out the shift register (the previous frame received) instead
  of zeros, and is counted (`Spi::net_slave_underruns`) and logged once;
  enabling `TXEIE` while TXE is set interrupts at once; a `DR` write while
  `SPE=0` fills the transmit buffer.
- A peripheral answering a net edge on the same pad within the cycle (an
  I²C target starting to stretch the SCL it just saw fall, a master
  starting on a bus it just saw go free) could have its drive overwritten on
  the net by the GPIO port's own report of the new input, stamped one cycle
  later: the stretch was lost. The bus now has the port report the pad's
  drive again after the owner has answered.
- A bit-level I²C target that ends a stretch with a new bit on SDA releases
  SCL a data setup time later instead of in the same cycle, where the
  change could read as START or STOP.
- STM32 classic/FIFO SPI: a 32-bit store to `DR` is one frame. It was split
  into four byte writes and clocked up to four frames.

### Added
- Pulls kept outside the GPIO block reach the pad: a GPIO port names its
  pad-control block (`pad_control:` in the chip yaml, `pins::PadControl`)
  and the bus hands it the decoded pull after every write there, bracketed
  for push capture (`PinPort::pad_control` / `set_config_pull`). Wired on
  `mkw41z4` (`gpioc` ← `PORTC_PCRn` PE/PS), `ra4m1` (`port1`/`port3` ←
  `PmnPFS.PCR`, new `ra_pfs` block with `PWPR` write protection) and
  `imxrt1064` (`gpio2` ← IOMUXC `SW_PAD_CTL_PAD_GPIO_B0/B1` PKE/PUE/PUS).
  Those pulls now count on `gpio_net`s and in PDIR / PIDR / PSR.
- ATmega `MCUCR.PUD`: the AVR CPU hands it to the bus-side ports
  (`Bus::set_pull_ups_disabled`, `PinPort::set_pull_ups_disabled`), which
  drop every pull-up while it is set, on nets too. `MCUCR` resets with the
  CPU.
- EXTI layout `stm32l0` and SYSCFG profile `stm32l0`: the F1 register file
  with the Cortex-M0+ grouped vectors (EXTI0_1 = IRQ 5, EXTI2_3 = 6,
  EXTI4_15 = 7), and an L0 SYSCFG whose `EXTICR1..4` select the port of each
  line.
- `labwired_core::pins`: one interface between a chip's pads and the world.
  Every GPIO model (STM32 `v2`/`f1`, nRF52/54, Kinetis, EFR32 series 2, SAM,
  RA, i.MX RT, the ATmega port, RP2040 SIO, ESP32 classic, ESP32-C3/C6,
  ESP32-S3, the declarative `GPIO` descriptor) implements `PinPort`:
  `driver(pin)` (the chip's own output stage, from registers only: `Off` /
  `Low` / `High` plus the internal pull), `external` / `set_external` (what
  the outside world presents, returning the input before and after),
  `input` and `level`. `pins::resolve` is the one rule combining the two
  sides; `Peripheral::pins()` / `pins_mut()` reach it. Logic-analyzer push
  capture (`pins::PadWatch`), the four-state trace, world `gpio_net`s and
  EXTI edge routing are written once on top of it, and a conformance suite
  (`pins::conformance`) runs every model through it, including push capture
  against the per-cycle poll. See `docs/architecture/pins.md`.
- `LogicSource::Driver { peripheral, pin }`: a logic channel on the chip's
  own drive of a pad (`h`/`l` for an internal pull), next to `Pad`.
- `SystemBus::set_pad_external` presents a level, or releases the pad, and
  fans the input change out to EXTI (by the port's `PortId`, assigned when
  the port is attached), timer captures, peripheral lines and the port's own
  interrupt block.

### Changed
- A pulled input that nothing outside drives now reads the pull's level in
  the input register on every GPIO model, as on silicon: STM32 `f1` IDR
  (input with pull, `CNF = 10`), EFR32 series 2 DIN (`INPUTPULL`), SAM IN
  (`PINCFG.PULLEN`) and ATmega `PINx` (`PORTx` set on an input) used to read
  the last latched level, 0 from reset, so `INPUT_PULLUP` with nothing
  attached read LOW. Firmware now reads HIGH there (LOW for a pull-down). The
  conformance suite no longer allows the old behaviour for any model.
- `stm32l073`: EXTI uses the `stm32l0` routing (it used the F1 profile, whose
  6..10/23/40 vectors are not the L0's), and SYSCFG is a register file
  (`profile: stm32l0`, gated by `RCC_APB2ENR.SYSCFGEN`) instead of a stub, so
  GPIO edges reach EXTI through `SYSCFG_EXTICRx`. Before, no external edge
  reached the L0 EXTI at all.
- A world `gpio_net` watches each member's own output stage
  (`PinPort::driver`) instead of marking the pad "net isolated" in its GPIO
  model: `Peripheral::set_gpio_net_isolated` and every per-model isolation
  mask are gone, and `Machine::isolate_net_pads` is `join_net_pads` (plus
  `watch_world_pins`). Results are unchanged.
- EXTI edge fan-out no longer parses the peripheral name at every edge.
- The four-state pin trace (`read_gpio_pad_drive`) follows one rule on every
  model: a pad an external level holds is driven (and `x` against the pad's
  own opposite output), an undriven input is `z`. The ATmega port and the
  ESP32 family used to report no four-state lane off a net, and the RP2040
  SIO used to ignore an external level.
- An open-drain output holding a 1 reads a level the outside world presents
  on it (STM32 `IDR` probe level, ESP32-family `GPIO_IN`) on every pad, not
  only on a `gpio_net` member; with nothing outside it still reads its latch.
- The ESP32-C3/C6 and ESP32-S3 IO_MUX `FUN_WPU` pull-up counts as a weak
  source on a `gpio_net`, as the STM32, nRF, EFR32, SAM and ATmega pulls do.
- GPIO-net worlds (`gpio_net`) run on one clock per node instead of lockstep
  rounds (conservative parallel discrete-event simulation): a node may run
  until the slowest member of each of its nets plus that net's latency, and
  the bookkeeping between runs is a few array reads. Every counter, UART
  transcript, applied delivery cycle and net report is bit-identical to the
  lockstep driver, which a test now compares at each step. At the default
  100 ns latency `examples/gpio-net-two-boards` no longer runs at about half
  the speed of its two machines run alone (see the GPIO nets how-to, Timing).
  `World::run_until_ps` runs a round-based world to a time in one call.
  `World::gpio_net_applied` is ordered by due time, then node id.
- The GPIO-net per-node scheduler no longer holds a node to one latency past
  its own time. A node runs until its own next net pad drive change (a push
  on a net pad ends the CPU batch it happens in, and
  `Machine::advance_to_cycle_or_net_drive_change` stops at that boundary), so
  a node on a net keeps its wide batches and idle fast-forward; and a node
  asleep until a scheduled event with idle fast-forward on
  (`Machine::idle_quiet_until`) lets its peers run up to that event, or to
  whatever input could wake it first. Every counter, UART transcript, applied
  delivery cycle, net report and node cycle count stays bit-identical to the
  lockstep driver, now also with idle fast-forward on and in the ESP32-C6
  world and the SPI/I²C bus worlds. `World::step_all_into` steps one round
  into a reused `StepResults` (no map of node ids per round); `labwired test`
  and the Python world step with it. `World::gpio_net_scheduler_stats` counts
  the pieces the scheduler cut a run into. Figures and what is still slower
  than the machines alone: the GPIO nets how-to, Speed.

### Fixed
- ESP32-C3 SYSTIMER is the real timer on every boot path: the chip YAML now
  declares `esp32c3_systimer` (the shared SYSTIMER model with the C3's matrix
  sources 37-39, 16 MHz against the 160 MHz core) instead of a register stub,
  so a bare-ELF fast boot and a world node see the counter advance and the
  UNITx_OP UPDATE / VALUE_VALID handshake complete -- esp-hal's `Delay` and
  `Instant` work there. The ROM-boot path replaces that entry in place rather
  than stacking a second `systimer`.
- STM32 EXTI (F1, F4, L4, G0, U5): an EXTI interrupt handler runs once per
  edge. The NVIC kept a pend the held EXTI level raised while the handler was
  running after the handler cleared `EXTI_PR` (`RPR1`/`FPR1` on G0/U5), so a
  handler that cleared the pending bit without re-checking it ran twice per
  edge. A peripheral that drives several NVIC lines can now report a level
  per line (`Peripheral::irq_line_levels`), and the NVIC drops each line's
  pend when it deasserts, as a single-line level source already did. A byte
  store (`STRB`) to a level source's register now reconciles its line too.
- STM32G071: the EXTI uses the G0 register file and IRQ routing
  (`profile: stm32g0`, as on the G0B1). It used the F1 one, so G0 firmware
  never armed an EXTI line and line 0 was routed to the EXTI2_3 IRQ.
- Cortex-M4F/M7: `VMOV Dm, Rt, Rt2`, `VMOV Rt, Rt2, Dm` and their single-precision pair forms decode as register moves. They used to run as a 16-word VSTM/VLDM below `Rt2`, so `Serial.print(float)` on STM32duino 3 (NUCLEO-L476RG, -F401RE) HardFaulted with a BusFault at an address made of the float's high word.
- The RISC-V cycle counter (ESP32-C3 `PCCR` CSR 0x7E2/0x802, standard `cycle`) counts one tick per simulated CPU clock, the clock SYSTIMER and `micros()` run on. It counted 256 per clock, so Arduino `pulseIn` on the ESP32-C3 gave up after about 117 µs and an HC-SR04 always read 0 (timeout).
- A `servo` on the ESP32-C3 follows the C3 LEDC duty (`ledcWrite`, ESP32Servo `write()`), as it already did on the classic ESP32. Before, the shaft stayed at its minimum angle.
- ATmega328P Timer2 now counts in normal and CTC modes (`TCCR2A`/`TCCR2B`/`TCNT2`/`OCR2A`/`OCR2B`/`TIMSK2`/`TIFR2`/`ASSR`, including the `/32` and `/128` prescalers). Compare-match A/B and overflow raise the datasheet vectors, so Arduino `tone()` / `noTone()` on an Uno toggles the requested pin. OC0A/OC0B/OC2A/OC2B PWM and Timer1 servo support were added in follow-up changes.
- ESP32-C3/C6 GPIO `FUNCn_OUT_SEL_CFG` resets to 0x80 (`SIG_GPIO_OUT`, the
  matrix bypass, per `esp32c3.svd`) instead of 0, so a bare-metal output pad
  reads as a plain GPIO output rather than as routed to matrix signal 0.
- STM32F1 and F4 EXTI now raise edge interrupts for external GPIO input
  changes (`gpio_net` deliveries, board buttons), with RTSR/FTSR/IMR/PR
  honoured and the port taken from `AFIO_EXTICRx` (F1) or `SYSCFG_EXTICRx`
  (F4). The F4 `SYSCFG` is now a register model (`type: syscfg`,
  `profile: stm32f4`) on the F401, F401CDU6, F405, F407 and F411CEU6. Before,
  it was a write-dropping stub or absent.
- `gpio_net`: a chip's internal pull-up / pull-down is part of the net as a
  weak drive (STM32 `PUPDR` and F1 input-pull, nRF52, EFR32, SAM, ATmega
  `PORTx` on an input). Pulls to both rails with no driver are reported as
  `GPIO_NET_PULL_CONFLICT`, and the wire reads the net's own `pull` or 0.
  Net reports show `pull_up` / `pull_down` member drives, and a pulled net
  pad's four-state trace reads `h` / `l`. A net that starts in contention is
  now also recorded from time 0.
- AVR `BST` / `BLD` (SREG.T bit transfer). Arduino `map()` / signed division
  (`__divmodsi4`) hard-stopped prove with `DecodeError` at the BST word
  (hosted morning Uno bargraph at byte PC `0x93c`).
- AVR `SBI`/`CBI` on `PINx`, `TIFRn`, `PCIFR` and `EIFR` act on the named
  bit only, as the ATmega328P datasheet specifies. `SBI PINB,5` used to toggle
  every other `PORTB` pad that read high as well.
- AVR `SEI` and `RETI` now let the next instruction run before a pending
  interrupt is taken, so `sei(); sleep_cpu();` cannot lose a wake-up.


### Added
- `gpio_net` members on ESP32-family and RP2040 chips. The classic ESP32,
  ESP32-S3 and ESP32-C3/C6 `gpio` block (GPIO0..31; C3/C6 GPIO0..25) and the
  RP2040 `sio` (GP0..29) report a net pad's own drive (output enable and
  latch; `GPIO_PINn.PAD_DRIVER` open drain on the ESP family), take the net's
  level through `set_gpio_input`, and push their edges, so idle
  fast-forward stays on. A pad routed to a peripheral signal whose wire is
  not published has no known drive and is refused, as on `GpioPort`.
- GPIO interrupts from pad edges on those chips: classic ESP32
  (`GPIO_STATUS`, `GPIO_ACPU_INT`/`GPIO_PCPU_INT`, matrix source 22), ESP32-S3
  (`GPIO_PCPU_INT`, source 16), ESP32-C6 (source 30, the C3 stays 16), and
  RP2040 IO_BANK0 (`INTR0..3`, `PROC0_INTE/INTF/INTS`, `IO_IRQ_BANK0` on
  NVIC 13). An edge applied from outside (a board button, a net) now re-derives
  the interrupt matrix on a walk-free bus.
- `examples/gpio-net-two-boards`: `env-rp2040.yaml` and `env-esp32c6.yaml` put
  an RP2040 or an ESP32-C6 in place of the ATmega328P; both count the
  STM32's edges with GPIO interrupts.
- Hardware SPI and I²C between chips over `gpio_net`s, bit by bit at the
  pads. An STM32 SPI (classic/FIFO register file) whose pads are on nets is a
  real master or slave: the master samples MISO off the net at its sampling
  edge, the slave shifts on the SCK/MOSI/NSS edges the net delivers (all four
  modes, RXNE/OVR, RXNEIE interrupt, hardware or software NSS) and drives
  MISO only while selected. The STM32 modern I²C (L4/G0 `TIMINGR` file) on
  nets is an open-drain bit-level controller (START, address, ACK/NACK,
  repeated START, STOP, `TIMINGR` timing, clock stretching by the target,
  arbitration loss) and target (own-address ACK, `ADDR`/`DIR`, SCL stretched
  until firmware services it). Peripheral lines now say how they drive a pad
  (push-pull, open drain, input) and receive the level a net applies to it;
  the net reports and the logic analyzer see the real waveform, with
  contention where two chips fight. The STM32G071 routes SPI1/SPI2 (with NSS)
  and I2C1/I2C2 by its own AF tables (`pad_map: stm32g0`). Example and tests:
  `examples/gpio-net-buses`, `tests/world_gpio_net_buses.rs`; how-to:
  "Buses over nets" in `docs/howto/gpio-nets.md`.
- ATmega328P external interrupts INT0/INT1 (`EICRA` low level, any change,
  falling, rising; `EIMSK`, `EIFR`) and pin-change interrupts PCINT0..2
  (`PCICR`, `PCIFR`, `PCMSK0..2`). They fire on levels driven from outside
  (`set_gpio_input`: a `board_io` button, a `gpio_net` delivery) and on pads
  the firmware drives itself. Flags latch while masked, clear on a written 1
  and on vector entry.
- ATmega328P `SLEEP` (`SMCR`): the core stops until an enabled interrupt wakes
  it, four cycles later, and with idle fast-forward on the sleep is skipped up
  to the next Timer0 overflow or pad change. The `gpio-net-two-boards` Uno
  firmware now counts `ready` with INT1 and `alert` with PCINT2 and sleeps
  between edges instead of polling `PIND`.
- Source-level stepping in `labwired-dap`, the adapter behind hosted debug
  sessions: `next` / `stepIn` / `stepOut` step one source line (calls stepped
  over run at engine speed with idle fast-forward, and code inlined from
  another file runs through as in the browser), `granularity:
  "instruction"` keeps the single-instruction step, a source breakpoint covers
  every address its line compiled to, `stackTrace` reports the function and
  first-statement line the browser shows, and the Locals scope reads
  register-held values from the stopped core. The stepping algorithm moved to
  `labwired_loader::source_step` over a new `SourceStepTarget` machine trait.
  The adapter now builds a board's machine through `build_machine` (AVR,
  dual-core ESP32, every family) and boots a classic-ESP32 Arduino ELF through
  the shared Arduino fast boot; its thread-local boot hooks follow the machine
  to the thread that runs `continue`.
- BT201 Bluetooth module (`type: bt201`, Jieli KT1025A): a UART part from the
  BT201 V2.3 manual. AT commands with `OK` / `ER+n` replies, names and radio
  switches kept in module flash and applied at `AT+CZ`, the start-up block,
  `TS+` / `TL+` link status, and BLE transparent data in 128-byte packets. A
  test script plays the phone: input channels `edr_link` and `ble_link`, and
  `uart_injections` with the new `device:` field for data the phone sends.
  Logs `at`, `link` and `air` on the hosting UART (`peripheral_log`).
- i.MX RT LPUART hosts UART devices: peers get each character at its stop
  bit and answer on an RX wire paced at the programmed baud rate (lost while
  `RE` is off, `STAT.OR` on a full FIFO). `uart_injections` now reach an
  i.MX RT LPUART too.
- 74HC4051 8-channel analog multiplexer (`configs/devices/74hc4051.yaml`,
  aliases `cd74hc4051`, `cd4051`) on a new declarative `analog_mux`
  primitive. The select pads (MCU GPIO outputs) route one of 2^N analog
  inputs to an ADC channel; the enable is optional (absent = tied active).
  A potentiometer or another analog source names the mux as its
  `connection:` and a mux input as its `channel`. The bus re-routes the mux
  inside every write to a GPIO port that hosts a select pad, so a
  conversion started by the next instruction converts the new channel. A
  source that names a mux declared after it, a mux input out of range, or a
  select pad that is not a GPIO pad now fails the build instead of seeding
  some other ADC channel.
- CAN bridge (`type: can-bridge`): explicit behaviour for CAN traffic from
  outside the simulation while it is paused or halted: `drop` (records every
  dropped frame exactly), `capture` (bounded, timestamped queue with a
  recorded overflow policy, released after resume) and `replay` (a recording
  injected on virtual time, live traffic ignored). Records every frame as
  JSON lines or a candump log and replays it as a regression test (the
  firmware's answers are compared frame by frame). CAN-path faults in the
  fault-injection schema: `can_drop`, `can_delay`, `can_bus_off` (FDCAN
  bus-off, new) and `node_reset` (at a cycle or on a matching frame).
  `result.json` gets a `can_bridges` block with a failure timeline (frames,
  faults, console, tester progress on one cycle axis); `can_bridge`
  assertion; wasm `can_bridge_*` API. The UDS tester gains
  `response_timeout_us` and `retries`. Example: `examples/h563-can-replay`.
- Cortex-M fault verdict: when firmware faults, LabWired says why and where in
  one sentence, e.g. "HardFault escalated from a precise BusFault: data access
  at 0x3000_0004 (BFAR valid), at PC 0x0800_006C in `sensor_read`
  (fault_fixture.c:55), called from `main`." `labwired_core::fault_verdict`
  decodes HFSR/CFSR/MMFAR/BFAR and the stacked frame (EXC_RETURN picks the
  stack) and symbolizes the PC and the caller with the firmware's DWARF. It
  covers LOCKUP (double fault) and never claims an address for an imprecise
  BusFault. Surfaces: `result.json` `fault_verdict`, a `FAULT` line on stderr
  from `labwired test`/`run`, `labwired debug-probe --read fault`, the wasm
  `fault_verdict()` and Python `Sim.fault_verdict()`.
- Cortex-M `CCR.DIV_0_TRP`: SDIV/UDIV by zero raises UsageFault(DIVBYZERO)
  when firmware sets the trap bit. Without it, a divide by zero still writes 0.
- BLE connections and GATT between simulated nodes (ESP32-C3): the RW-BLE
  baseband now runs connection events, connectable advertising, active scan
  and the initiator under the genuine ROM link layer. Two C3s running the
  stock Arduino `BLE_client` / `BLE_notify` examples connect, discover, read,
  write and notify. New environment interconnects: `ble_air` (a private BLE
  medium in time lockstep) and `ble_central`, a scripted "phone" (connect,
  discover, read, write, subscribe, wait for notifications, disconnect).
  `WasmWorld` gains `register_esp32c3_rom`, `ble_centrals()`,
  `ble_air_trace()` and `time_ns()`. Design: `docs/ble_connections_design.md`.
- In-core analog engine: linear dependent sources `E`, `G`, `F`, `H`;
  op-amp and comparator macros on `X` lines (`.model ... OPAMP(...)` /
  `COMP(...)`, built-in `IDEAL_OPAMP`, `LM358`, `LM393`); diode reverse
  breakdown (`BV`, `IBV`, `NBV`) with built-in `1N4733A` and `SMAJ5.0A`.
  Checked against ngspice-47 at 0.05 % of full scale and run bit-identical
  in the wasm build.
- In-core analog engine: regulator macros on `X` lines — `LDO`, `LDOADJ`
  and averaged `BUCK` cards with dropout, current limit, quiescent current,
  line/load regulation and (buck) efficiency; built-in `AMS1117-3.3`,
  `AMS1117-5.0`, `LM7805`, `MCP1700-3.3`, `LDO`, `LM317`, `MP1584`,
  `LM2596-5.0`, `LM2596-ADJ`. Checked against ngspice-47 at 0.05 %.
- Supply-aware MCU: a circuit routed to `board.power.vdd_volts` holds the
  core in reset below its power-on threshold and resets it on power-down or
  brown-out, from a new chip descriptor field `supply_monitor:` (STM32F401).
  The reset cause lands in RCC_CSR (F4; `RMVF` now clears the flags) and the
  ESP32 RTC_CNTL reset reason. A board with no routed rail records the census
  note `unpowered_rail_assumed`. `WasmSimulator::supply_status()` exposes it
  to the browser.

### Changed
- The vendored ESP32-C3 IROM image now carries the BT controller's
  `.data_btdm` load image (12 bytes at 0x4005966C) that
  `btdm_controller_rom_data_init` copies; before, every acknowledged BLE ACL
  packet leaked an exchange-memory buffer.
- A world's ESP32-C3 flash-image nodes run with idle fast-forward and the
  bus's widest safe tick batch, like the single-chip CLI and the browser, and
  take their eFuse MAC from a per-world fab (same addresses on every build of
  the same world).
- A nonlinear analog step whose Newton iteration does not converge is
  retried as cut steps, and a failed operating point falls back to gmin
  stepping. Circuits that converged before take the same path.

## [0.25.0] - 2026-09-22

### Added
- ESP32-C6 DevKitC-1 through L1, with a C6 UART, interrupt matrix, and
  watchdog depth (#1204, #1210).
- STM32G071 (NUCLEO-G071RB) and STM32WBA52, each with its own RCC layout,
  plus STM32U575 onboarding and fidelity (#1188, #1201, #1204).
- Declarative devices finished the YAML migration: register shells, GPIO
  edge schedules, displays, e-paper, SPI opcodes and pads, analog plants,
  and an exact-integer BME280 (#1146 through #1207).
- Derived device time on chips that have no absolute microsecond counter
  (#1144), and analog semiconductor models (#1153).
- RTT in the browser session (#1209) and host stimulus on `labwired run`
  (#1133).
- Fleet L1 gates and the beyond-rubric ledger (#1214).

### Changed
- nRF54L and SAMD21 leave the per-instruction peripheral walk; Thumb loops
  batch, and Xtensa advance batches the same way (#1178, #1179, #1211).
- The shipped CLI is this tree. v0.24.0 could not build `esp32c6`,
  `stm32g071`, or `stm32wba52`, which is what the install canary was
  refusing.

### Fixed
- Arduino matrix smoke stays on the PlatformIO versions it was green on
  (`ststm32@19.7.1`, `espressif32@7.0.1`, `atmelavr@5.3.0`). A new I2C
  pointer re-latches when the master reads without START, which is the
  AVR TWI and classic ESP32 path. Coverage no longer calls an approximate
  device-time note an unmodelled gap (#1212).
- nRF5340 Zephyr hello no longer spends the coverage job inside idle
  fast-forward (#1212).
- An empty resident-waveform hook no longer runs on every AVR step. It was
  29 host instructions per step on the spin fixture (#1207).
- Scheduled core-full installs `riscv32imc-unknown-none-elf`, which the
  ESP32-C6 strict-onboarding firmware build needs.

## [0.24.0] - 2026-09-16

### Added
- Five Playground-ready maker chips (#1124): ATSAMD21, ATSAMD51, RA4M1,
  IMXRT1064 and STM32F746, with new peripheral types `sam_pm`, `sam_mclk`,
  `ra_sysc`, `imx_ccm`.
- `labwired-cli` Session API: `Session::open/run_for/expect`, `SessionMachine`
  type erasure, `from_chip_name` over the config catalog, observe/stimulus
  surface (symbols, memory, frames, pins, snapshot), `inject_can` for
  bxCAN/FDCAN (#1123, #1106).
- Python Sim SDK backed by Session, with pytest integration (#1115).
- In-core analog engine: SPICE netlist parser, MNA transient solver
  (backward Euler + trapezoidal), co-simulation adapter and trace ring,
  ngspice wrapper, WASM accessors and `--analog-trace` export (#1109, #1103,
  #1111).
- Cortex-M wasm JIT: Thumb JIT parity with the interpreter at tick 512,
  SysTick countdown clamp matching RISC-V mtime, browser step_batch on the
  advance tick contract, VFP S-ALU/LDR.W PC/chaining follow-ups (#1120,
  #1126, #1128, #1125, #1127).
- Arduino Uno R3 board manifest, golden blink/Serial smoke, full I/O on the
  twin plus onboarding pack (#1107, #1112).
- Capacitive touch lab and rc-oscilloscope-lab (STM32F401 RC low-pass over
  analog cosim) example apps (#1113, #1105).
- SPI opt-in edge-accurate slave sampling for STM32 and ESP32-C3 GP-SPI
  (#932).
- Host time mode: max-speed vs realtime, guest clock stays Hz (#1122).
- Chip YAML wiring sugar: `irq nvic@2`, instance keys, `include` (#1119).

### Fixed
- AVR machine clock now runs on datasheet cycles, not an approximation
  (`core: an AVR machine's clock is its datasheet cycles`).
- `StdHostClock` no longer calls `Instant::now()` on wasm32 (#1130).
- Cortex-M ROM boot on non-Cortex-M refused instead of mis-booting
  (core-full builds the thumbv6m release CI fixture).
- Session routes explicitly selected UART input to one port.
- ngspice wrapper steps to `time_ns` (step end), matching `CosimRunner`.
- Level-sensitive NVIC pending follows the line down; ADC held-channel
  injection reaches the wasm bridge (#1073).

### Changed
- `build_machine` builder ports every architecture constructor (AVR, ARM,
  ESP32/ESP32-S3, RISC-V plain/flash-fastboot/rom-boot) off the old wasm
  path; Xtensa refusals no longer carry a tracker link.
- Every trigger and limit in the test runner runs on the machine clock.
- Validation drift acks renewed for stm32h735, stm32f411ceu6, mkw41z4, and
  re-stamped after the ADC channel-count accessor, GPIO direction routing,
  and F103/F407 analog_pins metadata changes.

## [0.23.0] - 2026-09-11

### Added
- **Microchip ATSAMD21G18A — the first SAM part in the engine.** Opens the
  largest vendor the engine did not model, and with it the Arduino Zero / MKR
  line, the Adafruit Feather M0 / QT Py / Trinket M0 family and CircuitPython's
  original silicon. Every base, extent, field offset and reset value is read off
  `ATSAMD21G18A.svd` (Microchip, Apache-2.0), vendored at
  `tests/fixtures/real_world/`. PORT arrives as a layout of the shared GPIO model
  (`GpioRegisterLayout::SamPort`) rather than a peripheral of its own, so a SAM
  pad gets pad-line routing, the logic-analyzer tap and `board_io` plumbing for
  free. Two traps are modelled explicitly: **DIRSET/DIRCLR/DIRTGL and the three
  OUT aliases are not separate state** — silicon reads all four back as DIR
  (resp. OUT), and a model that stores them separately hands back the last write
  *mask*, so a driver that sets a pin through DIRSET and then read-modify-writes
  DIR loses every other pin on the port; and **WRCONFIG**, the only path ASF, the
  Arduino SAMD core and CircuitPython take to a PINCFG byte, where one store
  configures up to 16 pins. ⚠️ The Renode-derived
  `configs/chips/onboarding/atsamd21j17d-aft.yaml` is **not** an ancestor of this
  work — different part, and its documented import bug truncated every base to
  its top 16 bits. Board page, validation-manifest entry and mkdocs nav ship with
  it.
- **Sitronix ST7789V TFT kit, written from the datasheet** — registered as
  `st7789-170x320` over 4-wire SPI, plus a `slide-potentiometer` alias. Every
  constant is cited to the ST7789V datasheet in the corpus (v1.3, 316 pp, sha256
  `8ecf0e43…`) rather than carried over from the ILI9341 model next door, and
  each unit test names the page it enforces — frame memory X 0..239 / Y 0..319
  (§8.12 p.124), the power-on window XS=0x00 XE=0xEF (§9.1.20 p.198), RAMWR
  resetting the column **and** page registers while WRMEMC must not (§9.1.22
  p.202, §9.1.33 p.225), software reset not clearing frame memory, and DISPON
  being meaningful only out of sleep (§9.1.19 p.196). Two deliberate omissions:
  it assumes **no panel offset** (which 170-column strip of the 240-column frame
  memory the 1.9" glass shows is an integration value in neither Sitronix's
  document nor the module vendor's drawing — firmware selects it with CASET,
  which the model honours), and it has **no infer-framing-from-byte-values
  fallback** — `attach` refuses a device with no resolvable D/C source instead of
  guessing.
- **A 360° scanning lidar (`ydlidar-scanner`)**, the first scanning lidar in the
  catalog. It streams YDLIDAR scan frames over a UART's RX path, with ranges
  raycast from a declared room plus a drivable target arc. Every wire constant is
  measured off a physical unit — 22.16 s, 306 098 bytes, 3 794 frames, **0
  checksum rejects** — and the capture ships as a fixture:
  `tests/ydlidar_silicon_parity.rs` re-encodes every frame in it through the
  shipped codec, **3 794/3 794 byte-identical**. Three properties of the format
  are invisible to a decoder and each would have produced bytes the device never
  emits: `FSA`/`LSA` bit 0 is a check bit and is always 1 (`raw >> 1` hides it),
  distances are quarter-millimetre (`raw & 3` takes all four values), and
  intensity is 6-bit stored `<< 2`. Two modelling decisions the measurements
  forced: **the head is driven by time, not by frame emission** (tying the angle
  to the byte stream makes the scan rate a function of the baud rate — the unit
  spun at 16.8 Hz on a 230400 link regardless of `spin_hz`, using 60 % of its
  line and idling between frames, 13 806 B/s measured against 13 836 predicted),
  and **no inverse-square intensity**, which the capture contradicts: median
  6-bit intensity is flat between 25 and 40 from 0.25 m to 6.25 m.
- **EFR32MG26 MSC — firmware can write its own flash (243/243 against
  silicon).** MSC was unmapped, so a store to a flash address faulted the bus and
  **nothing on this part could persist across a reset**. It is mapped at
  0x40030000 (RM §4.2.4.1 p.48), registers from RM §6.7 p.134, semantics from
  §6.8. Three things only the die could say: ⚠️ **the reset values are the die's,
  not the manual's** — RM p.143 gives `MSC_STATUS` reset as WREADY|WDATAREADY =
  `0x0800_0008`, a connected BRD2709A reads **`0x0B00_0008`** because PWRON0 and
  PWRON1 are set too, so a driver waiting on PWRON hangs in a twin that models
  the paper reset while working on the bench; ⚠️ **MSC does not answer the bus
  unclocked** — a cold `reset halt` read of 0x40030000 fails outright over SWD,
  as do PRS, LDMA, ICACHE0, SYSCFG and EUSART1 (Series-2 clock gating, not
  TrustZone), and the twin gates it identically; ⚠️ **a flash region is not a RAM
  hole** — `memory_regions` install as zeros, an erased flash byte is 0xFF, so
  `NamedMemoryRange` gains `erased` and the 1 kB user-data page (RM Table 6.1
  p.60) is mapped with it.
- **EFR32MG26 route enforcement on SPI, I2C and UART**, with
  `GPIO_USARTROUTE`/`GPIO_I2CROUTE` mapped. `GPIO_USARTROUTE` was a read-as-zero
  stub and the I2C route window was not mapped at all. On Series 2 a peripheral
  reaches no pad until its route names one, so with those missing nothing
  distinguished routed firmware from unrouted and the models drove their devices
  regardless — **the twin was passing firmware that drives a dead board**.
  ⚠️ Enforcement caught this repo's own fixtures: `spi-smoke` printed
  `frame=00000000`, `i2c-smoke` lost its sensor and `deck-smoke` went dark,
  because none of `firmware-mg26-spi`, `-i2c` or `-deck` programmed a route. All
  three now route from UG594 Table 3.1. Per bus: an unrouted USART raises TXC
  (the shift register really does empty) and reaches no device; an unrouted UART
  TX never reaches the sink, so a serial assertion cannot pass on a pin that does
  not exist; an unrouted I2C controller resolves no device, so every address
  NACKs — and "routed" means **both** wires, since one alone is not a bus. The
  gate is `Option<..>`, installed only from `wire_efr32_timer_pads`, every check
  `is_none_or(..)`, so non-EFR32 controllers take the branch they always took.
- **Waveshare RP2350-Zero (USB-native)** — board page, GP16 system YAML, example
  pack and pinout drawings. UART smoke `RP2350_SMOKE_OK`, instruction audit
  `unsupported_total: 0`. ⚠️ The twin console is UART0; the USB-C port is native
  CDC and is not modelled.
- **Analog-source AI part packs.** Declarative part packs can now declare a
  generic analog-source transport and attach through the kit door, covered by the
  real kit attachment contract (10 tests, including that a part the engine has
  never seen attaches and answers, and that the same part without its pack is
  rejected).
- **A CHEAT-surface ratchet**, reconciling the three fidelity ledgers so the set
  of acknowledged shortcuts can only shrink without an explicit edit.

### Changed
- **`labwired audit` fails closed on an incomplete trace.** `compare_traces`
  compared `min(len(hw), len(sim))` and returned `PASS` whenever that common
  prefix matched — a two-step hardware trace against a one-step simulator trace
  produced `PASS · Verified 1/1 steps match` and labelled the trace
  `COMPATIBLE`. Equal-length, complete aligned traces are now the default audit
  contract; `--max-steps N` and `--allow-prefix` are explicit opt-in scopes, both
  traces must supply a declared bounded scope, the report records alignment,
  available lengths and scope, and an audit `FAIL` exits non-zero. The report
  also states plainly that the tool compares PCs and does **not** hash firmware.
- **A `drift_ack` now lapses.** It was permanent, so an acknowledgement written
  once suppressed a drift report forever.
- **`--write-ack-digests` no longer sweeps boards whose digest nothing reads.**
  It re-stamped every board in the tree; it now stamps only the boards that
  actually drifted.
- **The bus-resident device port is narrowed** — six typed device fields collapse
  into one registry (C-1), and the device traits move to one home with the
  duplicated `GpioObserver` unified.
- **Event-scheduler migration, phases 1 and 2**: 30 duplicated `cfg!` sites
  retired and 8 blockers reclassified, with the conditional-compilation surface
  held by a ratchet (M-1) so it cannot grow back.

### Fixed
- **`analogRead` bus-faulted on the BRD2709A twin — `GPIO_xBUSALLOC` was
  unmapped.** Since labwired #2087 the silabs-arduino `analogRead` writes
  `GPIO_xBUSALLOC` before every conversion, which is silicon-correct: on Series 2
  a pad reaches the IADC only through an analog bus, and every bus is tristate
  out of reset. The chip model never mapped that window, so the write raised a
  BusFault → HardFault and spun in `Default_Handler`. **Every `analogRead` on the
  BRD2709A twin died with no serial output** — the Arduino Matrix `L5_adc` row was
  green at labwired `f86a8658` and red from `57ae78af` on (`LW_L5_BOOT` then
  nothing, PC `0x800858c` = `Default_Handler`, 3 000 000 steps), and the same dead
  sketch ran in the browser wasm and hosted MCP builds through the 2026-09-09
  hackathon, whose reference design carries a slide pot. `efr32s2_busalloc` maps
  the three words.
- **A wired ST7789 lab on `brd2709a` never ran in the browser: "Running", no
  cycle counter, empty serial monitor, panel never paints, no error.** The EFR32
  SPI wire-narration buffer was O(n²). Three facts combine into the quadratic:
  `Spi::new_with_layout` creates the pad line cell eagerly for `Efr32s2Usart`
  only, so the `if self.lines.is_none()` early-out never fires on this family and
  every EFR32 SPI byte enters the narration path; `efr32_wire_flush` re-narrates
  the **entire** held buffer on every call; and it clears that buffer only when
  `emit_between` returns something other than `LevelsOnly`, while `tap_clock()`
  is `None` whenever no logic-capture tap is installed — the default with the
  analyzer closed. The buffer is now capped.
- **ST7789 glass stays physical under firmware rotation.** Configured glass
  windows are kept in physical GRAM coordinates (MADCTL already maps firmware
  writes into physical memory), with legacy orientation-dependent full-controller
  output preserved when no physical window is configured. SPI-driven corner tests
  cover all eight MV/MX/MY combinations plus a full landscape fill that used to
  leave a black strip.
- **The rotary encoder and the keypad drove nothing on read-only input words.**
  `DevicePins` has two seams and they are not interchangeable: `drive_idr_bit` is
  an ordinary MMIO store to the input register, `drive_input_bit` is the
  external-world seam (`set_external_input`). A store to the input word is
  accepted on STM32V2 (IDR @0x10) and **dropped by design** on EFR32s2 (DIN
  @0x14), SAM PORT (IN @0x20, read-only) and ESP32-C3. `RotaryEncoder` and
  `Keypad` drove only the first seam, so on the other three families they were
  silently inert — attach succeeded, `list_inputs` advertised the channel, and
  the stimulus reached nothing.
- **A canvas button now attaches on ESP32, ESP32-S3, RP2040/RP2350 and AVR.** On
  8 of 19 hosted Arduino boards a canvas `button` never became a sim input device
  (`no attached input device exposes channel 'btn/pressed'`), and the undriven pin
  floated low so the sketch printed `LW_BUTTON_PRESSED` with nothing pressed —
  which is why the labwired "Architect button proof matrix" had been red on every
  run since it was created on 2026-08-20. `attach_esp32_external_devices` handled
  `external_devices` only and now runs the same `board_io` button pass
  `from_config` runs; on the S3 the drive was additionally swallowed by the
  `low_mmio` catch-all registered before the `gpio` twin, because
  `drive_input_bit` resolved by first match and now uses `find_peripheral_index`.
- **The STM32H563 ADC is L4-class, not H7-class, and one unmodelled
  self-clearing bit caused two failures.** `CR.ADCAL` is a self-clearing command
  bit that hardware clears when calibration completes; the L4 layout latched CR
  verbatim and said so, so a HAL running ST's own documented
  `while (ADC->CR & ADC_CR_ADCAL);` spun forever. That hang moved stm32h563 onto
  the `stm32h7` profile on 2026-08-12 under the note "H5 ADC is the H7-class IP …
  not L4" — **both halves are false**, and the evidence was already in this repo:
  the H563 ADC1 register map is identical to the L476's plus `ADC_OR`, while the
  real H7 (H735) differs in 8 registers. This closes the last open row in the
  architecture ledger (`core-full` step 13 of 13).
- **`-Tlink.x` has one source; main's cold build was broken** by the script being
  passed twice.

### CI and internals
- The clippy scope is derived from the workspace instead of from
  `default-members`, so no host crate goes unlinted.
- Every `#[ignore]` states why, and the skip roster is printed rather than
  reported as a bare count.
- The Arduino fleet gate can no longer report "full fleet pass" with zero
  compiles.
- The wasm error-boundary ratchet sees every file in the crate.
- `every_family_factory_type_is_reachable` derives the family list rather than
  restating it.
- Scheduled workflows no longer run — or mail — on forks, and extension-registry
  checks are out of the core canary.

## [0.22.2] - 2026-08-26

### Changed
- **The EFR32 TIMER compare is a level match on `CNT == OC`, measured on a
  BRD2709A die.** A counter *written* onto its compare value and then started
  latches `IF.CCn` on its first counter step, without ever arriving there —
  silicon over SWD: TIMER0, `PRESC = 1023`, `TOP = 0xFFFF`, `CC0_OC = 0x8000`,
  `CNT` pre-loaded to `0x8000`, `IF` reads `0x10` at 250 ms with `CNT` at
  `0x9268`, which is inside the first pass of a 3.5 s period. The model required
  arrival and stayed silent for a whole period. The same run pins the other
  half: `IF` read back `0x00000000` while `CNT == OC` and the counter was
  stopped, so the match is gated on the counter being clocked, not on the
  register values alone. It is now modelled as a one-shot pending match armed by
  the events that make a value resident (`CMD.START`, a `CNT` write, a
  `CC_OC`/`CC_CFG` write) and consumed by the next counter step — deliberately
  NOT a standing "also compare the value you start from" rule, which would
  re-latch every compare on the following tick and hand firmware two interrupts
  per match. The trajectory rule below is unchanged, and a lumped advance still
  latches exactly what the same number of single steps latch. Pinned by
  `crates/core/tests/efr32mg26_timer_compare_level.rs`, which replays the die's
  register sequence against the real BRD2709A bus.
- **The EFR32MG26 (BRD2709A) runs walk-free.** Every peripheral on that bus now
  either rides the event scheduler or provably does nothing on the per-cycle
  walk, so `SystemBus::derive_walk_deletable()` is true with no hand flag and
  the board reaches the recommended tick interval instead of executing one
  instruction per batch. Fifteen models moved: the ten `TIMER` instances (lazy
  counter advanced in closed form, with interrupt and PWM-pad wakes scheduled at
  their exact cycles), the four `I2C` instances and the `IADC`, the GPIO
  external-interrupt block, and the `virtual_ble` controller. Behaviour is
  pinned against the pre-migration per-cycle walk by
  `crates/core/tests/efr32mg26_walk_differential.rs`, which runs the committed
  BRD2709A firmware both ways and compares the full architectural state, the
  NVIC pending latch, the migrated peripherals' registers and the board LED pad
  levels after **every retired instruction**.
- **A compare on the EFR32 TIMER no longer fires when `OC == CNT`.** The wrapped
  branch of the counter advance latched every channel whose `OC` was at or above
  the current count, so an advance that wrapped flagged a compare the counter was
  *leaving* rather than arriving at. It is now the value the counter actually
  takes, which is also what makes a lumped advance latch exactly what the same
  number of single steps latch — the property the scheduler path depends on.
- **`Peripheral::observes_gpio_edges()`** — the bus's per-cycle GPIO
  edge-detection pass is kept alive by asking the peripherals whether any of them
  consumes edges, instead of by looking for a peripheral named `gpio0`/`gpio1`.
  That name is a Nordic spelling; a part that letters its ports answered "nothing
  to scan", so on a walk-free bus the fast path would have deleted the only route
  by which a pad movement reaches an external-interrupt line.
- **`labwired run` exits 3 on a RISC-V simulation fault too.** v0.22.1 below
  announces that "`labwired run` exits 3 when the run ends on a simulation
  fault"; the change only landed on ARM. Both RISC-V loops kept
  `tracing::debug!("… halt: {e}")` followed by `EXIT_PASS`, and `debug!` prints
  nothing at the default log level — so a `MemoryViolation` or a `DecodeError`
  on the ESP32-C3, the most-used board, produced **zero bytes of stderr and exit
  0**. Both loops now name the fault and its PC on stderr and return
  `EXIT_RUNTIME_ERROR`, the same as ARM and Xtensa. `--allow-sim-error` restores
  exit 0 for callers that own the verdict and read it from the output.

## [0.22.1] - 2026-08-14

A one-change release, because the change is one the last release made
impossible to trust: with v0.22.0 in hand, a harness could not use the exit
status of `labwired run` to tell a completed run from a firmware that faulted.

### Changed
- **`labwired run` exits 3 when the run ends on a simulation fault.** It used to
  print `simulation error: Memory access violation at 0x…` and exit **0**, so
  `labwired run … && echo ok` printed `ok` for firmware that died on its second
  instruction, and any harness judging by exit status read a fault as a pass.
  Xtensa already exited non-zero on the same class of failure; ARM is now
  consistent with it, in both the default and `--batched` loops. `--allow-sim-error`
  restores the old behaviour for callers that own the verdict and read it from
  the output — the TIER1 matrix takes the protocol lines on stdout as the result
  and ignores the exit code either way.

## [0.22.0] - 2026-08-14

The install release. Everything below was found by running the instructions we
publish, on the platforms we claim, rather than by reading them.

### Fixed
- **The documented one-liner installs a CLI again.** `curl … install.sh | sh`
  resolved "latest" to `firmware-demos-v3` — an asset-only demo release with no
  CLI archive — 404'd, and silently escalated to downloading a Rust toolchain
  and building from source. Dead from 2026-08-01 to 2026-08-14 on every
  platform.
- **The Linux archives start on the distributions people run.** They were built
  on `ubuntu-latest` and required `GLIBC_2.39`, so they could not start on
  Ubuntu 22.04 LTS, Debian 12 (every Raspberry Pi OS), RHEL 9 or Amazon Linux
  2023. They are now built against a 2.31 floor, asserted with `readelf`, and
  started in `debian:12`, `ubuntu:22.04` and `almalinux:9` before the release
  job may publish.
- **An install that produced an unusable binary reported success.** The
  installer now runs what it installed and names the reason when it cannot
  start.
- Four documented commands could not run as written, including
  `labwired run --system …` — that flag has never existed on that subcommand.

### Added
- **Windows.** `x86_64-pc-windows-msvc` archives ship from this release.
  Nothing had blocked it; no leg of the release had ever asked for it.
- **The runner image is published for arm64 as well**, and now carries the
  released binary instead of a separate rebuild of the same commit. `docker
  pull` failed outright on Apple Silicon before this.
- Install failures are reported (enumerated fields only, `LABWIRED_TELEMETRY=0`
  or `DO_NOT_TRACK` to opt out), and an install canary runs the published
  instructions every six hours across nine platform legs.

### Changed
- Shipped binaries are stripped: the Linux archives went from 65 MB to 12 MB.

### Added
- **`labwired run --batched`** drives ARM through
  `Machine::advance(AdvanceRequest::run(..))` — the call the browser makes from
  `Sim::step_batch` — instead of the one-instruction-per-call `Machine::step()`
  loop. It is an assertion, not a hint: the run fails rather than falling back on
  any chip family or option combination that cannot take the batched path
  (Xtensa has no `Machine`-driven loop; RISC-V's per-instruction instrumentation
  turns batching off), and it prints a `[batched] instructions=.. batches=..
  steps_per_batch=..` line so a caller can prove which loop executed. The default
  `labwired run` for ARM is unchanged.

### Changed
- **ARMv7-M fault escalation now defaults ON** (#903 shipped it flagged and
  off). A precise data-access fault on Cortex-M raises BusFault — escalating to
  HardFault per B1.5.14 when the handler is not enabled — instead of aborting
  the run with `memory_violation`, and the SCB serves the SHCSR/CFSR/HFSR/
  MMFAR/BFAR register surface. `LABWIRED_CORTEXM_FAULTS=0` (or `false`) is the
  process-wide opt-out that keeps the legacy #880 abort contract;
  `CortexM::set_faults_enabled` remains the per-core override. Instruction
  fetch, vector-table reads and stacking faults stay on the abort path by
  design, so `examples/ci/dummy-memory-violation.yaml` is unaffected.

### Fixed
- **Two I²C parts powered up in a state silicon never powers up in.** Firmware
  that relies on the documented power-on state worked in simulation and would
  have failed on hardware — the exact class of bug this twin exists to catch.
  - **VEML7700 booted RUNNING; silicon boots SHUT DOWN.** `ALS_CONF` (0x00) reset
    was `0x0000`; the datasheet (Rev. 1.8 p7) says *"Command code 0 default value
    is 01 = devices is shut down"*, bit 0 `ALS_SD`. Reset is now `0x0001`, and
    the behaviour behind it is modelled too: `ALS` / `WHITE` are gated on
    `ALS_SD` via a new declarative `zero_when` primitive, so a shut-down part
    reports `0x0000` instead of a plausible light level. Known gaps (no ~2.5 ms
    startup latency; mid-flight shutdown is an unspecified guess; `PSM`,
    `ALS_WH`/`ALS_WL` and `ALS_INT` remain storage-only) are documented in
    `configs/devices/veml7700.yaml`.
  - **PCA9685 powered up all-zero.** Only MODE1 (`0x11`) had a reset value. Added
    the rest from the datasheet (Rev. 4): MODE2 `0x04`, SUBADR1/2/3
    `0xE2`/`0xE4`/`0xE8`, ALLCALLADR `0xE0`, all sixteen `LEDn_OFF_H` `0x10`
    ("full OFF"), PRE_SCALE `0x1E`. These make the registers READ BACK like
    silicon; none of the functions they select are implemented (no output drive,
    no All-Call/subaddress bus response, no full-OFF gating, no PWM frequency) —
    the gap list is in `configs/devices/pca9685.yaml`. `ALL_LED_ON_H` (0xFB) and
    `ALL_LED_OFF_H` (0xFD) are deliberately left at `0x00`: the datasheet
    contradicts itself (p25 Table 8 vs p13 Table 4) and we do not resolve that
    for the vendor.
  - Both hand-written byte-parity oracles moved with their descriptors, and the
    power-on state is now asserted **absolutely against the datasheet on each
    model independently** — parity alone would stay green if both sides carried
    the same defect, which is exactly how these two survived.
- **The per-board throughput gate was blind on the path users actually run.**
  `scripts/perf/board_perf.py` drove ARM through `Machine::step()` while the
  browser drives `Machine::advance` — so #830, worth 9-16x on the batched path,
  measured +0.2-0.4% across all 22 ARM boards, and a regression in ARM batch
  orchestration was invisible. The gate now measures every board in every
  execution mode its CLI driver has (`step` and/or `batch`), derived from the
  fixture rather than hand-listed, and refuses to record a `batch` number
  without the CLI's proof-of-path line. Measured on the browser feature set:
  stm32l476 1944.1 Ir/step stepped vs 203.6 batched (9.6x), nrf5340 3223.5 vs
  205.2 (15.7x), rp2040 1166.6 vs 201.2 (5.8x). Three boards barely move,
  correctly: stm32h563/stm32h735 model FLASH ops (`requires_cycle_accurate`)
  and nrf54l15's bus reports `max_safe_tick_interval() == 1`, so their batches
  are one instruction wide — on nrf54l15 the batched path is 1.5% *dearer* per
  step than single-stepping, which is now visible rather than unmeasured.
  `scripts/perf/baselines.json` is now `{board: {mode: Ir/step}}`.

### Known issues
- **The batched ARM path diverges from single-stepping on nrf52832, nrf52840
  and rp2040.** All three report `TIER1 timer FAIL code=timer-not-advancing`
  under `--batched`: firmware polling a free-running counter in a tight loop
  sees it frozen, because inside a multi-instruction CPU batch the peripheral
  read-side clock only resyncs at the batch boundary. This predates the flag —
  the browser has run this path since #830 — and is now pinned by
  `crates/cli/tests/arm_batched_path.rs`, which fails both when a new board
  starts diverging and when a listed one stops.
  `crates/core/tests/nrf52_timer_walk_differential.rs` does not catch it: it
  widens the tick interval while holding the CPU quantum at 1.
- **ESP32-C3 drift gate was watching the wrong files.** The C3's tier is a
  reset-state oracle asserted against the declarative descriptors in
  `configs/peripherals/esp32c3/`, and none of the 29 the chip yaml wires were in
  its `models` drift-watch list — nor was `peripherals/esp_uart.rs`, where the
  real UART0/UART1 register map moved on 2026-07-28. Those files could change
  without the board's "silicon-verified" row ever going stale. Same hole on
  `esp32s3` (3 descriptors + `esp_uart.rs`), `rp2040` and `mkw41z4`; all filled.
  `generate_validation_status.py` now audits the watch list under `--check` /
  `--drift`: every `path:` a chip yaml wires must be covered by that board's
  `models`, and every listed path must exist. No board's status changed — every
  newly watched path predates the covering `drift_ack`.
- `docs/boards/VALIDATION_STATUS.md` regenerated: `nrf52840` and
  `seeed-xiao-nrf52840-sense` now correctly read `✖ DRIFT` (model 2026-07-30 >
  capture 2026-06-17, past the 2026-07-27 ack) instead of claiming an ack that
  no longer covers them.

### Added
- **`zero_when` register power-gate** for the declarative device DSL: while any
  masked bit of a named register is set, the gated register reads all-zero
  instead of reporting its measurement. Shared by the I²C and SPI engines, with
  validation that rejects a dangling reference, an empty mask, a self-gate, or a
  gate bit firmware could never clear. The VEML7700's `ALS_SD` shutdown bit is
  its first user.

## [0.21.0] - 2026-07-27

### Added
- **Built-in chips**: the chip descriptors in `configs/chips/` are bundled with
  the CLI and addressable by name, so a project no longer copies one into its
  repository. `inputs.chip: "stm32f103"` is the whole configuration for firmware
  with nothing wired to it — no manifest, no descriptor copy — and a manifest's
  `chip:` field accepts the same bare names. Anything with a separator or a YAML
  extension is still a path, so existing scripts are unaffected.
- **`labwired chips`** lists the bundled chips.

### Changed
- Systems resolve once into a `ResolvedSystem` passed to the runners, replacing
  five sites that each re-read and re-parsed the manifest. A built-in-chip run
  reports `system: null` in its artifacts, because there is no system file.

## [0.20.0] - 2026-07-27

### Added
- **Declarative UART RX injection**: test scripts (schema 1.2) accept
  `uart_injections`, pushing bytes into a named UART's receive queue at
  `at_start` or `after_cycles`. Firmware that blocks on a read — loopback
  examples, command parsers, GPS/modem drivers — is now testable in CI without
  physical wiring. Bytes injected before the firmware configures the UART are
  buffered, not dropped; an unknown UART name is a hard error rather than a
  silent pass.
- **RP2040 peripherals** and an **ESP32 ROM-boot path** that runs images
  without an ELF.
- **SVD conformance gate** for register-map drift, and a Wi-Fi AP component
  with a universal test.

### Fixed
- Tier-1 register-map corrections for STM32WB55, WBA52 (LPUART1 IRQ), and
  G474.
- EXTI forced-tick delivery under the scheduler, and ROM-boot step-ceiling
  resume.

v0.20.0 is the first release carrying `uart_injections`; the documented runner
pins move to it in a follow-up once the release assets are published.

## [0.19.2] - 2026-07-15

### Fixed
- **Release runner smoke**: Bind-mounted container runs now preserve the
  caller's artifact ownership, so the published image and archive-backed
  GitHub Action can write report bundles in the same workspace.

### Changed
- **Public runner default**: The GitHub Action, integration templates, and
  documented release pins now use the verified v0.19.2 runner contract.

## [0.19.1] - 2026-07-15

### Fixed
- **Environment completion**: `inputs.env` scripts can opt into the same
  durable assertion-pass stop contract as single-machine runs, including the
  settling window and minimum-step floor. Node runtime failures and configured
  wall-time/cycle/UART limits retain precedence over completion.
- **CI runner image**: The image now builds against the same Debian/glibc
  baseline it runs on. The required Core CI check builds and executes the final
  image before a release tag can be created.

### Changed
- **Public runner default**: The one-step GitHub Action now defaults to the
  v0.19.1 immutable CLI release; release smoke exercises both that default and
  an explicit release pin.

## [0.19.0] - 2026-07-14

### Added
- **Released multi-node CI runner**: GitHub Actions and OCI release smoke tests
  can run a complete inputs.env world from YAML and publish a self-contained
  report bundle without rebuilding LabWired.
- **Environment result contract**: Multi-node runs write an explicit
  1.0-environment result schema with per-node provenance and fidelity gaps.

### Fixed
- **Environment CI safety and evidence**: Strict environment-manifest
  validation, deterministic snapshot peripheral ordering, explicit CAN
  peripheral selection, and correct safety-stop / assertion precedence make
  multi-node evidence reproducible and fail-closed.

## [0.18.0] - 2026-07-09

### Added
- **Bus-agnostic Component IR**: Declarative component models can now share one
  engine across I2C and read-only SPI devices.
- **One-step SVD ingestion**: `labwired asset ingest-svd` converts vendor SVD
  input into a runnable declarative chip path.
- **Native IO-Link simulation path**: LabWired can bridge to the native C
  IO-Link master, run cyclic PD-out frames, isolate multiple device contexts,
  and execute multi-node IO-Link worlds in CI.
- **Firmware exercise matrix**: Added an explicit matrix for which real
  firmware paths exercise each modeled board/peripheral capability, backed by
  generated tier-1 scoreboards.
- **KW41Z Zephyr and display coverage**: Added unmodified Zephyr hello,
  FXOS8700 activity, Nokia 5110 display, and visible activity-display examples.
- **Generic input and stimuli flow**: Added `SimInput` channels and declarative
  input stimuli so tests can drive modeled sensors and inputs mid-run.
- **Bus trace and analyzer exports**: Added a shared trace event stream,
  universal tracing wrappers for attached I2C/SPI devices, WASM trace draining,
  and CLI JSON/VCD export via `--bus-trace-out`.
- **Peripheral egress bridge and relay**: Simulated peripheral output can be
  forwarded through validated MQTT/TCP/HTTP-style egress flows.
- **Faithful ESP32-C3 / ESP32-S3 browser paths**: Added lazy ROM injection,
  flash-image ROM boot in WASM, ESP32-C3 SSD1306/OLED paint proof, and
  `labwired test --rom-boot` coverage for faithful ESP targets.
- **Universal peripheral inspect interface**: Added a common inspection surface
  for machine/peripheral state, including ESP32-C3 inspect integration.
- **Snapshot app-entry cache**: Faithful ESP32-C3 boot can be cached at app
  entry and resumed for faster interactive startup.
- **Additional examples and devices**: Added RP2040 Arduino Mbed-OS USB CDC,
  CAN player replay, F103 J1939 monitor, CANmod GPS simulation, display catalog
  devices, and ESP32-C3 display workshop labs.

### Changed
- **Unified pin mapping**: Chip descriptors now carry an authoritative `pins`
  map; runtime routing resolves through that map instead of parsing pin names or
  falling back silently.
- **Canonical config loading**: Rust `resolve()` now follows the TypeScript
  oracle for byte-identical canonical config behavior.
- **IO-Link wire conformance**: Device and master pins were aligned to the
  V1.1.5 spec-conformant wire mapping.
- **Browser runtime performance**: WASM builds use smaller/faster settings,
  lazy ROM loading, idle fast-forward, cached C3 tick/IRQ routing, and batched
  RISC-V stepping.
- **Test runner stop semantics**: Assertion-pass stop handling now supports a
  settle window and minimum-step floor for more stable scripted runs.
- **Release-facing README**: Rewrote the project README around concrete
  capabilities, examples, validation scope, and a verified smoke command.

### Fixed
- **IO-Link correctness and observability**: Repaired IO-Link debug/analyzer
  flow, native stack routing, multi-device state isolation, station console
  labeling, station USART scoping, and the four-port master PHY ABI.
- **nRF52 firmware fidelity**: Modeled TWIM transfer latency, both write-read
  paths, RTC LFCLK timing, and legacy UART TXD behavior for Arduino output.
- **Cortex-M and instruction fidelity**: Cleared stale pending exception bits
  after NVIC ICPR, fixed LDM T1 writeback when the base register is in the
  register list, and covered CPU arithmetic behavior used by IO-Link flows.
- **ESP32-C3 / SSD1306 paths**: Fixed OLED I2C transactions, split-command
  SSD1306 state, dynamic bus tick caching, GPIO flash boot strap values,
  read-fresh ROM-boot timers, scheduler tick walking, and workshop firmware
  display/serial behavior.
- **STM32 and RP2040 bring-up**: Modeled STM32L476 PLLSAI ready bits for
  Arduino HAL boot and RP2040 XIP_SSI for boot2/XIP completion.
- **Modeling failures become explicit**: PCD8544 D/C pin resolution and
  vendor-neutral GPIO routing now fail loudly instead of guessing a fallback.
- **CI and packaging stability**: Restored strict onboarding smoke gates, pinned
  the thumbv6m smoke linker path, reduced unnecessary GitHub Actions usage, and
  aligned the published LabWired action failure policy.

## [0.17.10] - 2026-06-29

### Fixed
- **nRF52 TWIM event register offsets**: Three event registers had wrong peripheral offsets in the model, making them invisible to firmware. The nrfx driver computes bit positions via `(offset - 0x100) / 4`, so the register at bit 18 must live at `0x100 + 18*4 = 0x148`, bit 23 at `0x15C`, bit 24 at `0x160`. The model had `EVENTS_SUSPENDED` at `0x128` (hardware: `0x148`), `EVENTS_LASTRX` at `0x158` (hardware: `0x15C`), `EVENTS_LASTTX` at `0x15C` (hardware: `0x160`). Consequences: (1) the ISR/polling loop never saw `EVENTS_SUSPENDED`, so `nrfx` never wrote `TASKS_RESUME` and the RX phase never started; (2) `EVENTS_LASTRX` was never seen at the correct offset, so completion was never acknowledged; (3) stale events at wrong offsets were never cleared by firmware, causing spurious IRQ loops that ate all simulation steps without producing UART output. Fixes Zephyr BME280 `i2c_write_read` hanging and simulation timeout.

## [0.17.9] - 2026-06-29

### Fixed
- **nRF52 TWIM TASKS_RESUME handling**: `nrfx` issues `TASKS_RESUME` (not `TASKS_STARTRX`) to restart the bus after `EVENTS_SUSPENDED` in the TX_NO_STOP (write-then-read) path. The model previously treated `TASKS_RESUME` as a no-op, causing the follow-on RX transfer to never start. The bus would hang waiting for `EVENTS_STOPPED` (from `LASTRX_STOP`), producing a simulation timeout for every I2C `write_read_dt` call. Fixed by routing `TASKS_RESUME` to `PENDING_RX` when the driver has already set up `RXD.PTR`/`RXD.MAXCNT`.

## [0.17.8] - 2026-06-29

### Fixed
- **nRF52 TWIM SHORTS register bit positions**: The `SHORTS` constants were shifted one position low relative to the nRF52840 Product Specification. `LASTTX_STOP` was at bit 8 (hardware: bit 9), `LASTRX_STOP` was at bit 9 (hardware: bit 12). The hardware uses bits 7-12: LASTTX_STARTRX(7), LASTTX_SUSPEND(8), LASTTX_STOP(9), LASTRX_STARTTX(10), LASTRX_SUSPEND(11), LASTRX_STOP(12). With the wrong positions, `nrfx_twim_xfer(XFER_RX)` wrote `LASTRX_STOP_MASK=1<<12` which was filtered out by `SHORTS_MASK`, so the STOPPED event never fired, the completion semaphore timed out (500 ms), and every I2C read returned -EAGAIN. Fixes BME280 `device_is_ready` = false in Zephyr.
- **nRF52 TWIM LASTTX_SUSPEND event**: Added `EVENTS_SUSPENDED` (offset 0x128, `INTEN` bit 18) to fire when the `SHORT_LASTTX_SUSPEND` path is taken (TX_NO_STOP mode used by `nrfx` for combined write-read transfers). Previously the model misidentified `LASTTX_SUSPEND` as `LASTTX_STOP` and fired `EVENTS_STOPPED` instead, which masked the RX semaphore timeout for the follow-on read.
- **nRF52 TWIM I2C device `stop()` on transaction end**: The TWIM model now calls `I2cDevice::stop()` when `EVENTS_STOPPED` fires (via `LASTTX_STOP`, `LASTRX_STOP`, or `TASKS_STOP`). Without this, the BME280 `register_address_written` flag was never cleared between transactions, corrupting register addressing for all transfers after the first.

## [0.17.7] - 2026-06-29

### Fixed
- **nRF52 SerialInstance pre-enable PSEL shadow**: Zephyr pinctrl writes PSEL.SCL/SDA (offsets 0x508/0x50C) before the ENABLE register is set. The SPIM0/TWIM0 mux was silently dropping those writes (falling to the no-op `_ => {}` arm), leaving PSEL at 0xFFFF_FFFF. `nrfx_twim_init` then called `nrfx_twi_twim_bus_recover(0x7FFFFFFF, 0x7FFFFFFF)` → `nrf_gpio_pin_present_check(0x7FFFFFFF)` → assertion failure at boot. Fix: route pre-enable writes/reads to the TWIM model so pinctrl's PSEL setup is preserved.

## [0.17.1] - 2026-06-20

### Fixed
- **STM32F407 SPI1 CR1 bit 12 (CRCNEXT)**: F407 silicon does not latch CRCNEXT (writing 0xFFFF reads back 0xEFFF), unlike F103 which keeps it writable. The shared classic-SPI model treated F1/F4 identically; it now applies a per-part `cr1_mask` (chip-config driven, default fully-writable 0xFFFF; F407 → 0xEFFF), mirroring the existing `cr2_mask`. Caught by the live F407 register diff.

### Added
- **hw-oracle connect-under-reset**: `LABWIRED_OPENOCD_CONNECT_UNDER_RESET` (assert SRST during connect/examine) + `LABWIRED_ADAPTER_SPEED` overrides in the OpenOCD wrapper, for boards whose running firmware disables/repurposes the SWD pins.

### Validation
- All six silicon-tier boards (stm32f103, stm32l073, stm32l476, stm32h563, stm32f407, esp32s3) re-captured on live silicon 2026-06-20; drift_acks cleared.

## [0.17.0] - 2026-06-19

### Added
- **Classical CAN (bxCAN) model** for STM32F1: loopback + frame trace, strict silicon-pinned acceptance filtering, bit-timing bus-off and bus-attach, and a real two-node CAN bus (a virtual UDS tester driving an F103 ECU).
- **RCC clock-gating model** for STM32F1 / L4: gated peripherals are inaccessible until their RCC enable bit is set (opt-in via the chip-YAML `clock:` field).
- **STM32F103C8 SRAM** modeled at its physical 20 KB.
- **nRF52840 proximity lab**: ALARM in-range threshold raised to 50 cm.

### Fixed
- **STMIA.W** decoded as STMDB (struct-copy idiom wrote below the destination).
- **Register-coverage probe** is now clock-gating-independent (`SystemBus::set_clock_gating_bypass`, measurement-only) so coverage reflects whether a register is modeled, not whether its clock is currently on. Runtime gating is unchanged.

## [0.16.0] - 2026-06-18

### Fixed
- **Bit-band translation gated on cores that have it (M3/M4)**: the bus applied Cortex-M bit-band alias translation (0x4200_0000–0x43FF_FFFF → bit ops on 0x4000_0000) to every ARM chip, but the feature exists only on Cortex-M3/M4. M33 parts (STM32H563, STM32WBA52) map their real GPIO ports at 0x4202_xxxx, so word accesses there were translated into bit-band operations and never reached the GPIO model. Chip descriptors now carry an explicit `core` field; `SystemBus::from_config` enables translation only for `cortex-m3`/`cortex-m4` (configs without a `core` field keep the historical Arm default). Un-blocks the Tier-1 `gpio` cells for `stm32h563` and `stm32wba52` and the NUCLEO-H563ZI io-smoke.
- **T1 shift-immediate flags inside IT blocks**: the 16-bit `LSL`/`LSR`/`ASR` immediate encodings updated N/Z unconditionally, but the architecture defines `setflags = !InITBlock()`. A flag update mid-IT-block re-evaluated the remaining block conditions and skipped instructions (observed as a false `gpio-bitband-shadow` FAIL in the Tier-1 H563/WBA52 fixtures after the bus fix).
- **nRF52840 build targets**: corrected pin and proximity example build targets so the nRF52840 labs build and run.
- **Proximity CLI cycle-accuracy**: the proximity demo now runs on the cycle-accurate CLI path.

### Added
- **ESP32-S3 GDMA peripheral-coupled mode**: GDMA now moves real bytes between descriptor chains and the UART (UHCI0), SPI2, SPI3, I2S0 and I2S1 models, routed by the new `IN_PERI_SEL`/`OUT_PERI_SEL` registers. UART couples through UART0's real MMIO FIFO; SPI transactions kicked with `SPI_DMA_TX_ENA`/`SPI_DMA_RX_ENA` defer completion until GDMA supplies MOSI / consumes MISO bytes (attached-device responses included); I2S streams samples gated by TX/RX_START with `RXEOF_NUM` honored as a byte count. Transfers pump incrementally (64 bytes/tick); IN (RX) descriptors are written back with the owner bit cleared and the received length in dw0[23:12], while OUT (TX) owner writeback is gated on `OUT_AUTO_WRBACK` (`OUT_CONF0` bit 2, as on silicon) — with the bit clear a completed OUT chain can be re-kicked unchanged (M2M walks follow the same writeback rules). Unmodeled peripheral ids (AES, SHA, ADC, RMT, LCD_CAM, unbound) keep the auto-complete fallback.
- **`core` field in chip descriptors** (`configs/chips/*.yaml`): exact CPU core (e.g. `cortex-m3`, `cortex-m33`, `cortex-m0+`). `arch` collapses all Cortex-M variants, so core-specific bus behavior keys off this field; SVD-IR imports derive it from the CMSIS `arch` automatically. All in-tree ARM chip yamls now declare it.
- **ESP32-S3 Faithful ROM Auto-Provisioning** (`crates/core/src/boot/esp32s3_rom.rs`): the real Espressif boot ROM is now discovered and extracted automatically from the installed toolchain (PlatformIO/ESP-IDF), cached by ELF content hash, and loaded by default — so `--rom-boot` needs only `LABWIRED_ESP32S3_FLASH` (no manual `make_esp32s3_rom_bins.py` step or `LABWIRED_ESP32S3_ROM/_DROM` env vars). The Rust extractor is byte-identical to the previous Python script. `LABWIRED_ESP32S3_ROM_ELF` overrides the ELF path; pre-extracted `LABWIRED_ESP32S3_ROM/_DROM` bins still work.
- **`Esp32s3BootMode` telemetry**: `Esp32s3Wiring.boot_mode` reports `Faithful` (real ROM) vs `Harness` (no blob found → thunk fallback); the CLI `--rom-boot` path uses it to fail clearly when no real ROM is available.
- **`LABWIRED_ESP32S3_FASTBOOT`** opt-out: forces the fast-boot/thunk path even when a real ROM is available (playground speed; deterministic fast-boot tests).
- **SoC Factory architecture**: peripherals are now built from per-family factories backed by a const peripheral table with a thin `from_config` match, replacing bespoke per-chip wiring. Generic, nRF52, and ESP32 (LX6/LX7) families migrated; adding a chip is now a table entry plus a factory hook.
- **Silicon-validation / drift gate**: a CI gate compares the model against silicon-derived expectations and fails on drift; board status (`docs`/coverage) is auto-generated from chip configs and smoke results.
- **ESP32 real-boot de-thunk**: the ESP32 (LX6) boot path runs the real ROM instead of harness thunks where a blob is available, closing the gap between faithful and fast-boot behavior.
- **Real-CAN UDS analyzer (core)**: frame-level CAN/UDS capture and decode in the core, feeding the playground logic analyzer.
- **STM32H5 FDCAN support**: M_CAN peripheral for the H5 family (fixed RAM layout), enabling H563 FDCAN labs.

### Changed
- **Module-split refactor**: the bus (routing, tick, accessors, modules), CLI command surface (run/test/snapshot/net-harness families), Xtensa core, and WASM inspect/inputs layers were split into focused modules — no behavior change, smaller compile units, clearer ownership.
- **Fast PR CI gate**: a fast core-integrity gate runs on every PR; the full suite runs post-merge (see `ci/fast-pr-gate`).
- **Data-driven coverage matrix**: the capability/coverage matrix is generated from config + smoke data rather than hand-maintained tables.
- **ESP32-S3 I2C0 interrupt source corrected** to `ETS_I2C_EXT0_INTR_SOURCE = 42` (was 49). The wrong source left the interrupt parked at a disabled CPU interrupt, so ESP-IDF's interrupt-driven `i2c_master` never completed and returned `ESP_ERR_INVALID_STATE`. The unmodified SpiceDispenser firmware now drives its PCA9685 servos over I2C on the faithful path.
- **`proper_model` (XIP flash-cache wiring) unified** with the resolved ROM: both the MMU-aware XIP model and the boot mode now derive from a single `provision_rom_images()` call, so they can never diverge.

## [0.15.0] - 2026-05-23

### Added
- **Dual-Core ESP32 / ESP32-S3 Simulation**: Round-robin step loop with PRO_CPU / APP_CPU, `PRID` register exposing `xPortGetCoreID()`, cross-core IPI bridge wiring `DPORT_CPU_INTR_FROM_CPU_n_REG` triggers into the target CPU's `INTERRUPT` bit so `esp_crosscore_int_send_yield` lands.
- **Runtime Snapshot Subsystem**: `Machine::with_secondary_cpu`, `Machine::{take,apply}_runtime_snapshot`, CLI `snapshot capture` subcommand, WASM `apply_runtime_snapshot(bytes)` + `take_runtime_snapshot()`. Cold-boot collapses from 30 s to ~0.5 s in the playground.
- **Arduino-ESP32 / FreeRTOS Bring-Up Thunks** (`crates/core/src/peripherals/esp32s3/rom_thunks.rs`): `abort_halt`, `esp_clk_cpu_freq_240mhz`, `x_queue_create_mutex_static_echo`, `x_task_get_current_task_handle`, `return_pd_true`, `spi_start_bus_fake`, `spi_class_begin_transaction` (lazy `spi_t` init with `USR_MOSI` auto-enable), `xQueueGiveMutexRecursive`, `esp_log_impl_lock`, recursive-mutex create stubs, `esp_ipc_init`/`esp_ipc_isr_init` no-ops.
- **Loader Auto-Discovery**: `extract_arduino_esp32_thunks` + `resolve_symbol_in_elf` resolve HardwareSerial / SPI / mutex / log-lock / IPC-init symbols by name from the ELF's `.symtab`, so installed thunks gate strictly on symbol presence (stripped ELFs that don't import the symbol are untouched).
- **Boot Snapshot Pipeline**: Capture a post-paint state blob from any heavy ESP32 firmware via `labwired snapshot capture` and replay it in the playground in ~0.5 s.
- **Unified Demo Registry**: `BoardConfig`-driven `fetch-demo-firmware.sh` and per-board snapshot blobs.
- **Dual-Core PxList Diagnostic Dump**: CLI flag dumps the kernel ready/delayed list state on both cores for diagnosing scheduler regressions.

### Changed
- **Xtensa `WSR.INTSET` Semantics**: SR id 226 writes now raise pending IRQ bits in `INTERRUPT` instead of being silently dropped — required for FreeRTOS `portYIELD()` software interrupt to fire (`crates/core/src/cpu/xtensa_sr.rs`).
- **CCOMPARE0 Ack-on-Write**: Writes ack bit 6 in `INTERRUPT` and re-raise if the new compare value is already ≤ `CCOUNT`, closing the silent-timer case where boot-allocator latency pushed the first compare past `CCOUNT` (`crates/core/src/cpu/xtensa_sr.rs`).
- **`xTaskGetCurrentTaskHandle`**: Removed from generic `nop_return_zero` list — now uses dedicated thunk reading `pxCurrentTCB[core]` via the `PX_CURRENT_TCB_ADDR` thread-local seed.
- **Fake `spi_t` Region**: Moved out of the firmware DRAM allocator's reach (`0x3FFD_F000` → `0x3FFF_FF00` in SRAM1) to prevent silent overwrite by heap growth.
- **`return_pd_true` Visibility**: Now emits a one-time `tracing::warn!` on first call so the stub's activation is loud in logs — future regressions where a take *should* block will be visible instead of silently succeeding.

### Fixed
- **IPC-Task Spin / Scheduler-Tick Starvation**: Combined fix from `WSR.INTSET` raising `SOFTWARE0` and `CCOMPARE0` ack-and-rearm; Arduino-ESP32 firmware now progresses past `xQueueSemaphoreTake` into `app_main` / `setup()`.
- **`esp_newlib_locks_init` Assertion Failure**: `xQueueCreateMutexStatic` returning 0 now echoes the static-buffer argument so the lock pointer is non-NULL.
- **GxEPD2 / SSD1680 SPI Writes Reach the Panel**: `SPIClass::beginTransaction` lazy init enables `USER_REG.USR_MOSI` (bit 27) when the sketch never calls `SPI.begin()` explicitly; combined with the GxEPD2 cmd/data thunks and the UC8151D panel model, an Arduino-ESP32 GxEPD2 sketch now paints the tri-color e-paper panel in sim.
- **`Print::print` / `Print::write` Dispatch**: Restored real virtual dispatch so `display.print("text")` flows `Print → Adafruit_GFX::write → drawChar → drawPixel`; only `HardwareSerial::write` and the `uart*` helpers stay stubbed.
- **Dead Inherent Watchpoint Removed**: `SystemBus::write_u32/write_u16` inherent watchpoint from #93 never fired (bus dispatch goes through trait impl) — code path removed.
- **`mkdocs.yml` Drift**: `repo_url` typo (`libwired-core` → `labwired-core`); nav entries pointing at nonexistent `SUPPORTED_DEVICES.md`, `verification_audit.md`, `development/git_flow.md` corrected or removed.
- **`SECURITY.md`**: Supported versions table updated to `0.15.x`; advisory URL corrected from `labwired` to `labwired-core`.
- **Example Lints**: Cleared `clippy::identity_op`, `needless_range_loop`, `doc_overindented_list_items`, and unused-variable warnings across sensor labs and firmware demos; gated `firmware-f407-demo` inline ARM asm behind `#[cfg(target_arch = "arm")]` so host clippy doesn't choke on it.

## [0.14.0] - 2026-05-12

### Added
- **ESP32-S3 / Xtensa LX7 Support**: Added the Xtensa LX7 CPU backend, ESP32-S3 boot path, GPIO, interrupt matrix, SYSTIMER, ROM thunk, flash XIP, USB serial/JTAG, and I2C/TMP102 support.
- **Hardware Oracle Harness**: Ported the hardware-oracle capture/replay harness to the core repo, including OpenOCD/GDB capture tooling and fixture-backed oracle tests.
- **Hardware-Validated STM32L476 Coverage**: Added the NUCLEO-L476RG board package, modern STM32L4 peripherals, CubeMX-style HAL firmware coverage, and hardware trace fixtures.
- **Hardware-Validated STM32F407 I2C Coverage**: Added STM32F407 board configs, firmware, oracle captures, survival traces, and I2C sensor coverage for AHT20/BMP280 flows.
- **Expanded Peripheral Models**: Added or extended STM32L4/L4-style peripherals including PWR, FLASH, RNG, CRC, timers, RTC, watchdogs, DAC, EXTI, DMA, SDMMC, FMC, TSC, COMP, bxCAN, SAI, USB OTG, and QSPI.
- **ISA and Snapshot Coverage**: Added ARM Thumb-2 instructions, RISC-V atomics, async IRQ fixes, snapshot schema validation, ESP32-C3 survival coverage, and an ISA coverage matrix.
- **Trace-Level Determinism Proof**: Extended `determinism.rs` to compare `trace.json` SHA-256 hashes across 5 runs; added as `determinism-proof` CI gate.
- **Deterministic Trace Serialization**: Switched `InstructionTrace.register_delta` from `HashMap` to `BTreeMap` for stable JSON key ordering.
- **Auto-Generated Compatibility Matrix**: `scripts/generate_compat_matrix.py` enumerates chip configs and smoke test coverage; output uploaded as CI artifact.
- **Conditional Breakpoints**: DAP breakpoints with `condition` and `hitCondition` expression evaluation (register comparisons, hex/decimal literals).
- **Data Breakpoints**: `supportsDataBreakpoints` DAP capability; triggers on memory writes to watched addresses via `MemoryTracker`.
- **Enhanced Evaluate Handler**: DAP `evaluate` supports `*(0xADDR)` memory dereference and `Rn +/- offset` register arithmetic.
- **Improved Disassembly**: Thumb-2 32-bit instruction decoding in DAP disassemble handler; `decode_thumb_32` re-exported from decoder module; source line correlation via DWARF symbols.

### Changed
- **Release Version**: Workspace version updated to `0.14.0` across workspace-managed crates.
- **Documentation Structure**: Consolidated architecture docs, removed stale root-level junk and orphan changelog files, corrected stale `core/...` subpath prefixes, and refreshed README positioning around hardware-validated parity.
- **Catalog Metadata**: Refreshed onboarding target pass-rate metadata and board coverage tables for modeled chips.
- **Build Profile**: Enabled thin LTO for release builds.

### Fixed
- **I2C Fidelity**: Closed STM32 I2C state-machine gaps exposed by F407 firmware and added runtime-attached AHT20/BMP280 component support.
- **Cortex-M Fidelity**: Fixed DBGMCU IDCODE behavior, vector-table handling, semihosting breakpoints, bit-band gating by architecture, and multiple Thumb-2 decode/execute gaps surfaced by hardware traces.
- **DAP Robustness**: Capped `readMemory` requests and made board I/O matching exhaustive.
- **CI and Fixture Stability**: Repaired workspace CI issues, RP2040 firmware configuration, nightly test failures, and firmware survival tests.

## [0.13.0] - 2026-03-20

### Added
- **Foundry Integration**: Core configs (`core/configs/`) now mounted into Foundry backend for dynamic catalog sync.
- **Catalog Support**: Board and peripheral YAML descriptors ingested into unified hardware catalog; validation URLs and onboarding manifests surfaced via API.

### Changed
- **Version Bump**: Workspace version updated to `0.13.0` across all crates.

## [0.12.1] - 2026-02-16

### Fixed
- **Workspace Validation**: Closed version drift between the workspace release and component manifests so release artifacts resolve to one patch line.
- **DAP Synchronization**: Aligned `labwired-dap` with the current core release and its release documentation.
- **Release Docs**: Corrected CI/test script references so release commands point at files that exist in this checkout.

## [0.12.0] - 2026-02-16

### Fixed
- **Critical Instruction Regression**: Fixed `io-smoke` failure by implementing proper **Thumb-2 `IT` (If-Then) block** support in the `CortexM` core.
- **Instruction Coverage**: Expanded modular decoder and executor for `MOVW`, `MOVT`, `LDR.W`, `STR.W`, and `UXTB.W`.
- **Structural Stability**: Refactored CPU `step` loop for improved variable scoping and exception handling consistency.

### Added
- **Documentation Overhaul**:
    - **New Site Structure**: Migrated to MkDocs with Material theme for a premium, searchable experience.
    - **Diataxis Framework**: Reorganized content into Tutorials, How-To, Reference, and Explanation.
    - **New Guides**: [`troubleshooting.md`](./docs/troubleshooting.md), [`cli_reference.md`](./docs/cli_reference.md), [`configuration_reference.md`](./docs/configuration_reference.md).
    - **Process Docs**: Added [`RELEASE_PROCESS.md`](./RELEASE_PROCESS.md) and [`board_onboarding_playbook.md`](./docs/board_onboarding_playbook.md).
- **Architecture Unification**: Native ingestion of **Strict IR** (JSON) in the simulation core.
    - Bridged `labwired-ir` with `labwired-config` via `From` traits.
    - Simulator can now load hardware models directly from SVD-derived JSON files.
- **Asset Foundry Hardening**:
    - Enhanced SVD transformation with flattened inheritance, register array unrolling, and cluster flattening.
    - Verified against STM32F4, RP2040, and nRF52.
- **Timing Hooks**: Declarative peripheral behavior for registers (SetBits, ClearBits, WriteValue) with periodic and event-based triggers.
- **Timeline View**: Professional visualization of instruction trace data in the VS Code extension.
- **Support Strategy**: Defined **Tier 1 Device Support** (STM32F4, RP2040, nRF52) in `../docs/SUPPORTED_DEVICES.md`.
- **Architecture Guide**: New comprehensive `core/docs/architecture_guide.md`.
- **SVD Ingestor**: New tool (`crates/svd-ingestor`) to generate `PeripheralDescriptor` YAMLs from SVD.
- **Strategic Horizon**: Long-term vision integrated into `../docs/plan.md`.

## [0.11.0] - 2026-02-08

### Added
- **Declarative Register Maps**:
    - **Modeling**: Enabled peripheral definition via YAML descriptors using `labwired-config`.
    - **Simulation**: Implemented `GenericPeripheral` in `labwired-core` supporting dynamic MMR modeling, bitwise masking, and reset state.
    - **Integration**: Added support for `type: "declarative"` in chip descriptors, allowing zero-code peripheral additions.
    - **Documentation**: New [Peripheral Development Guide](./docs/peripheral_development.md) for declarative IP cores.
- **ISA Extensions**:
    - **Misc Thumb-2**: Implemented `CLZ` (Count Leading Zeros), `RBIT` (Bit Reverse), `REV`, `REV16`, `REVSH` instructions.
    - **RISC-V Support**: Initial support for RV32I Base Integer Instruction Set with multi-arch GDB support.
- **Observability**:
    - **Interactive Snapshots**: Enhanced serialization for cross-architecture CPU states.

### Fixed
- **Instruction Set Coverage**:
    - **Thumb-2 Data Processing**: Fixed `thumb_expand_imm` logic for bitmask expansion (XYXY patterns).
    - **Decoder**: Resolved critical regression in **Thumb-2 `CLZ` decoding** (missing opcode range 0xFABx).
    - **Memory Access**: Standardized `F8xx` block handling for T3/T4 variants.
- **CLI Test Runner**:
    - Fixed stale snapshot type expectations in `interactive_snapshot` and `outputs` integration tests.
- **Peripherals**:
    - **UART**: Completed status register implementation with `TXE` and `TC` flags.

## [0.10.0] - 2026-02-06

### Added
- **Advanced ISA Support**:
    - **Bit Field Instructions**: Implemented `BFI`, `BFC`, `SBFX`, `UBFX` with full decoder/executor support.
    - **Misc Thumb-2 Instructions**: Added `CLZ`, `RBIT`, `REV`, `REV16` for professional firmware compatibility.
- **Peripheral Ecosystem**:
    - **ADC (Analog-to-Digital Converter)**: Modular implementation with conversion timing, interrupts, and EOC status flags.
    - **TMP102 Sensor Mock**: Concrete I2C temperature sensor peripheral for integration testing.
- **Observability & Debugging**:
    - **State Snapshots**: Full system state serialization to JSON for deterministic analysis.
    - **Modular Metrics**: Per-peripheral cycle accounting and real-time IPS reporting.
    - **GDB Remote Serial Protocol**: New `labwired-gdbstub` crate allowing connection from standard GDB clients.
    - **Interactive Debugging (DAP)**: `labwired-dap` server for VS Code integration with variable and register inspection.
- **Documentation**:
    - [Peripheral Development Guide](./docs/peripheral_development.md).
    - [Getting Started with Real Firmware](./docs/getting_started_firmware.md) onboarding guide.

## [0.9.0] - 2026-02-04

### Added
- **Testing Infrastructure**:
    - **Test Script Schema (YAML)**: Versioned schema for defining firmware tests with inputs (ELF/System), limits (steps/time), and assertions (UART contents, stop reasons).
    - **CI Regression Gates**: Enforced workspace-wide testing and linting in GitHub Actions.
    - **Pre-Release Verification**: Automated regression suite execution on release tags and PRs.
- **CI Automation**:
    - Composite GitHub Action wrapper: `.github/actions/labwired-test`.
    - CI-ready example scripts under `examples/ci/`.
- **Documentation**:
    - Updated `README.md` to reflect real-world division firmware behavior and IPS reporting.
    - Updated `plan.md` Iteration 10 with implementation details for modular observability.

### Fixed
- **CI Artifacts**: `labwired test --output-dir ...` now emits real `result.json` + `junit.xml` even on config/script errors (exit code `2`), with `status=error`, `stop_reason=config_error`, and a `message` field.

### Changed
- **CI Runner Artifacts**:
    - `result.json`: added `result_schema_version`, `limits`, and `stop_reason_details`.
    - `junit.xml`: emits one testcase per assertion to improve CI failure visibility.

## [0.8.0] - 2026-02-03

### Added
- **Observability**: Modular metrics and simulation instrumentation:
    - **SimulationObserver Trait**: Pluggable architecture for observing simulation events (reset, step, start/stop).
    - **PerformanceMetrics**: Thread-safe instruction and cycle tracking using atomic counters.
    - **Real-Time IPS**: CLI reports simulation speed (Instructions Per Second) and progress updates.
- **Modularity**: Decoupled introspection tools from the core execution engine, enabling zero-overhead simulation when observers are detached.
- **Tests**:
    - **test_metrics_collection**: Verified cycle accuracy for 16-bit and 32-bit (BL) instructions.

## [0.7.0] - 2026-02-03

### Added
- **ISA**: Advanced Thumb-2 instruction set extensions for HAL compatibility:
    - **MOV.W / MVN.W (T2/T3)**: 32-bit move/move-not with ARM-modified immediate expansion.
    - **SDIV / UDIV (T1)**: Signed and Unsigned 32-bit division instructions.
    - **thumb_expand_imm()**: Recursive immediate constant expansion for 32-bit instructions.
- **Core Peripherals**: STM32F1-compatible memory-mapped peripheral ecosystem:
    - **GPIO**: Mode config (CRL/CRH), Pin state tracking (IDR/ODR), and atomic bit manipulation (BSRR/BRR).
    - **RCC**: Reset & Clock Control enabling peripheral lifecycle management.
    - **Timers (TIM2/TIM3)**: 16-bit timers with prescaling and update interrupts.
    - **I2C**: Master mode support with status flags (SB, ADDR, TXE, etc.).
    - **SPI**: Master mode transfer simulation and status management.
- **CLI**: Advanced simulation and debugging features:
    - **Execution Tracing**: `--trace` flag for instruction-level logging with PC and opcode.
    - **Simulation Control**: `--max-steps` option to prevent infinite loops in firmware.
- **Diagnostics**: Detailed error hinting for unknown instructions (Thumb-2 vs Coprocessor vs SIMD).
- **Tests**: Comprehensive validation suite:
    - `test_mov_w_instruction` & `test_mvn_w_instruction`.
    - `test_division_instructions` for SDIV/UDIV.
    - `test_gpio_basic` for peripheral register and bit manipulation verification.
    - Total unit tests: **37**.

### Changed
- Unified 32-bit instruction reassembly logic for broader ISA support.
- Refactored `SystemBus` to pre-register core peripherals (GPIO, RCC, Timers) by default.

## [0.6.0] - 2026-02-03

### Added
- **ISA**: Real-world compatibility instruction set extensions:
    - **Block Memory Operations**: Implemented `LDM` and `STM` for efficient multi-register load/store.
    - **Halfword Access**: Added `LDRH` and `STRH` for 16-bit peripheral register access.
    - **Multiplication**: Implemented `MUL` instruction with N/Z flag updates.
- **System Peripherals**:
    - **NVIC** (Nested Vectored Interrupt Controller) at `0xE000E100`:
        - ISER/ICER registers for interrupt enable/disable
        - ISPR/ICPR registers for interrupt pending management
        - Atomic shared state architecture for thread-safe operation
    - **SCB** (System Control Block) at `0xE000ED00`:
        - VTOR (Vector Table Offset Register) support for runtime relocation
        - Shared atomic state between CPU and memory-mapped peripheral
- **Interrupt Architecture**:
    - Two-phase interrupt delivery (pend → signal) with NVIC filtering
    - External interrupts (IRQ ≥ 16) managed by NVIC ISER/ISPR
    - Core exceptions (< 16) bypass NVIC for architectural compliance
    - VTOR-based exception handler lookup in CPU
- **Bus**: Implemented `read_u16`/`write_u16` for halfword memory access
- **Tests**: Added 3 new system tests (`test_iteration_8_instructions`, `test_nvic_external_interrupt`, `test_vtor_relocation`)

### Fixed
- **Memory Map**: Corrected peripheral size allocations to prevent overlaps (SysTick: 0x10, NVIC: 0x400, SCB: 0x40)
- **CPU**: VTOR now preserved across reset for simulation flexibility

## [0.5.0] - 2026-02-03

### Added
- **ISA**: Advanced instruction support for complex C/C++ firmware initialization:
    - **Stack Manipulation**: Implemented `ADD SP, #imm` and `SUB SP, #imm` (Thumb-2 T1/T2).
    - **High Register Arithmetic**: Extended `ADD` to support high registers (R8-R15), essential for stack frame teardown.
    - **Interrupt Control**: Added `CPSIE` and `CPSID` for global interrupt enable/disable.
- **CPU**: Integrated `primask` register to track and manage global interrupt masking state.
- **Verification**: Expanded unit test suite and verified full `cortex-m-rt` boot flow compatibility.

### Fixed
- **Decoder**: Resolved opcode shadowing for `ADD` (High Register) instructions.
- **Firmware**: Updated UART1 addressing in firmware to align with STM32F103 standard descriptor.

## [0.4.0] - 2026-02-02

### Added
- **System**: Declarative hardware configuration via **System Descriptors**:
    - **Chip Descriptors**: Define SoC architecture (Flash/RAM mapping, Peripheral offsets).
    - **System Manifest**: Describe board-level wiring and external component stubs.
- **Peripherals**:
    - Full **SysTick** timer implementation (`0xE000_E010`).
    - **StubPeripheral** for functional sensor and device modeling.
- **Core**:
    - **Vector Table Boot**: Automatic loading of initial SP and PC from address `0x0`.
    - **Exception Lifecycle**: Architectural stacking and unstacking for hardware interrupts.
    - **Dynamic Bus**: Refactored `SystemBus` to support pluggable, manifest-defined components.
- **Crates**: New `labwired-config` crate for YAML-based hardware definitions.

### Changed
- CLI now supports `--system <path>` to load custom hardware configurations.
- Peripheral interaction unified under the `Peripheral` trait.

## [0.3.0] - 2026-02-02

### Added
- **ISA**: Completing critical instruction set gaps for professional firmware simulation:
    - **32-bit Support**: Implemented 32-bit instruction reassembly logic in CPU fetch loop.
    - **Advanced Data**: Added `MOVW` & `MOVT` for 32-bit immediate loading (enabling peripheral addressing).
    - **Control Flow**: Robust 24-bit Branch with Link (`BL`) reassembly and execution.
    - **Core Support**: Expanded `MOV` & `CMP` to support high registers (R8-R15).
    - **Byte Access**: Implemented `STRB` & `LDRB` for character and buffer handling.
- **Milestone**: Successfully achieved "Hello, LabWired!" simulation output via UART peripheral.

### Fixed
- **ISA**: Corrected `MOV` (High register) decoding logic.
- **Simulation**: Fixed incorrect immediate reassembly order for `MOVW/MOVT` instructions.

## [0.2.0] - 2026-02-02

### Added
- **ISA**: Expanded Instruction Set for robust firmware simulation:
    - Arithmetic: `ADD`, `SUB`, `CMP`, `MOV`, `MVN`.
    - Logic: `AND`, `ORR`, `EOR`.
    - Shifts: `LSL`, `LSR`, `ASR` (immediate).
    - Memory: `LDR` & `STR` (Immediate Offset), `LDR` (Literal), `LDR` & `STR` (SP-relative).
    - Stack & Control: `PUSH`, `POP`, `BL`, `BX`, and Conditional Branches (`Bcc`).
- **Peripherals**: UART stub implementation mapped to `0x4000_C000`.
- **Firmware**: Added `crates/firmware` demo project targeting `thumbv7m-none-eabi`.
- **Core**: Refactored `Machine` to be architecture-agnostic (Pluggable Core).

### Fixed
- **Build**: Resolved ELF load offset issue by correctly configuring workspace-level linker scripts (`link.x`).
- **ISA**: Fixed potential overflow in large immediate offsets for `LDR/STR` instructions.

### Changed
- `labwired-cli` now runs 20,000 steps by default to support firmware boot.
- Updated `docs/architecture.md` and `README.md` with new capabilities.

## [0.1.0] - 2026-02-02

### Added
- **Core**: Initial `Machine`, `Cpu`, `SystemBus` implementation.
- **Loader**: ELF binary parsing support via `goblin`.
- **Decoder**: Basic Thumb-2 decoder supporting `MOV`, `B`, and `NOP`.
- **Memory**: Linear memory model with Flash (0x0) and RAM (0x2...) mapping.
- **CLI**: `labwired-cli` runnable for loading and simulating firmware.
- **Tests**: Dockerized test infrastructure and unit test suite.
- **Docs**: Comprehensive Architecture and Implementation Plan.

### Infrastructure
- CI/CD pipelines via GitHub Actions.
- Dockerfile for portable testing.
