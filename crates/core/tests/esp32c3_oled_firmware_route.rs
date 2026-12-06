// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Real OLED firmware, standard ROM-boot builder and physical route controls.
//! This checks digital routing, not analog pull-ups or hardware timing.

#![cfg(feature = "event-scheduler")]

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::boot::esp32c3_rom::{
    build_rom_boot_machine, c3_rom_data_init_writes, inject_rom_regions, RomBootOpts,
};
use labwired_core::boot::esp32s3_rom::RomImages;
use labwired_core::bus::SystemBus;
use labwired_core::cpu::RiscV;
use labwired_core::peripherals::components::GenericDisplay;
use labwired_core::peripherals::esp32c3::i2c::{Esp32c3I2c, INT_NACK};
use labwired_core::{Bus, DebugControl, Machine};
use std::path::PathBuf;

fn build(miswired: bool) -> Machine<RiscV> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32c3.yaml")).unwrap();
    let mut manifest =
        SystemManifest::from_file(root.join("../../configs/systems/esp32c3-oled-demo.yaml"))
            .unwrap();
    if miswired {
        manifest.external_devices[0]
            .route
            .insert("sda".into(), "GPIO6".into());
    }
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let irom = std::fs::read(root.join("roms/esp32c3/esp32c3_rom.bin")).unwrap();
    let drom = std::fs::read(root.join("roms/esp32c3/esp32c3_drom.bin")).unwrap();
    let flash =
        std::fs::read(root.join("../wasm/tests/fixtures/esp32c3-oled-demo-flash.bin")).unwrap();
    assert!(inject_rom_regions(
        &mut bus,
        &RomImages {
            irom: irom.clone(),
            drom
        }
    ));
    for (dst, bytes) in c3_rom_data_init_writes(&irom) {
        for (i, b) in bytes.iter().enumerate() {
            bus.write_u8(dst as u64 + i as u64, *b).unwrap();
        }
    }
    build_rom_boot_machine(bus, flash, RomBootOpts::default(), |cpu| cpu)
}

fn lit_pixels(machine: &Machine<RiscV>) -> usize {
    let idx = machine.bus.find_peripheral_index_by_name("i2c0").unwrap();
    let i2c = machine.bus.peripherals[idx]
        .dev
        .as_any()
        .unwrap()
        .downcast_ref::<Esp32c3I2c>()
        .unwrap();
    let display = i2c
        .attached_slaves()
        .iter()
        .filter(|d| d.address() == 0x3c)
        .find_map(|d| d.as_any().and_then(|a| a.downcast_ref::<GenericDisplay>()))
        .expect("OLED attached");
    display
        .framebuffer()
        .iter()
        .map(|b| b.count_ones() as usize)
        .sum()
}

#[test]
#[ignore = "120M real ROM-boot instructions; CI runs this in release mode"]
fn real_firmware_obeys_oled_sda_route() {
    const BUDGET: u32 = 60_000_000;
    const CHUNK: u32 = 1_000;
    for miswired in [false, true] {
        let mut machine = build(miswired);
        assert_eq!(lit_pixels(&machine), 0);
        let mut nack = false;
        // The firmware clears INT_RAW before each transfer, so sample while it
        // runs instead of assuming the last transaction's status persists.
        for _ in 0..BUDGET / CHUNK {
            machine.run(Some(CHUNK)).expect("run OLED firmware");
            nack |= machine.bus.read_u32(0x6001_3020).unwrap() & INT_NACK != 0;
        }
        let lit = lit_pixels(&machine);
        eprintln!(
            "miswired={miswired} lit={lit} nack={nack} pc={:#x}",
            machine.cpu.pc
        );
        if miswired {
            assert!(nack, "wrong SDA must NACK a firmware transaction");
            assert_eq!(lit, 0, "wrong SDA must leave the panel blank");
        } else {
            assert!(
                lit >= 400,
                "wired firmware must render the wordmark: {lit} pixels"
            );
            assert!(!nack, "wired panel should ACK");
        }
    }
}
