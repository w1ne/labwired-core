// SPDX-License-Identifier: MIT
use labwired_core::{
    bus::SystemBus,
    peripherals::{imxrt::mu::connect_rt1176, nvic::NvicState},
    Bus,
};
use std::sync::{atomic::Ordering::SeqCst, Arc};

#[test]
fn imxrt1176_mu_transfer_and_peer_irq() {
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    let nvic = Arc::new(NvicState::default());
    b.nvic = Some(nvic.clone());
    connect_rt1176(&mut a, &mut b);
    let (tx, rx) = (0x40c4_8000, 0x40c4_c000);
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0xf0_0000);
    b.write_u32(rx + 0x24, (1 << 27) | 0xf).unwrap();
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0xf0_0007);
    assert_eq!(b.read_u32(rx + 0x24).unwrap(), (1 << 27) | 7);
    assert_eq!(b.read_u32(rx + 0x20).unwrap(), 0xf0_0000);
    b.write_u32(rx + 0x24, 1 << 27).unwrap();
    a.write_u32(tx + 12, 0).unwrap();
    b.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    a.write_u32(tx, 0x1234).unwrap();
    b.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 1 << 22);
    assert_eq!(b.peek_byte(rx + 0x10), Some(0x34));
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0x60_0000);
    assert_eq!(b.read_u32(rx + 0x20).unwrap(), 0x9f0_0000);
    assert_eq!(b.read_u32(rx + 0x10).unwrap(), 0x1234);
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    assert_eq!(b.read_u32(rx + 0x1c).unwrap(), 0);
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0xf0_0000);
    b.write_u32(rx + 4, u32::MAX).unwrap();
    assert_eq!(a.read_u32(tx + 0x14).unwrap(), u32::MAX);
}

#[test]
fn imxrt1176_mu_boot_and_m4_slice_reset() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Cpu, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let v = 0x10400;
    assert!(p.cm7.bus.flash.write_u32(0, 0xe7fe_e7fe));
    assert!(p.cm4.bus.flash.write_u32(v, 0x2001_0000));
    assert!(p.cm4.bus.flash.write_u32(v + 4, v as u32 + 9));
    assert!(p.cm4.bus.flash.write_u32(v + 8, 0xbf00_bf00));
    p.cm7.bus.write_u32(0x40c0_c000, 0x407).unwrap();
    p.cm7.bus.write_u32(0x40c0_c004, 1).unwrap();
    assert!(!p.step().unwrap());
    assert_eq!(p.cm4.cpu.get_pc(), 0);
    p.cm7.bus.write_u32(0x40c0_4000, 1).unwrap();
    p.cm7.bus.write_u32(0x40c0_4060, 42).unwrap();
    assert!(p.step().unwrap());
    assert_eq!(p.cm4.cpu.get_pc(), 0x1040a);
    p.step().unwrap();
    assert_eq!(p.cm4.cpu.get_pc(), 0x1040c);
    p.cm7.bus.write_u32(0x40c0_4284, 1).unwrap();
    p.step().unwrap();
    assert_eq!(p.cm4.cpu.get_pc(), 0x1040a);
    assert_eq!(p.cm4.bus.read_u32(0x40c0_4060).unwrap(), 42);
    assert_eq!(p.cm7.bus.read_u32(0x40c0_4284).unwrap(), 0);
}

#[test]
fn imxrt1176_mu_shared_data_window() {
    use labwired_core::system::rt1176::connect_rpmsg_ram;
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    connect_rpmsg_ram(&mut a, &mut b).unwrap();
    let base = 0x202c_0000;
    a.write_u32(base, 0x1234).unwrap();
    b.write_u32(base + 0x1ffc, 0xabcd).unwrap();
    assert!(connect_rpmsg_ram(&mut a, &mut b).is_err());
    assert_eq!(b.read_u32(base).unwrap(), 0x1234);
    assert_eq!(a.read_u32(base + 0x1ffc).unwrap(), 0xabcd);
    assert_eq!(b.peek_byte(base + 0x2000), None);
}

#[test]
fn imxrt1176_mu_clock_preserves_pending_message() {
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    connect_rt1176(&mut a, &mut b);
    let (tx, rx, gate) = (0x40c4_8000, 0x40c4_c000, 0x40cc_62a0);
    a.write_u32(gate, 0).unwrap();
    assert_eq!(b.read_u32(gate + 0x10).unwrap(), 0);
    a.write_u32(tx, 42).unwrap();
    assert_eq!(b.read_u32(rx + 0x10).unwrap(), 0);
    b.write_u32(rx, 77).unwrap();
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0x70_0000);
    b.write_u32(gate, 3).unwrap();
    assert_eq!(a.read_u32(gate + 0x10).unwrap(), 1);
    assert_eq!(b.read_u32(rx + 0x10).unwrap(), 42);
}

#[test]
fn imxrt1176_mu_pair_cache_startup() {
    use labwired_core::{
        system::{
            cortex_m::configure_cortex_m,
            rt1176::{install_cm7_cache, Rt1176Pair},
        },
        Machine,
    };
    let mut a = SystemBus::new();
    let mut b = SystemBus::new();
    install_cm7_cache(&mut a);
    let mut p = Rt1176Pair::new(
        Machine::new(configure_cortex_m(&mut a).0, a),
        Machine::new(configure_cortex_m(&mut b).0, b),
    );
    p.cm7.bus.write_u32(0xe000_ef50, 0).unwrap();
    assert_eq!(p.cm7.bus.read_u32(0xe000_ed80).unwrap(), 0xf01f_e019);
    p.cm7.bus.write_u32(0x400e_4070, 1 << 13).unwrap();
    assert_eq!(p.cm4.bus.read_u32(0x400e_4070).unwrap(), 1 << 13);
    for reg in [0xe008_2000, 0xe008_2800] {
        p.cm4.bus.write_u32(reg, 0x8500_0000).unwrap();
        assert_eq!(p.cm4.bus.read_u32(reg).unwrap(), 0);
        p.cm4.bus.write_u32(reg, 3).unwrap();
    }
    assert_eq!(p.cm4.bus.read_u32(0xe008_2000).unwrap(), 3);
}

#[test]
fn imxrt1176_mu_pair_watchdog_configuration() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    assert_eq!(a.read_u16(0x4003_0000).unwrap(), 0x30);
    let base = 0x4003_8000;
    a.write_u32(base + 4, 0xc520).unwrap();
    a.write_u32(base + 8, 42).unwrap();
    assert_eq!(b.read_u32(base + 8).unwrap(), 0x7d00);
    a.write_u32(base + 4, 0xd928_c520).unwrap();
    assert_eq!(b.read_u32(base).unwrap(), 0x2980);
    a.write_u32(base + 8, 0xffff).unwrap();
    a.write_u32(base, 0x2100).unwrap();
    b.write_u32(base + 4, 0xd928_c520).unwrap();
    assert_eq!(a.read_u32(base).unwrap(), 0x2500);
    assert_eq!(b.read_u32(base + 8).unwrap(), 0xffff);
    assert_eq!(b.read_u32(0x40c1_0000).unwrap(), 0x2180);
}

#[test]
fn imxrt1176_mu_pair_shared_gpio() {
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    labwired_core::system::rt1176::connect_io(&mut a, &mut b);
    let base = 0x40c6_4000;
    a.write_u32(0x400e_811c, 0x2a).unwrap();
    assert_eq!(b.read_u32(0x400e_811c).unwrap(), 10);
    a.write_u32(base + 4, 8).unwrap();
    b.write_u32(base + 0x84, 8).unwrap();
    assert_eq!(a.read_u32(base + 8).unwrap(), 8);
    a.write_u32(0x40cc_6660, 0).unwrap();
    b.write_u32(base + 0x8c, 8).unwrap();
    b.write_u32(0x40cc_6660, 1).unwrap();
    assert_eq!(a.read_u32(base).unwrap(), 8);
    b.write_u32(base + 0x8c, 8).unwrap();
    assert_eq!(a.read_u32(base).unwrap(), 0);
}

#[test]
fn imxrt1176_mu_pair_shares_read_only_ocotp_configuration() {
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    let mut words = [0; 144];
    words[16] = 0x1234_abcd;
    words[143] = 42;
    labwired_core::system::rt1176::connect_ocotp(&mut a, &mut b, words);
    a.write_u32(0x40ca_c900, 0).unwrap();
    assert_eq!(b.read_u32(0x40ca_c900).unwrap(), 0x1234_abcd);
    assert_eq!(a.peek_byte(0x40ca_c901), Some(0xab));
    assert_eq!(a.read_u32(0x40ca_c904).unwrap(), 0);
    assert_eq!(b.read_u32(0x40ca_d0f0).unwrap(), 42);
}

#[test]
fn imxrt1176_mu_pair_bias_ready_tracks_supply() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let reg = 0x40c8_4560;
    for (request, status) in [
        (0x0600_0000, 0),
        (0x0100_0000, 0x0100_0000),
        (0x0100_0400, 0x0500_0400),
        (0, 0),
    ] {
        p.cm7.bus.write_u32(reg, request).unwrap();
        assert_eq!(p.cm4.bus.read_u32(reg).unwrap(), status);
    }
}

#[test]
fn imxrt1176_mu_pair_oscillator_transactions() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    let ai = 0x40c8_4920;
    a.write_u32(ai + 16, 3).unwrap();
    a.write_u32(ai, 0x130).unwrap();
    assert_eq!(b.read_u32(ai).unwrap(), 0x330);
    a.write_u32(ai + 16, 1).unwrap();
    a.write_u32(ai, 0x13c).unwrap();
    a.write_u32(ai, 0x3c).unwrap();
    a.write_u32(ai, 0x10130).unwrap();
    assert_eq!(b.read_u32(ai + 32).unwrap(), 2);
    a.write_u32(0x40c8_4020, 16).unwrap();
    assert_eq!(b.read_u32(0x40c8_4020).unwrap(), 0x4000_0010);
    a.write_u32(0x40c8_4020, 0x4000_0000).unwrap();
    assert_eq!(b.read_u32(0x40c8_4020).unwrap(), 0);
}

#[test]
fn imxrt1176_mu_pair_clock_root_aliases() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    let r = 0x40cc_0000 + 78 * 0x80;
    a.write_u32(r, 0xffff_f306).unwrap();
    b.write_u32(r + 8, 1 << 24).unwrap();
    a.write_u32(r + 12, 0x500).unwrap();
    b.write_u32(r + 4, 0x100).unwrap();
    a.write_u32(r + 0x20, 0).unwrap();
    assert_eq!(b.read_u32(r + 0x20).unwrap(), 0x706);
    assert_eq!(a.read_u32(r - 0x80).unwrap(), 0);
}

#[test]
fn imxrt1176_mu_pair_arm_pll_requires_supply_and_release() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    let pll = 0x40c8_4200;
    a.write_u32(pll, 0x2000_20a6).unwrap();
    assert_eq!(b.read_u32(pll).unwrap(), 0x20a6);
    a.write_u32(0x40c8_4830, 0x101).unwrap();
    a.write_u32(0x40c8_4500, 1 << 16).unwrap();
    a.write_u32(0x40c8_4570, 16).unwrap();
    a.write_u32(pll, 0x30a6).unwrap();
    assert_eq!(b.read_u32(pll).unwrap(), 0x30a6);
    a.write_u32(pll, 0x20a6).unwrap();
    assert_eq!(b.read_u32(pll).unwrap(), 0x2000_20a6);
    b.write_u32(0x40c8_4570, 0).unwrap();
    assert_eq!(a.read_u32(pll).unwrap(), 0x20a6);
}

#[test]
fn imxrt1176_mu_pair_system_pll_divider_edges() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    let base = 0x40c8_4240;
    a.write_u32(0x40c8_4830, 1).unwrap();
    a.write_u32(0x40c8_4500, 1 << 16).unwrap();
    a.write_u32(0x40c8_4570, 16).unwrap();
    a.write_u32(base, 0x800008).unwrap();
    let reset = b.read_u32(base + 48).unwrap();
    a.write_u32(base + 16, 4).unwrap();
    a.write_u32(base + 16, 4).unwrap();
    assert_eq!(b.read_u32(base + 48).unwrap(), reset ^ 0x4000);
    a.write_u32(base + 16, 0).unwrap();
    assert_eq!(b.read_u32(base + 48).unwrap(), reset);
}

#[test]
fn imxrt1176_mu_pair_shared_clock_routes() {
    use labwired_core::{cpu::CortexM, system::rt1176::Rt1176Pair, Machine};
    let core = || Machine::new(CortexM::new(), SystemBus::new());
    let mut p = Rt1176Pair::new(core(), core());
    let (a, b) = (&mut p.cm7.bus, &mut p.cm4.bus);
    let gpr = 0x400e_4000;
    assert_eq!(a.read_u32(gpr).unwrap(), 0x18);
    a.write_u32(gpr + 20, 0xffff_0004).unwrap();
    b.write_u32(gpr + 108, 3).unwrap();
    assert_eq!(b.read_u32(gpr + 20).unwrap(), 4);
    assert_eq!(a.read_u32(gpr + 108).unwrap(), 1);
    assert_eq!(a.read_u32(gpr + 104).unwrap(), 0);
}

#[test]
fn imxrt1176_mu_console_clock_access() {
    use labwired_core::peripherals::imxrt::lpuart::ImxrtLpuart;
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    ImxrtLpuart::new(24_000_000).connect_rt1176_console(&mut a, &mut b);
    let ctrl = 0x4007_c018;
    let gate = 0x40cc_6ac0;
    a.write_u32(ctrl, 1 << 19).unwrap();
    b.write_u32(gate, 0).unwrap();
    assert_eq!(a.read_u32(ctrl).unwrap(), 0);
    a.write_u32(ctrl, 0).unwrap();
    a.write_u32(gate, 1).unwrap();
    assert_eq!(b.read_u32(gate + 16).unwrap(), 1);
    assert_eq!(a.read_u32(ctrl).unwrap(), 1 << 19);
}
