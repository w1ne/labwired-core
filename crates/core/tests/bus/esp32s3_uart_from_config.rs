// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The ESP32-S3 chip YAMLs must declare UART0 as the **Espressif UART IP**
//! (`esp32s3_uart`), not the vendor-neutral `uart` type.
//!
//! # The gap this closes
//!
//! The four S3 descriptors (`esp32s3`, `esp32s3-zero`, `esp32s3-feather-4m`,
//! `esp32s3-devkitc-1-n16r8-adc`) declared `uart0` as `type: "uart"`. In
//! `SystemBus::from_config` that resolves to the STM32 register map, on which
//! offset `0x14` is CR3 (reset 0) rather than the S3's `UART_CLKDIV` (reset
//! 694), STATUS (`0x1C`) is not the live FIFO occupancy, and
//! `wire_esp32s3_uart_pads` finds no `EspUart` to publish a TX wire for.
//!
//! The real S3 boot path registers `esp32s3_uart` programmatically
//! (`configure_xtensa_esp32s3`), so those labs worked while every
//! `from_config` consumer silently got the wrong register file. This test
//! builds each descriptor through the config path and reads the S3 map back.
//!
//! The negative control is the old descriptor: with `type: "uart"` the CLKDIV
//! read below is 0 and no TX wire is published.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::Bus;
use std::path::PathBuf;

const UART0_BASE: u64 = 0x6000_0000;

/// S3 UART register offsets (ESP32-S3 TRM, UART chapter).
const OFF_FIFO: u64 = 0x00;
const OFF_CLKDIV: u64 = 0x14;
const OFF_STATUS: u64 = 0x1C;

/// Reset `UART_CLKDIV`: 115200 baud from the 80 MHz APB source.
const RESET_CLKDIV: u32 = 694;
/// STATUS.TXFIFO_CNT[25:16] — live TX FIFO occupancy.
const TXFIFO_CNT_SHIFT: u32 = 16;
const TXFIFO_CNT_MASK: u32 = 0x3FF;

fn manifest() -> SystemManifest {
    SystemManifest {
        schema_version: "1.0".to_string(),
        name: "s3-uart-from-config".to_string(),
        chip: "unused".to_string(),
        cpu_hz: None,
        memory_overrides: Default::default(),
        parts: Vec::new(),
        external_devices: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        board_io: Vec::new(),
        debug_uart: None,
        wifi_ap: None,
        peripherals: Vec::new(),
        max_peripheral_tick_interval: None,
        walk_deleted: Some(false),
    }
}

fn chip(name: &str) -> ChipDescriptor {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(format!("configs/chips/{name}.yaml"));
    ChipDescriptor::from_file(path).unwrap_or_else(|err| panic!("load {name}.yaml: {err:#}"))
}

/// Build one S3 descriptor through `from_config` and prove UART0 is the S3
/// engine: the reset divisor reads back, a pushed byte shows in the live TX
/// FIFO count, and the controller publishes its matrix TX wire.
fn uart0_is_the_s3_engine(chip_name: &str) {
    let chip = chip(chip_name);
    let mut bus = SystemBus::from_config(&chip, &manifest())
        .unwrap_or_else(|err| panic!("{chip_name}: from_config: {err:#}"));

    assert_eq!(
        bus.read_u32(UART0_BASE + OFF_CLKDIV).unwrap(),
        RESET_CLKDIV,
        "{chip_name}: {UART0_BASE:#x}+{OFF_CLKDIV:#x} must be the S3 UART_CLKDIV, \
         not the STM32 CR3 (reset 0)"
    );

    bus.write_u32(UART0_BASE + OFF_FIFO, u32::from(b'L'))
        .unwrap();
    let status = bus.read_u32(UART0_BASE + OFF_STATUS).unwrap();
    assert_eq!(
        (status >> TXFIFO_CNT_SHIFT) & TXFIFO_CNT_MASK,
        1,
        "{chip_name}: a byte pushed to the UART0 FIFO must show as live \
         TXFIFO_CNT (STATUS {status:#010x}); the STM32 map has no such count"
    );

    let idx = bus
        .find_peripheral_index_by_name("uart0")
        .unwrap_or_else(|| panic!("{chip_name}: from_config built no `uart0`"));
    let dev = &bus.peripherals[idx].dev;
    assert!(
        dev.line_names().contains(&"TX"),
        "{chip_name}: uart0 must publish a TX line, got {:?}",
        dev.line_names()
    );
    assert!(
        dev.wire_lines().is_some(),
        "{chip_name}: uart0 must publish a TX wire cell (wire_esp32s3_uart_pads found no EspUart)"
    );
}

#[test]
fn esp32s3_yaml_declares_uart0_as_the_s3_engine() {
    uart0_is_the_s3_engine("esp32s3");
}

#[test]
fn esp32s3_zero_yaml_declares_uart0_as_the_s3_engine() {
    uart0_is_the_s3_engine("esp32s3-zero");
}

#[test]
fn esp32s3_feather_yaml_declares_uart0_as_the_s3_engine() {
    uart0_is_the_s3_engine("esp32s3-feather-4m");
}

#[test]
fn esp32s3_devkitc_adc_profile_declares_uart0_as_the_s3_engine() {
    uart0_is_the_s3_engine("esp32s3-devkitc-1-n16r8-adc");
}
