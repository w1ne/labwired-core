// SPDX-License-Identifier: MIT
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::{bus::SystemBus, Bus};

#[test]
fn fsbl_clock_and_reset_aliases_preserve_other_bits() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/systems");
    let system = SystemManifest::from_file(root.join("nucleo-n657x0-q.yaml")).unwrap();
    let chip = ChipDescriptor::from_file(root.join(&system.chip)).unwrap();
    let mut bus = SystemBus::from_config(&chip, &system).unwrap();
    // AHB5 reset and APB4 enable. Set and clear use separate write aliases.
    for (reg, bit) in [(0x56028220, 1 << 12), (0x56028278, 1)] {
        bus.write_u32(reg, 16).unwrap();
        bus.write_u32(reg + 0x800, bit).unwrap();
        assert_eq!(bus.read_u32(reg).unwrap(), 16 | bit);
        bus.write_u32(reg + 0x1000, bit).unwrap();
        assert_eq!(bus.read_u32(reg).unwrap(), 16);
    }
    // Clearing the last SAU region must leave the first descriptor intact.
    let sau = 0xe000edd0;
    bus.write_u32(sau + 12, 0x3418041f).unwrap();
    bus.write_u32(sau + 8, 7).unwrap();
    bus.write_u32(sau + 12, 0).unwrap();
    bus.write_u32(sau + 8, 0).unwrap();
    assert_eq!(bus.read_u32(sau + 12).unwrap(), 0x34180400);
}
