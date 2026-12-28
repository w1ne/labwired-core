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
fn sai1_receive_request_moves_audio_into_ram_through_edma() {
    use labwired_core::peripherals::imxrt::sai::{ImxrtSai, DEFAULT_MCLK_HZ};

    let mut bus = teensy41_bus();
    const SAI: u64 = 0x4038_4000;
    const DMA: u64 = 0x400E_8000;
    const CHCFG3: u64 = 0x400E_C00C;
    const TCD3: u64 = DMA + 0x1000 + 32 * 3;
    const RAM: u64 = 0x2000_0100;

    // One 16-bit DMA access to the high half of the 32-bit receive slot,
    // just as Teensyduino AudioInputI2S moves samples.
    bus.write_u16(RAM, 0xCAFE).unwrap();
    bus.write_u32(TCD3, (SAI + 0xA2) as u32).unwrap();
    bus.write_u32(TCD3 + 4, 0x0101_0000).unwrap();
    bus.write_u32(TCD3 + 8, 2).unwrap();
    bus.write_u32(TCD3 + 0x10, RAM as u32).unwrap();
    bus.write_u32(TCD3 + 0x14, 0x0001_0002).unwrap();
    bus.write_u32(TCD3 + 0x1C, 0x0001_0008).unwrap(); // BITER=1, DREQ
    bus.write_u8(DMA + 0x1B, 3).unwrap(); // SERQ

    let idx = bus.find_peripheral_index_by_name("sai1").unwrap();
    bus.peripherals[idx]
        .dev
        .as_any_mut()
        .unwrap()
        .downcast_mut::<ImxrtSai>()
        .unwrap()
        .push_rx_words(0, &[0x1234_0000, 0]);

    // Two 32-bit slots, one receive data line, internal bit clock, watermark 0.
    bus.write_u32(SAI + 0x8C, 0).unwrap();
    bus.write_u32(SAI + 0x90, (1 << 24) | 1).unwrap();
    bus.write_u32(SAI + 0x94, 1 << 16).unwrap();
    bus.write_u32(SAI + 0x98, 1 << 16).unwrap();
    bus.write_u32(SAI + 0x9C, (31 << 24) | (31 << 16)).unwrap();
    bus.write_u32(SAI + 0x88, (1 << 31) | 1).unwrap();

    // PJRC imxrt.h: source 20 is SAI1 TX; 19 is SAI1 RX. The TX
    // request is disabled, so the wrong route must leave RAM untouched.
    bus.write_u32(CHCFG3, (1 << 31) | 20).unwrap();
    bus.advance_cycle(64 * 600_000_000 / (DEFAULT_MCLK_HZ / 4));
    bus.tick_peripherals();
    assert_eq!(bus.read_u16(RAM).unwrap(), 0xCAFE);

    bus.write_u32(CHCFG3, (1 << 31) | 19).unwrap();
    bus.advance_cycle(1);
    bus.tick_peripherals();
    assert_eq!(bus.read_u16(RAM).unwrap(), 0x1234);
    assert_eq!(bus.read_u32(DMA + 0x0C).unwrap() & (1 << 3), 0);
}

#[test]
fn sai1_receiver_registers_answer() {
    let mut bus = teensy41_bus();
    // RCR2 (0x90): BCD | DIV = 1, read back as written.
    bus.write_u32(0x4038_4090, (1 << 24) | 1).unwrap();
    assert_eq!(bus.read_u32(0x4038_4090).unwrap(), (1 << 24) | 1);
}
