# HeyPCB INVADER portable Flex run

This fixture uses the existing generic Flex runtime for the imported
HeyPCB/led-art INVADER board:

- Source: HeyPCB/led-art at commit
  b0830dcfa3f71c409e9784fa784b9c6864a6ff12,
  boards/arcade-invader, CERN-OHL-S-2.0.
- The existing generic `labwired_list` and `labwired_describe` calls identify
  the CH32V003F4P6 catalog target, but report it non-runnable with no hosted
  toolchain. The generic schematic and PCB imports each map 54 references and
  return `twin_ready`; the source path is U1.PC6 → R3.1 → R3.2 → D1.DIN.
  `mcp-import.json` records the selected mapping, pinned source URLs and
  importer geometry summary. Its `twin_buildable` value describes the import
  projection and is not an original-firmware run. `labwired_part` returned
  `NOT_FOUND` for exact MPN XL-2020RGBC-2812B; mapping D1 to the generic
  `neopixel` model does not supply manufacturer-specific facts.
- Flex handoff: the named led_data port and the generic neopixel sink use the
  imported U1.PC6 endpoint. The portable model treats the source resistor R3
  (value `33` in the imported schematic) as transparent to Boolean edges. The
  Library lane owns discovery, import and browser launch; this fixture owns
  only the portable run contract and evidence.

The board source has no firmware and says it has not been fabricated,
assembled or powered. firmware.rs is newly authored portable WebAssembly
behavior. It sends one 21-pixel GRB frame: pixel 0 is 20 10 08, pixel 1 is
01 02 03, and the remaining pixels are dark. It names a port id only; no MCU
registers or target-specific code run. The imported CH32V003F4P6 description
reports `runnable=false` and no toolchain, so the import receipt does not
imply target firmware execution.

## Generic discovery and import handoff

The receipt comes from these existing, read-only generic calls:

```text
labwired_list({kind: "mcu", filter: "ch32v003"})
labwired_describe({id: "ch32v003f4p6"})
labwired_import({source_kind: "kicad_sch", source_url: "https://raw.githubusercontent.com/HeyPCB/led-art/b0830dcfa3f71c409e9784fa784b9c6864a6ff12/boards/arcade-invader/kicad/art_arcade_invader.kicad_sch", board_hint: "ch32v003f4p6"})
labwired_import({source_kind: "kicad_pcb", source_url: "https://raw.githubusercontent.com/HeyPCB/led-art/b0830dcfa3f71c409e9784fa784b9c6864a6ff12/boards/arcade-invader/kicad/art_arcade_invader.kicad_pcb", board_hint: "ch32v003f4p6"})
```

The CLI and Chromium tests bind the Flex port, decoded strip, and trace channel
to the imported path receipt. This does not test a Library tile click or claim
that the generic importer creates a saved LabWired project; the Library lane
owns discovery, import, and browser launch.

test-positive.yaml requires the imported PC6 net to decode all 21 pixels and
both lit pixels. test-negative.yaml sends an all-dark frame on the same
imported PC6 net and requires 21 decoded pixels with none lit. Both scripts
assert the 1008 nanosecond-timestamped data edges. The runtime report pins the
manifest and firmware bytes and keeps portable firmware scope explicit.

The reusable WS2812 decoder observes the digital data waveform. This
functional slice does not calculate LED current, rail behavior, optical
brightness, manufacturer-specific LED timing or tolerance, USB-C behavior,
MCU instruction or peripheral fidelity, or full board coverage. It makes no
chip-parity or physical-board claim. The board has no analog sensor or analog
output in this workload.

## Rebuild and run

    sh crates/wasm/tests/fixtures/flex-heypcb-led-art-arcade-invader/build.sh
    cargo test -p labwired-cli --test flex_test_runner flex_heypcb_led_art_invader

Run the browser Flex harness against the same fixture with
scripts/test_browser_flex.mjs when its Playwright module is available. The
fixture's `native.json` and `browser.json` retain the native CLI reference and
the exact Chromium result at `browser.json`'s `core_commit`. `checks.mjs` runs
both scripts through the compiled `WasmFlexTestRun` API and checks the
report, pixel state, named port, and digital trace in Node or Chromium:

    node scripts/test_browser_flex.mjs \
      --fixture crates/wasm/tests/fixtures/flex-heypcb-led-art-arcade-invader \
      --check runLedArtChecks

For Chromium, build with `wasm-pack build crates/wasm --target web --dev
--out-dir pkg-flex-web` and set `LABWIRED_PLAYWRIGHT_MODULE` as described in
the script header.
