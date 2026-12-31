// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! EFR32 Series-2 peripheral bit set/clear — the alias window every Silicon
//! Labs driver writes through.
//!
//! On Series 2 each peripheral occupies a 16 KiB block whose 4 KiB register
//! view is aliased three more times: `+0x1000` SET, `+0x2000` CLR, `+0x3000`
//! TGL (EFR32xG26 Reference Manual rev 1.0, "Peripheral Bit Set and Clear").
//! `emlib` and the Gecko SDK reach for them constantly — `CMU->CLKEN0_SET`,
//! `GPIO->P[port].DOUT_SET`, `USART1->CMD_SET` — so a stock Silicon Labs image
//! cannot bring up a single peripheral without them. Before this decode, every
//! one of those stores landed in unmapped MMIO and faulted the bus.
//!
//! The tests below drive the alias addresses the way firmware does and assert
//! the effect on the BASE register, through the ordinary bus read path.
//!
//! ⚠️ The RP2040 uses the same stride with a different order (`+0x1000` XOR,
//! `+0x2000` SET, `+0x3000` CLR). The overlap is the danger: an RP2040 SET is
//! an EFR32 CLR, so getting the family wrong turns a clock enable into a clock
//! disable and every later access to that block reads zero — a fault nobody
//! traces back to an alias. [`clr_alias_is_not_the_rp2040_set_alias`] pins the
//! difference.

use crate::common;
use common::root;
use labwired_config::{AtomicAliasFlavour, ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::Bus;

/// GPIOC port struct: `GPIO_S_BASE + 0x30 + 2*0x30` (`efr32mg26_gpio.h`
/// `GPIO_TypeDef.P[4]`, `efr32mg26_gpio_port.h`). LED0/LED1 are PC08/PC09 on
/// BRD2709A (UG594), which is why this port is the one worth proving.
const GPIOC: u64 = 0x4003_C090;
/// Within a port struct: MODEH @ +0x0C (pins 8..15), DOUT @ +0x10, DIN @ +0x14.
const DOUT: u64 = 0x10;
const MODEH: u64 = 0x0C;

/// The three Series-2 alias strides.
const SET: u64 = 0x1000;
const CLR: u64 = 0x2000;
const TGL: u64 = 0x3000;

/// `CMU_CLKEN0` (absolute) and the GPIO bit in it. Every GPIO probe below
/// enables this first: since the CMU became a real model the ports are clock-
/// gated, so an un-clocked DOUT write lands nowhere — which is the point of
/// the gate, and not what these tests are measuring.
const CMU_CLKEN0: u64 = 0x4000_8064;
const CLKEN0_GPIO: u32 = 1 << 26;

/// A bus with the GPIO clock already on, ready for a port probe.
fn bus_with_gpio_clocked() -> SystemBus {
    let mut bus = bus_for("efr32mg26");
    bus.write_u32(CMU_CLKEN0, CLKEN0_GPIO).unwrap();
    bus
}

fn bus_for(chip_name: &str) -> SystemBus {
    let abs = root(&format!("configs/chips/{chip_name}.yaml"));
    let chip = ChipDescriptor::from_file(&abs).expect("load chip descriptor");
    let manifest = SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "efr32mg26-atomic-aliases".to_string(),
        chip: abs.to_string_lossy().to_string(),
        external_devices: vec![],
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        board_io: vec![],
        debug_uart: None,
        wifi_ap: None,
        peripherals: vec![],
        memory_overrides: Default::default(),
        cpu_hz: None,
    };
    SystemBus::from_config(&chip, &manifest).expect("build bus")
}

/// The descriptor must name the FAMILY, not just "yes". A bare `true` would
/// silently mean RP2040 — see the module header.
#[test]
fn descriptor_declares_the_series2_flavour() {
    let chip = ChipDescriptor::from_file(root("configs/chips/efr32mg26.yaml")).expect("load chip");
    assert_eq!(chip.atomic_register_aliases, AtomicAliasFlavour::Efr32s2);
}

#[test]
fn set_alias_ors_bits_into_the_base_register() {
    let mut bus = bus_with_gpio_clocked();
    // Drive PC08/PC09 (LED0/LED1) push-pull so DOUT is meaningful, the same way
    // the demo firmware does — MODEH nibble 0x4 = PUSHPULL.
    bus.write_u32(GPIOC + MODEH, 0x0000_0044).unwrap();

    bus.write_u32(GPIOC + DOUT, 0).unwrap();
    // `GPIO->P[2].DOUT_SET = 1 << 8` — light LED0 without touching LED1.
    bus.write_u32(GPIOC + SET + DOUT, 1 << 8).unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), 1 << 8);

    // A second SET is additive, not a store: LED1 joins LED0.
    bus.write_u32(GPIOC + SET + DOUT, 1 << 9).unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), (1 << 8) | (1 << 9));

    // Zero bits in a SET write are untouched, not cleared.
    bus.write_u32(GPIOC + SET + DOUT, 0).unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), (1 << 8) | (1 << 9));
}

#[test]
fn clr_alias_and_nots_bits_out_of_the_base_register() {
    let mut bus = bus_with_gpio_clocked();
    bus.write_u32(GPIOC + MODEH, 0x0000_0044).unwrap();
    bus.write_u32(GPIOC + DOUT, (1 << 8) | (1 << 9)).unwrap();

    // `GPIO->P[2].DOUT_CLR = 1 << 8` — LED0 off, LED1 untouched.
    bus.write_u32(GPIOC + CLR + DOUT, 1 << 8).unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), 1 << 9);

    // Clearing a bit that is already clear is a no-op, not a fault.
    bus.write_u32(GPIOC + CLR + DOUT, 1 << 8).unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), 1 << 9);
}

#[test]
fn tgl_alias_xors_bits_in_the_base_register() {
    let mut bus = bus_with_gpio_clocked();
    bus.write_u32(GPIOC + MODEH, 0x0000_0044).unwrap();
    bus.write_u32(GPIOC + DOUT, 1 << 8).unwrap();

    // The blink idiom: `DOUT_TGL = LED0 | LED1` flips both, whatever they were.
    bus.write_u32(GPIOC + TGL + DOUT, (1 << 8) | (1 << 9))
        .unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), 1 << 9);

    bus.write_u32(GPIOC + TGL + DOUT, (1 << 8) | (1 << 9))
        .unwrap();
    assert_eq!(bus.read_u32(GPIOC + DOUT).unwrap(), 1 << 8);
}

/// Reading an alias returns the register, not zero and not a fault. Drivers do
/// this by accident constantly — a read-modify-write macro expanded on the
/// `_SET` pointer, or a debugger walking the block.
#[test]
fn every_alias_reads_back_the_base_register() {
    let mut bus = bus_with_gpio_clocked();
    bus.write_u32(GPIOC + MODEH, 0x0000_0044).unwrap();
    bus.write_u32(GPIOC + DOUT, 1 << 9).unwrap();

    for alias in [SET, CLR, TGL] {
        assert_eq!(
            bus.read_u32(GPIOC + alias + DOUT).unwrap(),
            1 << 9,
            "alias +{alias:#x} must read the base register"
        );
    }
}

/// The whole point of naming the family. `+0x2000` is SET on an RP2040 and CLR
/// here; if the flavour were ever "unified" onto the RP2040 order, this test is
/// the one that fires, and it fires on the CLR/SET confusion specifically
/// rather than on some downstream driver hanging.
#[test]
fn clr_alias_is_not_the_rp2040_set_alias() {
    let mut bus = bus_with_gpio_clocked();
    bus.write_u32(GPIOC + MODEH, 0x0000_0044).unwrap();
    bus.write_u32(GPIOC + DOUT, 0).unwrap();

    bus.write_u32(GPIOC + 0x2000 + DOUT, 1 << 8).unwrap();
    assert_eq!(
        bus.read_u32(GPIOC + DOUT).unwrap(),
        0,
        "+0x2000 is CLR on Series 2; reading {:#x} back means the RP2040 order \
         (SET) is in force and every emlib clock-enable is inverted",
        1u32 << 8
    );
}

/// The alias decode must not reach a chip that does not implement it: on an
/// STM32 those addresses are ordinary (mostly unmapped) MMIO, and folding them
/// onto a real register would invent a write the silicon never performs.
#[test]
fn a_chip_without_the_feature_does_not_fold_aliases() {
    let chip =
        ChipDescriptor::from_file(root("configs/chips/stm32f103.yaml")).expect("load stm32f103");
    assert_eq!(chip.atomic_register_aliases, AtomicAliasFlavour::None);
    assert!(
        chip.atomic_register_aliases.op_for_index(1).is_none(),
        "a chip with no alias flavour must decode no alias index"
    );
}

/// Both orders are pinned here in one place, so the table is readable without
/// two reference manuals open.
#[test]
fn the_two_families_disagree_and_the_table_says_how() {
    use labwired_core::bus::AtomicAliasOp;

    // RP2040: +0x1000 XOR, +0x2000 SET, +0x3000 CLR (pico-sdk address_mapped.h).
    assert_eq!(
        AtomicAliasFlavour::Rp2040.op_for_index(1),
        Some(AtomicAliasOp::Xor)
    );
    assert_eq!(
        AtomicAliasFlavour::Rp2040.op_for_index(2),
        Some(AtomicAliasOp::Set)
    );
    assert_eq!(
        AtomicAliasFlavour::Rp2040.op_for_index(3),
        Some(AtomicAliasOp::Clr)
    );

    // EFR32 Series 2: +0x1000 SET, +0x2000 CLR, +0x3000 TGL (an XOR).
    assert_eq!(
        AtomicAliasFlavour::Efr32s2.op_for_index(1),
        Some(AtomicAliasOp::Set)
    );
    assert_eq!(
        AtomicAliasFlavour::Efr32s2.op_for_index(2),
        Some(AtomicAliasOp::Clr)
    );
    assert_eq!(
        AtomicAliasFlavour::Efr32s2.op_for_index(3),
        Some(AtomicAliasOp::Xor)
    );

    // Index 0 is the register itself on both, and never an alias op.
    for flavour in [AtomicAliasFlavour::Rp2040, AtomicAliasFlavour::Efr32s2] {
        assert_eq!(flavour.op_for_index(0), None);
    }
}

#[test]
fn series2_nonsecure_clock_aliases_share_the_mapped_cmu() {
    for chip in ["efr32mg24", "efr32mg26"] {
        let mut bus = bus_for(chip);
        let ns = CMU_CLKEN0 + 0x1000_0000;
        bus.write_u32(ns + SET, CLKEN0_GPIO).unwrap();
        assert_ne!(bus.read_u32(CMU_CLKEN0).unwrap() & CLKEN0_GPIO, 0);
        bus.write_u32(CMU_CLKEN0 + CLR, CLKEN0_GPIO).unwrap();
        assert_eq!(bus.read_u32(ns).unwrap() & CLKEN0_GPIO, 0);
        assert_eq!(
            bus.read_u32(0x5000_8280).unwrap(),
            bus.read_u32(0x4000_8280).unwrap()
        );
    }
}

#[test]
fn series2_radio_enables_are_independent_and_mask_reserved_bits() {
    for chip in ["efr32mg22", "efr32mg24", "efr32mg26"] {
        let mut bus = bus_for(chip);
        let (radio, synth, protimer, bufc) = if chip == "efr32mg22" {
            (1, 1, 1, 1)
        } else {
            (3, 2, 2, 4)
        };
        for (base, version) in [
            (0xa800_4000, radio),
            (0xa800_c000, radio),
            (0xa801_0000, 0),
            (0xa801_4000, radio),
            (0xa801_8000, synth),
            (0xa801_c000, protimer),
            (0xa802_0000, radio),
            (0xaa00_0000, bufc),
        ] {
            let ns = base + 0x1000_0000;
            bus.write_u32(ns, !0).unwrap();
            assert_eq!(bus.read_u32(base).unwrap(), version);
            assert_eq!(bus.read_u32(base + 4).unwrap(), 0);
            bus.write_u32(ns + SET + 4, !0).unwrap();
            assert_eq!(bus.read_u32(base + 4).unwrap(), 1);
            bus.write_u32(base + CLR + 4, 1).unwrap();
            assert_eq!(bus.read_u32(ns + 4).unwrap(), 0);
            bus.write_u32(ns + TGL + 4, 1).unwrap();
            assert_eq!(bus.read_u32(base + 4).unwrap(), 1);
        }
    }
}

#[test]
fn series2_sequencer_storage_and_revision_have_separate_masks() {
    for (chip, sr, rev) in [
        ("efr32mg22", 0xa802_0040, 0x4007_c014),
        ("efr32mg24", 0xa802_0044, 0x4007_c018),
        ("efr32mg26", 0xa802_0044, 0x4008_0018),
    ] {
        let mut bus = bus_for(chip);
        for i in 0..4 {
            assert_eq!(bus.read_u32(sr + 4 * i).unwrap(), 0);
            bus.write_u32(sr + 4 * i + 0x1000_0000, 0xfedc_ba90 + i as u32)
                .unwrap();
        }
        bus.write_u32(sr + 12 + TGL, 0xff).unwrap();
        assert_eq!(bus.read_u32(sr).unwrap(), 0xfedc_ba90);
        assert_eq!(bus.read_u32(sr + 12).unwrap(), 0xfedc_ba6c);
        assert_eq!(bus.read_u32(rev).unwrap(), 0);
        bus.write_u32(rev + SET, !0).unwrap();
        assert_eq!(bus.read_u32(rev + 0x1000_0000).unwrap(), 0x000f_ffff);
        assert!(bus.read_u32(sr + 16).is_err());
    }
}

#[test]
fn series2_synth_vcorange_and_rac_ctrl_mask_writes_across_aliases() {
    for part in ["efr32mg22", "efr32mg24", "efr32mg26"] {
        let mut bus = bus_for(part);
        bus.write_u32(0xb802_0014, !0).unwrap();
        assert_eq!(bus.read_u32(0xa802_0014).unwrap(), 0x1e01_07ef);
        let vco = 0xa801_8054;
        let ns = 0xb801_8054;
        assert_eq!(bus.read_u32(ns).unwrap(), 0);
        bus.write_u32(ns, 0xc8).unwrap();
        assert_eq!(bus.read_u32(vco).unwrap(), 0xc8);
        bus.write_u32(vco + SET, !0).unwrap();
        assert_eq!(bus.read_u32(ns).unwrap(), 0x000f_ffff);
        bus.write_u32(ns + CLR, 0xff).unwrap();
        bus.write_u32(vco + TGL, 0xc8).unwrap();
        assert_eq!(bus.read_u32(ns).unwrap(), 0x000f_ffc8);
        assert!(bus.read_u32(ns + 4).is_err());
    }
}

#[test]
fn series2_devinfo_requires_a_matching_read_only_image() {
    let manifest =
        SystemManifest::from_yaml("name: test\nchip: chip.yaml\nexternal_devices: []").unwrap();
    for part in ["efr32mg22", "efr32mg24", "efr32mg26"] {
        let chip = ChipDescriptor::from_file(root(&format!("configs/chips/{part}.yaml"))).unwrap();
        let build = |name: &str, data: Vec<u8>| {
            let images = std::collections::HashMap::from([(name.to_owned(), data)]);
            SystemBus::from_config_with_region_images(&chip, &manifest, &[], &images)
        };
        let id = format!("{part}_devinfo");
        let addr = 0x0fe0_8260;
        assert!(build("other", vec![1; 932])
            .unwrap()
            .read_u32(addr)
            .is_err());
        for len in [0, 931, 933] {
            assert!(build(&id, vec![0; len]).is_err());
        }
        let mut bytes = vec![0; 932];
        bytes[0x260..0x264].copy_from_slice(&0x1234_abcd_u32.to_le_bytes());
        let mut bus = build(&id, bytes).unwrap();
        assert_eq!(bus.read_u32(addr).unwrap(), 0x1234_abcd);
        assert!(bus.write_u32(addr, 0).is_err());
        assert_eq!(bus.read_u32(addr).unwrap(), 0x1234_abcd);
        assert!(bus.read_u8(0x0fe0_83a4).is_err());
    }
}

#[test]
fn rac_scratch_and_trim_keep_reset_values_and_reserved_bits_across_aliases() {
    for (chip, addr, reset, mask) in [
        ("efr32mg22", 0xa802_03f8, 0, u32::MAX),
        ("efr32mg24", 0xa802_03f8, 0, u32::MAX),
        ("efr32mg26", 0xa802_03f8, 0, u32::MAX),
        ("efr32mg24", 0xa802_0178, 0x1fe0_0410, 0xfffc_0fff),
        ("efr32mg26", 0xa802_0178, 0x1fe0_0410, 0xfffc_0fff),
    ] {
        let mut bus = bus_for(chip);
        let ns = addr + 0x1000_0000;
        assert_eq!(bus.read_u32(ns).unwrap(), reset);
        bus.write_u32(addr + SET, !0).unwrap();
        assert_eq!(bus.read_u32(ns).unwrap(), mask);
        bus.write_u32(ns + CLR, !0).unwrap();
        assert_eq!(bus.read_u32(addr).unwrap(), 0);
        bus.write_u32(ns, !0).unwrap();
        assert_eq!(bus.read_u32(addr).unwrap(), mask);
        if addr == 0xa802_03f8 {
            assert_eq!(bus.read_u32(ns + 4).unwrap(), 0);
            bus.write_u32(ns + 4, 123).unwrap();
            assert_eq!(bus.read_u32(addr + 4).unwrap(), 123);
            assert!(bus.read_u32(addr + 8).is_err());
        } else {
            assert!(bus.read_u32(addr + 4).is_err());
        }
    }
}

#[test]
fn series2_radio_configuration_preserves_read_only_bits() {
    for part in ["efr32mg24", "efr32mg26"] {
        let mut bus = bus_for(part);
        for (addr, reset, mask) in [
            (0xa802_0168, 0x20, 0x703bf),
            (0xa802_016c, 0, 0xffff_f7ef),
            (0xa802_0170, 0x20, 0x177),
            (0xa802_0174, 0x018f_f169, 0x0fff_ffff),
        ] {
            assert_eq!(bus.read_u32(addr).unwrap(), reset);
            bus.write_u32(addr + SET, !0).unwrap();
            assert_eq!(bus.read_u32(addr + 0x1000_0000).unwrap(), mask);
        }
    }

    for (chip, addr, reset, writable) in [
        ("efr32mg22", 0xa801_40e0, 0x30, 0x1ff),
        ("efr32mg24", 0xa802_07f8, 0x8000_0000, 0x7fef_03ff),
    ] {
        let mut bus = bus_for(chip);
        let ns = addr + 0x1000_0000;
        assert_eq!(bus.read_u32(ns).unwrap(), reset);
        bus.write_u32(addr + SET, !0).unwrap();
        assert_eq!(bus.read_u32(ns).unwrap(), reset | writable);
        bus.write_u32(ns + CLR, !0).unwrap();
        assert_eq!(bus.read_u32(addr).unwrap(), reset & !writable);
        assert!(bus.read_u32(addr + 4).is_err());
    }
}

#[test]
fn dcdc_lock_gates_configuration_in_both_views() {
    for (part, base) in [("efr32mg24", 0x4009_4000), ("efr32mg26", 0x4009_8000)] {
        let mut bus = bus_for(part);
        let ns = base + 0x1000_0000;
        assert_eq!(bus.read_u32(ns + 0x44).unwrap(), 0);
        bus.write_u32(ns + 0x40, !0xabcd).unwrap();
        bus.write_u32(base + 0x44, 0).unwrap();
        assert_eq!(bus.read_u32(base + 0x44).unwrap(), 1);
        bus.write_u32(base + 8 + SET, !0).unwrap();
        assert_eq!(bus.read_u32(ns + 8).unwrap(), 0x109);
        bus.write_u32(base + 0x40, 0xabcd).unwrap();
        bus.write_u32(ns + 8 + SET, !0).unwrap();
        assert_eq!(bus.read_u32(base + 8).unwrap(), 0x30f);
        assert_eq!(bus.read_u32(ns + 0x34).unwrap(), 0);
        assert!(bus.read_u32(base + 0xc).is_err());
    }
}

#[test]
fn series2_host_mailbox_routes_only_enabled_flags() {
    for (part, base) in [
        ("efr32mg22", 0xa802_8000),
        ("efr32mg24", 0x4009_8000),
        ("efr32mg26", 0x4009_c000),
    ] {
        let mut bus = bus_for(part);
        let ns = base + 0x1000_0000;
        for i in 0..4 {
            bus.write_u32(ns + 4 * i, 0x2000_0000 + i as u32).unwrap();
            assert_eq!(bus.read_u32(base + 4 * i).unwrap(), 0x2000_0000 + i as u32);
        }
        let idx = bus.find_peripheral_index_by_name("hostmailbox").unwrap();
        let irq = |b: &SystemBus| b.peripherals[idx].dev.irq_line_level().unwrap();
        bus.write_u32(ns + SET + 0x40, 0xffff_fff5).unwrap();
        assert_eq!(bus.read_u32(base + 0x40).unwrap(), 5);
        assert!(!irq(&bus));
        bus.write_u32(base + 0x44, 4).unwrap();
        assert!(irq(&bus));
        bus.write_u32(ns + CLR + 0x40, 4).unwrap();
        assert!(!irq(&bus));
        assert_eq!(bus.read_u32(base + 0x40).unwrap(), 1);
        assert!(bus.read_u32(ns + 0x10).is_err());
    }
}

#[test]
fn series2_ircal_masks_commands_and_keeps_coefficient_ports_separate() {
    for (part, ctrl, port) in [
        ("efr32mg22", 0xa801_4228, 0xa801_4288),
        ("efr32mg24", 0xa801_4270, 0xa801_4278),
        ("efr32mg26", 0xa801_4270, 0xa801_4278),
    ] {
        let mut bus = bus_for(part);
        bus.write_u32(ctrl + SET, !0).unwrap();
        assert_eq!(bus.read_u32(ctrl + 0x1000_0000).unwrap(), 0xbfbf);
        bus.write_u32(port, 0x8123_8456).unwrap();
        bus.write_u32(port + 4, 0xfedc_ba98).unwrap();
        assert_eq!(bus.read_u32(port + 0x1000_0000).unwrap(), 0x8123_8456);
        assert_eq!(bus.read_u32(port + 4).unwrap(), 0xfedc_ba98);
        assert!(bus.read_u32(ctrl + 4).is_err());
    }
}

#[test]
fn series2_bufc_reset_and_threshold_are_local_to_each_buffer() {
    for chip in ["efr32mg22", "efr32mg24", "efr32mg26"] {
        let mut bus = bus_for(chip);
        for i in 0..4 {
            let base = 0xaa00_000c + 0x40 * i;
            assert_eq!(bus.read_u32(base + 4).unwrap(), 0x2000_0000);
            bus.write_u32(base + 4, 0x2000_1237).unwrap();
            assert_eq!(bus.read_u32(base + 4).unwrap(), 0x2000_1234);
            bus.write_u32(base + 8, 3).unwrap();
            bus.write_u32(base + 12, 126).unwrap();
            bus.write_u32(base + 36, 4).unwrap();
            assert_eq!(bus.read_u32(base + 32).unwrap(), 0x10_0005);
            bus.write_u32(base + 0x1000_0000 + 40, 1).unwrap();
            assert_eq!(bus.read_u32(base + 32).unwrap(), 0);
            assert_eq!(bus.read_u32(base + 36).unwrap(), 4);
            assert_eq!(bus.read_u32(base + 4).unwrap(), 0x2000_1234);
            assert!(bus.read_u32(base + 20).is_err());
        }
    }
}

#[test]
fn series2_radio_ram_aliases_and_fractional_protocol_clock() {
    for (part, ratio) in [("efr32mg22", 1), ("efr32mg24", 2), ("efr32mg26", 2)] {
        let mut bus = bus_for(part);
        for i in [0, 0x1000, 0x3ffc, 0x4000, 0x4ffc] {
            bus.write_u32(0xb000_0000 + i, 0x1234_0000 + i as u32)
                .unwrap();
        }
        for i in [0, 0x1000, 0x3ffc, 0x4000, 0x4ffc] {
            assert_eq!(
                bus.read_u32(0xa000_0000 + i).unwrap(),
                0x1234_0000 + i as u32
            );
        }
        assert!(bus.read_u32(0xb000_5000).is_err());
        let t = 0xa801_c000;
        bus.write_u32(t + 4, 1).unwrap();
        // Two base ticks per three HFXO cycles on average, three base ticks per wrap.
        bus.write_u32(t + 0x30, 0x80).unwrap();
        bus.write_u32(t + 0x34, 2).unwrap();
        bus.write_u32(t + 0x38, 1).unwrap();
        bus.write_u32(t + 0xc, 1).unwrap();
        bus.cycle_clock.publish(6 * ratio);
        assert_eq!(bus.read_u32(t + 0x1c).unwrap(), 1);
        assert_eq!(bus.read_u32(t + 0x20).unwrap(), 1);
        bus.write_u32(t + 0xc, 4).unwrap();
        bus.cycle_clock.publish(12 * ratio);
        assert_eq!(bus.read_u32(t + 0x20).unwrap(), 1);
        bus.write_u32(t + 0xc, 1).unwrap();
        bus.cycle_clock.publish(15 * ratio);
        assert_eq!(bus.read_u32(t + 0x20).unwrap(), 0);
        assert_eq!(bus.read_u32(t + 0x1c).unwrap(), 0);
    }
}

#[test]
fn series2_capture_channels_and_frame_controls_are_independent() {
    for (part, route) in [
        ("efr32mg22", 0x4003_c47c),
        ("efr32mg24", 0x4003_c4d4),
        ("efr32mg26", 0x4003_c514),
    ] {
        let mut bus = bus_for(part);
        let mg22 = part == "efr32mg22";
        let t = 0xa801_c000;
        for i in 0..8 {
            let cc = t + 0x100 + i * 16;
            for (off, mask) in [(0, 0x07e0_7f7f), (4, 0xffff), (8, 0xffff), (12, u32::MAX)] {
                assert_eq!(bus.read_u32(cc + off).unwrap(), 0);
                bus.write_u32(cc + off, u32::MAX - i as u32).unwrap();
                assert_eq!(
                    bus.read_u32(cc + off + 0x1000_0000).unwrap(),
                    mask & !(i as u32)
                );
            }
        }
        assert_eq!(bus.read_u32(t + 0x100).unwrap(), 0x07e0_7f7f);
        assert!(bus.read_u32(t + 0x64).is_err());
        assert!(bus.read_u32(t + 0x180).is_err());
        assert_eq!(bus.read_u32(0xa800_4084).unwrap(), 0x7fc);
        assert_eq!(
            bus.read_u32(0xa800_c020).unwrap(),
            if mg22 { 0x2002_727f } else { 0x2132_727f }
        );
        for (addr, mask) in [
            (route, 7),
            (t + 0x60, 0xffff),
            (0xa800_404c, if mg22 { 0x7ff } else { 0xfff }),
            (0xa800_4054, 0x3f),
            (0xa800_40b8, if mg22 { 0x7f7f_ffff } else { u32::MAX }),
            (if mg22 { 0xa800_40cc } else { 0xa800_40d0 }, 0x0103_ffff),
            (if mg22 { 0xa801_4024 } else { 0xa801_4050 }, 0xffff_dfff),
        ] {
            bus.write_u32(addr, u32::MAX).unwrap();
            assert_eq!(bus.read_u32(addr).unwrap(), mask);
        }
        assert_eq!(bus.read_u32(0xa800_40b4).unwrap(), 0);
        assert!(bus.read_u32(0xa800_4058).is_err());
    }
}
