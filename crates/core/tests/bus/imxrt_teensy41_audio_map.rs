//! The Teensy 4.1 descriptor maps the i.MX RT eDMA, its DMAMUX and SAI1-3
//! (Teensyduino's Audio library runs AudioInputI2S / AudioOutputI2S on SAI1
//! through eDMA). Before, these addresses were unmapped and the first eDMA
//! write faulted. This checks the map and that each block answers; the
//! models' behaviour is unit-tested in `peripherals::imxrt::{edma, sai}`.

use labwired_core::bus::SystemBus;
use labwired_core::Bus;

fn teensy41_bus() -> SystemBus {
    let chip_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/chips/mimxrt1062-teensy41.yaml"
    );
    let chip = labwired_config::ChipDescriptor::from_file(chip_path).unwrap();
    // The chip path resolves the descriptor's relative `config.path` (DMAMUX).
    let manifest: labwired_config::SystemManifest = serde_yaml::from_str(&format!(
        "name: teensy41-audio-map\nchip: \"{chip_path}\"\n"
    ))
    .unwrap();
    SystemBus::from_config(&chip, &manifest).unwrap()
}

#[test]
fn edma_dmamux_and_sai_blocks_are_mapped() {
    let bus = teensy41_bus();
    for (name, base) in [
        ("edma", 0x400E_8000u64),
        ("dmamux", 0x400E_C000),
        ("sai1", 0x4038_4000),
        ("sai2", 0x4038_8000),
        ("sai3", 0x4038_C000),
    ] {
        let idx = bus
            .find_peripheral_index_by_name(name)
            .unwrap_or_else(|| panic!("{name} is not mapped"));
        assert_eq!(bus.peripherals[idx].base, base, "{name} base");
    }
}

#[test]
fn dmamux_channel_configuration_is_stored_for_the_edma() {
    let mut bus = teensy41_bus();
    // CHCFG3 = ENBL | source 20 (SAI1 RX): what AudioInputI2S programs.
    let chcfg3 = 0x400E_C000 + 4 * 3;
    bus.write_u32(chcfg3, (1 << 31) | 20).unwrap();
    assert_eq!(bus.read_u32(chcfg3).unwrap(), (1 << 31) | 20);
    // eDMA ERQ via SERQ (byte command at 0x1B): channel 3 enabled.
    bus.write_u8(0x400E_801B, 3).unwrap();
    assert_eq!(bus.read_u32(0x400E_800C).unwrap() & (1 << 3), 1 << 3);
}

#[test]
fn sai1_receiver_registers_answer() {
    let mut bus = teensy41_bus();
    // RCR2 (0x90): BCD | DIV = 1, read back as written.
    bus.write_u32(0x4038_4090, (1 << 24) | 1).unwrap();
    assert_eq!(bus.read_u32(0x4038_4090).unwrap(), (1 << 24) | 1);
}
