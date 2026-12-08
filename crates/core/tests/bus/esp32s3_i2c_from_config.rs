// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The ESP32-S3 chip YAML must declare the S3 **command-list** I²C controller
//! for both `I2C_EXT0` (I2C0) and `I2C_EXT1` (I2C1), at the addresses the
//! programmatic `ESP32S3_PERIPHERALS` table uses.
//!
//! # The gap this closes
//!
//! `esp32s3.yaml`, `esp32s3-feather-4m.yaml` and `esp32s3-zero.yaml` declared
//! only `i2c0`, and declared it as the generic STM32-layout `i2c` type. Every
//! `SystemBus::from_config` consumer therefore built the wrong register file
//! for I2C0 and had no I2C1 at all — a board that attaches a device to the
//! STEMMA QT port (`connection: i2c1`, e.g. the Adafruit QT Py ESP32-S3)
//! failed the build with `no peripheral 'i2c1'`.
//!
//! The three descriptors now name `esp32s3_i2c` at `0x6001_3000` /
//! `0x6002_7000` with interrupt sources 42 / 43, matching
//! `ESP32S3_PERIPHERALS`. This test loads each descriptor, builds the bus
//! through the same config path a system manifest takes, and reads a real
//! BME280 chip id over I2C1. A zero-answering stub or the STM32-layout
//! register file cannot return `0x60`.

use labwired_config::{ChipDescriptor, ExternalDevice, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::Bus;
use std::path::PathBuf;

const I2C0_BASE: u64 = 0x6001_3000;
const I2C1_BASE: u64 = 0x6002_7000;

/// S3 I²C register offsets (`soc/i2c_reg.h`), the same ones the model test and
/// the esp-hal waveform gate drive.
const REG_SCL_LOW_PERIOD: u64 = 0x00;
const REG_CTR: u64 = 0x04;
const REG_DATA: u64 = 0x1C;
const REG_INT_RAW: u64 = 0x20;
const REG_SCL_HIGH_PERIOD: u64 = 0x38;
const REG_CMD0: u64 = 0x58;

const CTR_TRANS_START: u32 = 1 << 5;
const INT_TRANS_COMPLETE: u32 = 1 << 7;

/// S3 command-list opcodes (TRM § 29.5).
const CMD_RSTART: u32 = 6;
const CMD_WRITE: u32 = 1;
const CMD_READ: u32 = 3;
const CMD_STOP: u32 = 2;

const BME280_ADDR: u8 = 0x77;
const BME280_CHIP_ID_REG: u8 = 0xD0;
const BME280_CHIP_ID: u8 = 0x60;

fn cmd(op: u32, byte_num: u32) -> u32 {
    (op << 11) | byte_num
}

/// A manifest carrying one BME280 on `connection`, so the bus is assembled
/// exactly as a board profile assembles it (no hand-pushed peripherals).
fn manifest_with_bme280_on(connection: &str) -> SystemManifest {
    SystemManifest {
        schema_version: "1.0".to_string(),
        name: format!("s3-i2c-from-config-{connection}"),
        chip: "unused".to_string(),
        cpu_hz: None,
        memory_overrides: Default::default(),
        parts: Vec::new(),
        external_devices: vec![ExternalDevice {
            id: "bme280".to_string(),
            r#type: "bme280".to_string(),
            connection: connection.to_string(),
            channel: None,
            route: Default::default(),
            config: [(
                "i2c_address".to_string(),
                serde_yaml::Value::Number(BME280_ADDR.into()),
            )]
            .into_iter()
            .collect(),
        }],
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

/// Read one BME280 register over the S3 command-list engine, exactly as
/// esp-hal drives it: RSTART, WRITE (addr+W, pointer), RSTART, WRITE (addr+R),
/// READ 1, STOP. Returns `None` when the controller reported no transfer
/// complete bit.
fn read_mmio8(bus: &mut SystemBus, base: u64, slave: u8, reg: u8) -> Option<u8> {
    bus.write_u32(base + REG_SCL_LOW_PERIOD, 400).unwrap();
    bus.write_u32(base + REG_SCL_HIGH_PERIOD, 400).unwrap();

    bus.write_u32(base + REG_DATA, u32::from(slave << 1))
        .unwrap();
    bus.write_u32(base + REG_DATA, u32::from(reg)).unwrap();
    bus.write_u32(base + REG_DATA, u32::from((slave << 1) | 1))
        .unwrap();

    bus.write_u32(base + REG_CMD0, cmd(CMD_RSTART, 0)).unwrap();
    bus.write_u32(base + REG_CMD0 + 4, cmd(CMD_WRITE, 2))
        .unwrap();
    bus.write_u32(base + REG_CMD0 + 8, cmd(CMD_RSTART, 0))
        .unwrap();
    bus.write_u32(base + REG_CMD0 + 12, cmd(CMD_WRITE, 1))
        .unwrap();
    bus.write_u32(base + REG_CMD0 + 16, cmd(CMD_READ, 1))
        .unwrap();
    bus.write_u32(base + REG_CMD0 + 20, cmd(CMD_STOP, 0))
        .unwrap();

    bus.write_u32(base + REG_CTR, CTR_TRANS_START).unwrap();

    let raw = bus.read_u32(base + REG_INT_RAW).unwrap();
    if raw & INT_TRANS_COMPLETE == 0 {
        return None;
    }
    Some(bus.read_u32(base + REG_DATA).unwrap() as u8)
}

/// Every descriptor that declares the S3 die must carry both EXT lines.
fn both_ext_lines_are_the_s3_controller(chip_name: &str) {
    let chip = chip(chip_name);

    // The register windows exist at the documented addresses: a stub answers
    // zeros, so a round-tripped period is the proof the model is there.
    let mut bus = SystemBus::from_config(&chip, &manifest_with_bme280_on("i2c1"))
        .unwrap_or_else(|err| panic!("{chip_name}: from_config with a device on i2c1: {err:#}"));
    for (name, base) in [("i2c0", I2C0_BASE), ("i2c1", I2C1_BASE)] {
        bus.write_u32(base + REG_SCL_LOW_PERIOD, 400).unwrap();
        bus.write_u32(base + REG_SCL_HIGH_PERIOD, 400).unwrap();
        assert_eq!(
            bus.read_u32(base + REG_SCL_LOW_PERIOD).unwrap(),
            400,
            "{chip_name}: {name} at {base:#x} is not the S3 command-list controller"
        );
        assert_eq!(
            bus.read_u32(base + REG_SCL_HIGH_PERIOD).unwrap(),
            400,
            "{chip_name}: {name} at {base:#x} is not the S3 command-list controller"
        );
    }

    // The device the manifest placed on I2C1 answers a real register read.
    assert_eq!(
        read_mmio8(&mut bus, I2C1_BASE, BME280_ADDR, BME280_CHIP_ID_REG),
        Some(BME280_CHIP_ID),
        "{chip_name}: BME280 on i2c1 must return its chip id through the S3 engine"
    );
}

#[test]
fn esp32s3_yaml_declares_both_ext_lines_as_the_s3_controller() {
    both_ext_lines_are_the_s3_controller("esp32s3");
}

#[test]
fn esp32s3_zero_yaml_declares_both_ext_lines_as_the_s3_controller() {
    both_ext_lines_are_the_s3_controller("esp32s3-zero");
}

#[test]
fn esp32s3_feather_yaml_declares_both_ext_lines_as_the_s3_controller() {
    both_ext_lines_are_the_s3_controller("esp32s3-feather-4m");
}

/// The negative control the old descriptor produced: a device on a controller
/// the chip never declared is a build error, not a silently empty bus.
#[test]
fn a_device_on_an_undeclared_controller_is_a_build_error() {
    let chip = chip("esp32s3");
    let err = match SystemBus::from_config(&chip, &manifest_with_bme280_on("i2c9")) {
        Ok(_) => panic!("i2c9 is not declared by esp32s3.yaml; the build must fail"),
        Err(err) => err,
    };
    let text = format!("{err:#}");
    assert!(
        text.contains("i2c9"),
        "the error must name the missing controller, got: {text}"
    );
}
