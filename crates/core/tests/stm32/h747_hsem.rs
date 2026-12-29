// SPDX-License-Identifier: MIT
use labwired_core::{
    bus::SystemBus,
    peripherals::{hsem::connect_h747, nvic::NvicState},
    Bus,
};
use std::sync::{atomic::Ordering::SeqCst, Arc};

#[test]
fn h747_hsem_contention_and_peer_notification() {
    let (mut m7, mut m4) = (SystemBus::new(), SystemBus::new());
    let nvic = Arc::new(NvicState::default());
    m4.nvic = Some(nvic.clone());
    connect_h747(&mut m7, &mut m4);
    let base = 0x5802_6400;
    let r = base + 31 * 4;
    let bit = 1 << 31;
    m4.write_u32(base + 0x110, bit).unwrap();
    assert_eq!(m4.peek_byte(r + 0x83), Some(0));
    m7.write_u32(r, bit | 0x307).unwrap();
    assert_eq!(m4.read_u32(r + 0x80).unwrap(), bit | 0x307);
    m4.write_u32(r, 0x107).unwrap();
    m7.write_u32(r, 0x308).unwrap();
    assert_eq!(m7.read_u32(r).unwrap(), bit | 0x307);
    assert_eq!(m4.read_u32(base + 0x11c).unwrap(), 0);
    m7.write_u32(r, 0x307).unwrap();
    m4.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 1 << 30);
    assert_eq!(m4.read_u32(base + 0x11c).unwrap(), bit);
    m4.write_u32(base + 0x114, bit).unwrap();
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    assert_eq!(m7.read_u32(base + 0x108).unwrap(), bit);
    assert_eq!(m7.read_u32(base + 0x10c).unwrap(), 0);
    assert_eq!(m4.read_u32(r + 0x80).unwrap(), bit | 0x100);
    assert_eq!(m7.read_u32(r + 0x80).unwrap(), bit | 0x100);
}

#[test]
fn h747_sram4_carries_payload_between_owners() {
    use labwired_core::system::stm32h747::connect_sram4;
    let (mut m7, mut m4) = (SystemBus::new(), SystemBus::new());
    connect_h747(&mut m7, &mut m4);
    connect_sram4(&mut m7, &mut m4).unwrap();
    let r = 0x5802_6400;
    let data = 0x3800_fffc;
    assert_eq!(m7.read_u32(r + 0x80).unwrap(), 0x8000_0300);
    m7.write_u32(data, 0xdead_beef).unwrap();
    m7.write_u32(r, 0x300).unwrap();
    assert_eq!(m4.read_u32(r + 0x80).unwrap(), 0x8000_0100);
    assert_eq!(m4.read_u16(data).unwrap(), 0xbeef);
    m4.write_u8(data + 3, 0xfe).unwrap();
    m4.write_u16(data, 0x1234).unwrap();
    assert_eq!(m7.read_u32(data).unwrap(), 0xfead_1234);
    assert!(m4.read_u8(data + 4).is_err());
    let mut other = SystemBus::new();
    assert!(connect_sram4(&mut other, &mut m4).is_err());
    assert!(other.read_u32(data).is_err());
}

#[test]
fn h747_boot_c2_releases_only_the_peer_and_survives_cpu_reset() {
    use labwired_core::{cpu::CortexM, system::stm32h747::H747Pair, Cpu, Machine};
    let core = |vtor: u32| {
        let mut m = Machine::new(CortexM::new(), SystemBus::new());
        m.cpu.set_vtor(vtor);
        let start = vtor as u64;
        assert!(m.bus.flash.write_u32(start, 0x2001_0000));
        assert!(m.bus.flash.write_u32(start + 4, vtor + 9));
        assert!(m.bus.flash.write_u32(start + 8, 0xe7fe_bf00)); // nop, then b .
        m.reset().unwrap();
        m
    };
    let mut pair = H747Pair::new(core(0), core(0x400)).unwrap();
    let gcr = 0x5802_44a0;
    pair.cm7.bus.write_u32(gcr, 4).unwrap();
    assert!(!pair.step().unwrap());
    assert_eq!(pair.cm4.cpu.get_pc(), 0x408);
    pair.cm7.bus.write_u32(gcr, 8).unwrap();
    assert!(pair.step().unwrap());
    assert_eq!(pair.cm4.cpu.get_pc(), 0x40a);
    pair.cm4.bus.write_u32(gcr, 0).unwrap();
    assert_eq!(pair.cm7.bus.read_u32(gcr).unwrap(), 12);
    pair.cm4.bus.write_u32(0x3800_0000, 42).unwrap();
    pair.cm4.cpu.set_vtor(0);
    pair.reset_cm4().unwrap();
    assert_eq!(pair.cm4.cpu.get_pc(), 0x408);
    assert_eq!(pair.cm7.cpu.get_pc(), 10);
    assert_eq!(pair.cm7.bus.read_u32(0x3800_0000).unwrap(), 42);
    assert!(pair.step().unwrap());
}

#[test]
fn h747_cube_system_init() {
    use labwired_config::{ChipDescriptor, SystemManifest};
    for part in ["stm32h747", "stm32h747-disco"] {
        let path = crate::common::root(&format!("configs/systems/onboarding/{part}.yaml"));
        let board = SystemManifest::from_file(&path).unwrap();
        let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&board.chip)).unwrap();
        let mut bus = SystemBus::from_config(&chip, &board).unwrap();
        let art = 0x4002_4400;
        bus.write_u32(art, 1).unwrap();
        bus.write_u32(0x5802_44d8, 1 << 14).unwrap();
        assert_eq!(bus.read_u32(art).unwrap(), 0);
        bus.write_u32(art, (0x0810_0000 >> 12) | 0xff).unwrap();
        assert_eq!(bus.read_u32(art).unwrap(), 0x8101);
        let cr3 = 0x5802_480c;
        let supply = bus.read_u32(cr3).unwrap();
        assert_eq!(supply & 6, 6);
        bus.write_u32(cr3, (supply & !2) | 4).unwrap();
        assert_eq!(bus.read_u32(cr3).unwrap() & 6, 4);
        assert_ne!(bus.read_u32(0x5802_4804).unwrap() & (1 << 13), 0);
        let id = bus.read_u32(0x5c00_1000).unwrap();
        assert_eq!(id & 0xfff, 0x450);
        assert_eq!(id >> 16, 0x2003);
        bus.write_u32(0x5200_4000, 0x30d2).unwrap();
        assert_eq!(bus.read_u32(0x5200_4000).unwrap(), 0x30d2);
        assert!(bus.write_u32(0x5200_4000, 0x30d3).is_err());
        labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
        bus.write_u32(0xe000_ef50, 0).unwrap();
        bus.write_u32(0xe000_ed84, 0).unwrap();
        let ccsidr = bus.read_u32(0xe000_ed80).unwrap();
        assert_eq!((ccsidr >> 13) & 0x7fff, 127); // 128 D-cache sets
        assert_eq!((ccsidr >> 3) & 0x3ff, 3); // four ways
    }
}

#[test]
fn h747_hsem_exti_wakes_wfe_only_when_routed() {
    use labwired_core::{system::cortex_m::configure_cortex_m, Cpu, Machine};
    let (mut m7, mut bus) = (SystemBus::new(), SystemBus::new());
    let (cpu, _) = configure_cortex_m(&mut bus);
    connect_h747(&mut m7, &mut bus);
    assert!(bus.flash.write_u32(0, 0xbf00_bf20)); // wfe, nop
    let mut m4 = Machine::new(cpu, bus);
    m4.bus.write_u32(0x5802_6510, 1).unwrap();
    m4.step().unwrap();
    assert!(m4.cpu.waiting_for_event());
    for routed in [false, true] {
        if routed {
            m7.write_u32(0x5800_00e4, 1 << 14).unwrap();
            assert_eq!(m4.bus.read_u32(0x5800_00e4).unwrap(), 1 << 14);
        }
        m7.read_u32(0x5802_6480).unwrap();
        m7.write_u32(0x5802_6400, 0x300).unwrap();
        m4.step().unwrap();
        assert_eq!(m4.cpu.waiting_for_event(), !routed);
        m4.bus.write_u32(0x5802_6514, 1).unwrap();
    }
    assert_eq!(m4.cpu.get_pc(), 4);
}

#[test]
fn h747_d2_ready_tracks_deep_wfe_and_peer_wake() {
    use labwired_core::{
        peripherals::rcc::{Rcc, RccRegisterLayout},
        system::{cortex_m::configure_cortex_m, stm32h747::H747Pair},
        Machine,
    };
    let cr = 0x5802_4400;
    let core = |code| {
        let mut bus = SystemBus::new();
        bus.add_peripheral(
            "rcc",
            cr,
            0x400,
            None,
            Box::new(Rcc::new_with_layout(RccRegisterLayout::Stm32H7)),
        );
        let (cpu, _) = configure_cortex_m(&mut bus);
        assert!(bus.flash.write_u32(0, code));
        Machine::new(cpu, bus)
    };
    for deep in [false, true] {
        let mut pair = H747Pair::simultaneous(core(0xe7fe_e7fe), core(0xbf00_bf20)).unwrap();
        pair.cm4
            .bus
            .write_u32(0xe000_ed10, if deep { 4 } else { 0 })
            .unwrap();
        pair.cm4.bus.write_u32(0x5802_6510, 1).unwrap();
        pair.cm7.bus.write_u32(0x5800_00e4, 1 << 14).unwrap();
        pair.step().unwrap();
        assert!(pair.cm4.cpu.waiting_for_event());
        pair.cm7.bus.write_u32(cr, 1).unwrap();
        for m in [&pair.cm7, &pair.cm4] {
            assert_eq!(m.bus.read_u32(cr).unwrap() & (1 << 15) == 0, deep);
        }
        pair.cm7.bus.read_u32(0x5802_6480).unwrap();
        pair.cm7.bus.write_u32(0x5802_6400, 0x300).unwrap();
        pair.step().unwrap();
        assert!(!pair.cm4.cpu.waiting_for_event());
        assert_ne!(pair.cm7.bus.read_u32(cr).unwrap() & (1 << 15), 0);
    }
}

#[test]
fn h747_compensation_ready_follows_enable() {
    use labwired_core::{peripherals::syscfg::H747Syscfg, Peripheral};
    let mut cfg = H747Syscfg::default();
    cfg.write_u32(0x2c, u32::MAX).unwrap();
    assert_eq!(cfg.read_u32(0x2c).unwrap(), 1);
    cfg.write_u32(0x20, 0x100).unwrap();
    assert_eq!(cfg.read_u32(0x20).unwrap(), 0);
    cfg.write_u32(0x20, 1).unwrap();
    assert_eq!(cfg.read_u32(0x20).unwrap(), 0x101);
    cfg.write_u32(0x20, 0).unwrap();
    assert_eq!(cfg.read_u32(0x20).unwrap(), 0);
    assert!(cfg.read_u32(0x24).is_err());
}
