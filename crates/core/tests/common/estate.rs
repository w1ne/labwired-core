// SPDX-License-Identifier: MIT
use labwired_config::{ChipDescriptor, PeripheralConfig, SystemManifest};
use labwired_core::{bus::SystemBus, Bus, SimResult, SimulationError};

pub fn probe_bus(chip: &ChipDescriptor, manifest: &SystemManifest) -> anyhow::Result<SystemBus> {
    // Factory pages intentionally fault without a supplied image. Exercise
    // the mapping with a test pattern. It is not a silicon reset value.
    let mut images = std::collections::HashMap::new();
    for p in &chip.peripherals {
        if p.r#type == "factory_image" {
            let size =
                labwired_config::parse_size(p.size.as_deref().expect("factory region size"))?;
            images.insert(p.id.clone(), vec![0xa5; size as usize]);
        }
    }
    SystemBus::from_config_with_region_images(chip, manifest, &[], &images)
}

pub fn probe(bus: &SystemBus, p: &PeripheralConfig) -> SimResult<u32> {
    let addr = p.base_address;
    match p.r#type.as_str() {
        "stm32n6_npu" => {
            // Confirm the sparse ATON window rejects offset zero and exposes
            // the modeled event status register.
            assert!(matches!(
                bus.read_u32(addr),
                Err(SimulationError::MemoryViolation(_))
            ));
            bus.read_u32(addr + 0x1008)
        }
        "factory_image" => {
            let value = bus.read_u32(addr)?;
            assert_eq!(value, 0xa5a5_a5a5);
            Ok(value)
        }
        _ => bus.read_u32(addr),
    }
}
