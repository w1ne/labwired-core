// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The ESP32-S3 chip YAML spells MCPWM as `mcpwm`; it must construct the same
//! register model as the S3-specific name used by the Xtensa system builder.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::peripherals::esp32s3::mcpwm::Esp32s3Mcpwm;
use labwired_core::Bus;
use std::path::PathBuf;

const MCPWM0: u64 = 0x6001_E000;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn esp32s3_mcpwm_type_in_chip_yaml_builds_the_register_model() {
    let root = repo_root();
    let chip = ChipDescriptor::from_file(root.join("configs/chips/esp32s3.yaml"))
        .expect("load ESP32-S3 chip descriptor");
    let manifest =
        SystemManifest::from_file(root.join("configs/systems/esp32s3-devkitc-1-v11.yaml"))
            .expect("load ESP32-S3 DevKitC-1 board profile");

    let mut bus = SystemBus::from_config(&chip, &manifest)
        .expect("assemble the DevKitC-1 from its chip and system descriptors");
    let index = bus
        .find_peripheral_index_by_name("mcpwm0")
        .expect("chip descriptor declares MCPWM0");
    let model = bus.peripherals[index]
        .dev
        .as_any()
        .and_then(|any| any.downcast_ref::<Esp32s3Mcpwm>());
    assert!(model.is_some(), "mcpwm0 must not be a zero-answering stub");

    // Configure timer 0 and compare A through the S3's documented MCPWM0
    // window. A stub ignores these writes and continues to answer zero.
    bus.write_u32(MCPWM0, 159)
        .expect("set MCPWM clock prescaler");
    bus.write_u32(MCPWM0 + 0x04, 19_999 << 8)
        .expect("set timer-0 period");
    bus.write_u32(MCPWM0 + 0x08, 1 | (2 << 3))
        .expect("start timer 0 in up-count mode");
    bus.write_u32(MCPWM0 + 0x38, 0)
        .expect("connect operator 0 to timer 0");
    bus.write_u32(MCPWM0 + 0x40, 1_500)
        .expect("commit operator-0 compare A");

    assert_eq!(bus.read_u32(MCPWM0).expect("read clock prescaler"), 159);
    assert_eq!(bus.read_u32(MCPWM0 + 0x40).expect("read compare A"), 1_500);
}
