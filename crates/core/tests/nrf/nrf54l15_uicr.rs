// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! nRF54L15 blank UICR reads as erased data, not a zero-filled stub.
//!
//! Source: Nordic `nrf54l15.svd` (vendored at
//! `tests/fixtures/real_world/nrf54l15.svd`), `GLOBAL_UICR_S` at 0x00FFD000.
//! Its 417 expanded 32-bit register words have reset value 0xFFFFFFFF. This
//! test reads every word in the generated SVD descriptor. The separate
//! `svd_conformance` gate checks that descriptor against the vendor SVD.

use labwired_config::{ChipDescriptor, PeripheralDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::Bus;

const UICR: u64 = 0x00FF_D000;
const ERASED: u32 = u32::MAX;

fn root(rel: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn nrf54l15_bus() -> SystemBus {
    let path = root("configs/chips/nrf54l15.yaml");
    let chip = ChipDescriptor::from_file(&path).expect("load nrf54l15 chip");
    let manifest = SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "nrf54l15-uicr".to_string(),
        chip: path.to_string_lossy().to_string(),
        cpu_hz: None,
        external_devices: vec![],
        board_io: vec![],
        debug_uart: None,
        wifi_ap: None,
        peripherals: vec![],
        memory_overrides: Default::default(),
    };
    SystemBus::from_config(&chip, &manifest).expect("assemble nrf54l15 bus")
}

#[test]
fn every_uicr_register_reads_its_svd_erased_reset_value() {
    let svd = std::fs::read_to_string(root("tests/fixtures/real_world/nrf54l15.svd"))
        .expect("read nrf54l15.svd");
    assert!(
        svd.contains("<name>GLOBAL_UICR_S</name>")
            && svd.contains("<baseAddress>0x00FFD000</baseAddress>")
            && svd.contains("<resetValue>0xFFFFFFFF</resetValue>"),
        "vendor SVD UICR identity or erased reset value changed"
    );

    let descriptor =
        PeripheralDescriptor::from_file(root("configs/peripherals/nrf54l15/global_uicr_s.yaml"))
            .expect("load generated UICR descriptor");
    assert_eq!(descriptor.peripheral, "GLOBAL_UICR_S");
    assert_eq!(
        descriptor.registers.len(),
        417,
        "expanded SVD register count"
    );

    let bus = nrf54l15_bus();
    for register in &descriptor.registers {
        assert_eq!(register.size, 32, "{} width", register.id);
        assert_eq!(register.reset_value, ERASED, "{} SVD reset", register.id);
        assert_eq!(
            bus.read_u32(UICR + register.address_offset)
                .unwrap_or_else(|err| panic!("{} read failed: {err}", register.id)),
            ERASED,
            "{} should read erased",
            register.id
        );
    }
}
