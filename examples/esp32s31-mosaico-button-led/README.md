# ESP-Mosaico v1.0 button and LED

Use the unmodified Espressif BSP `examples/button_led_test` app built for
ESP32-S31 with IDF v6.2-beta1 (6b6da3bcfd2) and the rev0 ROM from
Espressif's esp-rom-elfs 20260528 release. Keep the matching
`button_led_test.bin` and `partition-table.bin` beside the app ELF. No
vendor binaries are redistributed.

From the repository root, set `LABWIRED_ESP32S31_ROM` to the ROM ELF and
`LABWIRED_MOSAICO_ELF` to the app ELF, then run

```sh
labwired test --script examples/esp32s31-mosaico-button-led/test.yaml --firmware "$LABWIRED_MOSAICO_ELF"
cargo test -p labwired-core --test esp32s31_mosaico -- --nocapture
```

| Input | SHA-256 |
| --- | --- |
| App ELF | `382158d76017438d606a658b8658593690d7d05ebfeca4fc9de239178bc869b5` |
| Corresponding app BIN | `4e946f72046b93e74678b7688571e20611cfe7bb2d9552a9a33a1d1ce9e20fb9` |
| Partition table | `7f00b6c042a89b15b0cac534f82ed988caf29278ff5700b0c511eb1b5bb7c820` |
| ROM ELF | `a52ad7513deb656a910a5740125f1cce2c7941f11ce57213b7b43aea93d5ab87` |

## Oracle

The BSP reads BLK3 USER_DATA as a little-endian version. With 00 01,
the active-low status LED is on GPIO3. The released button holds GPIO7
high. A press drives it low. The BSP calls `gpio_set_intr_type` with
a low-level trigger (0x4000ddba). This wakes the power-saving button
driver, which samples every 5 ms. The stimulus holds for 50 ms at 320 MHz.

In the app ELF, `button_event_cb` sets the corresponding bit in
`s_pressed_buttons` on press (0x4000cba8) and clears it on release
(0x4000cb86). Both paths call `update_led` (0x4000ca64), which passes
`s_pressed_buttons != 0` to `bsp_led_set`. One isolated press and release
therefore requires **two** transitions, falling then rising. The Rust test
arms its observation after startup to exclude the initial LED-off write.
The CLI counts from reset, so its threshold is three including that initial
transition.

The blank and unsupported versions should leave button handling available.
At 0x4000cc0c, `app_main` branches on `bsp_led_init()` returning
`ESP_ERR_NOT_SUPPORTED` (0x106) and logs `Status LED unavailable`.

## Model limits

Hart 0 starts at the ELF entry with flat XIP. Hart 1 starts in the real
ROM when released. The fast boot skips the second-stage bootloader. IDF
checks the image header just before the ELF app descriptor and looks up
the running partition via the SPI0 MMU. The loader reads that header and
the segment offsets from the BIN, uses the factory entry in the partition
table (default offset 0x8000), and supports 64 KiB flash pages. In-memory
builders take the corresponding `app_bin` and `partition_table` blobs.
Cache operations complete immediately. Clock calibration uses nominal rates.
PMP, PMA and access controls store configuration without enforcing it.
S31 has no DIS_APP_CPU field in the IDF eFuse table. This build's
`esp_chip_info` reports two cores. Only low GPIO pins and direct GPIO
routing are in scope. Watchdogs and IO_MUX are register storage.
No PIE execution, radio, or hardware validation.

## Local controls

The Rust tests start a fresh machine per row and arm capture at cycle
55,000,000. GPIO7 is released at 71,000,000 and capture ends at 87,000,000.
Both unsupported cases still emit the AI press and release events.

| BLK3 prefix | Stimulus | GPIO3 edges after startup | Oracle |
| --- | --- | ---: | --- |
| 00 01 | Press and release | 2 | Pass |
| 00 03 | Press and release | 0 | Fail |
| 00 01 | None | 0 | Fail |
| 00 00 | Press and release | 0 | Fail |
