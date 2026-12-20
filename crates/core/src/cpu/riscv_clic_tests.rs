// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! CLIC arbitration, threshold, hardware vectoring, nesting and `mret` on an
//! `EspressifHp` hart with the ESP32-S31 CLIC attached. Interrupt-matrix
//! lines are driven through `SystemBus::pending_cpu_irqs`, the input the
//! hart samples.

use super::clic::ClicParams;
use super::*;

const NOP: u32 = 0x0000_0013;
const MRET: u32 = 0x3020_0073;
/// `csrrsi x0, mstatus, 8` (set MIE).
const SET_MIE: u32 = 0x3004_6073;
const HANDLER: u32 = 0x100;
const CTRL: u32 = 0x1080_1000;

fn csrr(rd: u32, csr: u32) -> u32 {
    csr << 20 | 2 << 12 | rd << 7 | 0x73
}

fn csrw(csr: u32, rs1: u32) -> u32 {
    csr << 20 | rs1 << 15 | 1 << 12 | 0x73
}

/// A CLIC hart in CLIC mode (`mtvec = HANDLER | 3`) with MIE set, running
/// `code` from address 0; `HANDLER` holds NOPs then `MRET`.
fn clic_hart(code: &[u32]) -> (RiscV, crate::bus::SystemBus) {
    let mut flash = vec![0u8; 0x200];
    for (i, w) in code.iter().enumerate() {
        flash[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    for (i, w) in [NOP, NOP, MRET].iter().enumerate() {
        let at = HANDLER as usize + i * 4;
        flash[at..at + 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut bus = crate::bus::SystemBus::new();
    bus.flash.data = flash;
    let mut cpu = RiscV::new_for(RiscVCoreProfile::EspressifHp);
    cpu.attach_clic(ClicParams::ESP32S31);
    cpu.mtvec = HANDLER | 3;
    cpu.mstatus = 1 << 3;
    (cpu, bus)
}

fn step(cpu: &mut RiscV, bus: &mut crate::bus::SystemBus) {
    cpu.step(bus, &[], &crate::SimulationConfig::default())
        .unwrap();
}

/// Program CLIC ID `id` as `CLIC_INT_CTRL_REG(id)`: CTL = `level << 5`,
/// ATTR, IE.
fn program(
    cpu: &mut RiscV,
    bus: &mut crate::bus::SystemBus,
    id: u32,
    ie: bool,
    attr: u8,
    level: u8,
) {
    let word = u32::from(level) << 29 | u32::from(attr) << 16 | u32::from(ie) << 8;
    cpu.store(bus, CTRL + 4 * id, 4, word).unwrap();
}

/// Drive the interrupt-matrix line of CLIC ID `id` (16..47) on hart 0.
fn line(bus: &mut crate::bus::SystemBus, ids: &[u32]) {
    bus.pending_cpu_irqs[0] = ids.iter().fold(0, |m, id| m | 1 << (id - 16));
}

fn mil(cpu: &RiscV) -> u32 {
    cpu.read_csr(0xFB1).unwrap() >> 24
}

/// The 8-bit level byte of `level` (3 level bits, low bits read 1).
fn lvl(level: u32) -> u32 {
    level << 5 | 0x1F
}

#[test]
fn arbitration_takes_highest_level_then_highest_id() {
    let (mut cpu, mut bus) = clic_hart(&[NOP]);
    program(&mut cpu, &mut bus, 17, true, 0, 2);
    program(&mut cpu, &mut bus, 18, true, 0, 5);
    program(&mut cpu, &mut bus, 19, true, 0, 5);
    line(&mut bus, &[17, 18, 19]);

    step(&mut cpu, &mut bus);

    assert_eq!(cpu.pc, HANDLER, "non-vectored: mtvec base");
    assert_eq!(cpu.mepc, 4, "mepc is the next instruction");
    assert_eq!(
        cpu.mcause & 0x8000_0FFF,
        0x8000_0000 | 19,
        "tie broken by larger ID"
    );
    assert_eq!(mil(&cpu), lvl(5));
    assert_eq!(cpu.mstatus & (1 << 3), 0, "MIE cleared on entry");
}

#[test]
fn masked_or_disabled_interrupt_does_not_fire() {
    // Negative controls: pending with IE = 0, and enabled with MIE = 0.
    let (mut cpu, mut bus) = clic_hart(&[NOP, NOP]);
    program(&mut cpu, &mut bus, 20, false, 0, 7);
    line(&mut bus, &[20]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 4, "IE = 0 must not trap");

    program(&mut cpu, &mut bus, 20, true, 0, 7);
    cpu.mstatus = 0;
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 8, "MIE = 0 must not trap");
    assert_eq!(mil(&cpu), 0);
}

#[test]
fn level_at_or_below_threshold_does_not_fire() {
    let (mut cpu, mut bus) = clic_hart(&[NOP, NOP]);
    // esprv_intc_int_set_threshold(3): (3 << 5) | 0x1F.
    cpu.write_csr(0x347, lvl(3));
    program(&mut cpu, &mut bus, 21, true, 0, 3);
    line(&mut bus, &[21]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 4, "level == threshold must not trap");

    program(&mut cpu, &mut bus, 21, true, 0, 4);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, HANDLER, "level above threshold traps");
    // CLIC_INT_THRESH_REG[31:24] is the same threshold.
    assert_eq!(cpu.load(&mut bus, 0x1080_0008, 4).unwrap(), lvl(3) << 24);
}

#[test]
fn shv_interrupt_vectors_through_mtvt_and_acks_its_edge() {
    let (mut cpu, mut bus) = clic_hart(&[NOP, NOP]);
    let mtvt = 0x2000_0000;
    cpu.write_csr(0x307, mtvt);
    bus.write_u32(u64::from(mtvt + 4 * 40), 0x1C1).unwrap(); // bit 0 dropped
                                                             // SHV + rising edge (esprv_intc_int_set_type(.., 1) sets TRIG = 0b01).
    program(&mut cpu, &mut bus, 40, true, 0b011, 1);
    line(&mut bus, &[40]);

    step(&mut cpu, &mut bus);

    assert_eq!(cpu.pc, 0x1C0, "handler address from mtvt + 4 * id");
    assert_eq!(cpu.mcause & 0xFFF, 40);
    assert_eq!(
        cpu.load(&mut bus, CTRL + 4 * 40, 1).unwrap(),
        0,
        "hardware vectoring clears the edge latch"
    );
}

#[test]
fn edge_latch_holds_until_software_ack() {
    let (mut cpu, mut bus) = clic_hart(&[NOP, NOP, NOP]);
    program(&mut cpu, &mut bus, 30, false, 0b010, 1); // rising edge, IE = 0
    line(&mut bus, &[30]);
    step(&mut cpu, &mut bus);
    line(&mut bus, &[]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.load(&mut bus, CTRL + 4 * 30, 1).unwrap(), 1, "latched");
    // rv_utils_intr_edge_ack: clear IP.
    cpu.store(&mut bus, CTRL + 4 * 30, 1, 0).unwrap();
    assert_eq!(cpu.load(&mut bus, CTRL + 4 * 30, 1).unwrap(), 0);
    // A level-triggered IP follows the line and ignores software writes.
    program(&mut cpu, &mut bus, 31, false, 0, 1);
    cpu.store(&mut bus, CTRL + 4 * 31, 1, 1).unwrap();
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.load(&mut bus, CTRL + 4 * 31, 1).unwrap(), 0);
}

#[test]
fn hardware_nesting_and_mret_restore_mil() {
    let (mut cpu, mut bus) = clic_hart(&[NOP]);
    // The handler re-enables MIE first, as IDF's nested-interrupt path does.
    bus.flash.data[HANDLER as usize..HANDLER as usize + 4].copy_from_slice(&SET_MIE.to_le_bytes());
    program(&mut cpu, &mut bus, 17, true, 0, 2);
    program(&mut cpu, &mut bus, 22, true, 0, 6);
    line(&mut bus, &[17]);
    step(&mut cpu, &mut bus); // NOP, then take 17
    assert_eq!((cpu.pc, mil(&cpu)), (HANDLER, lvl(2)));

    // A pending interrupt at the same level does not preempt.
    program(&mut cpu, &mut bus, 23, true, 0, 2);
    line(&mut bus, &[17, 23]);
    step(&mut cpu, &mut bus); // csrsi mstatus, MIE
    assert_eq!(cpu.pc, HANDLER + 4, "equal level 2 is not taken");
    assert_eq!(cpu.mcause & 0xFFF, 17);
    assert_ne!(
        cpu.mstatus & (1 << 3),
        0,
        "MIE is set, so only the level blocks it"
    );

    // A higher level does.
    cpu.pc = HANDLER;
    line(&mut bus, &[17, 23, 22]);
    step(&mut cpu, &mut bus); // csrsi mstatus, MIE; then take 22
    assert_eq!(cpu.mcause & 0xFFF, 22, "level 6 preempts level 2");
    assert_eq!(mil(&cpu), lvl(6));
    let mcause = cpu.read_csr(0x342).unwrap();
    assert_eq!(
        (mcause >> 16) & 0xFF,
        lvl(2),
        "mcause.mpil saves the outer level"
    );
    assert_eq!((mcause >> 27) & 1, 1, "mcause.mpie mirrors mstatus.MPIE");
    assert_eq!((mcause >> 28) & 3, 3, "mcause.mpp mirrors mstatus.MPP");

    line(&mut bus, &[]);
    cpu.pc = HANDLER + 8; // MRET
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, HANDLER + 4, "back in the outer handler");
    assert_eq!(mil(&cpu), lvl(2), "mret restores mil from mpil");
    assert_ne!(cpu.mstatus & (1 << 3), 0, "MIE restored from MPIE");

    // Writing mcause in CLIC mode writes mpil and the mstatus aliases.
    cpu.write_csr(0x342, 0x8000_0011);
    assert_eq!(cpu.mstatus & (1 << 7), 0, "mpie alias cleared mstatus.MPIE");
    cpu.pc = HANDLER + 8;
    step(&mut cpu, &mut bus);
    assert_eq!(mil(&cpu), 0, "outer mret returns to level 0");
}

/// `mret` that lowers `mil` below a pending interrupt's level traps before
/// the instruction at the return PC retires: its store must not happen.
#[test]
fn mret_takes_newly_eligible_interrupt_before_the_return_pc() {
    const RAM: u32 = 0x2000_0000;
    // 0: NOP (then level-6 ID 22 is taken, mepc = 4); 4: sw x6, 0(x10).
    let (mut cpu, mut bus) = clic_hart(&[NOP, 0x0065_2023]);
    cpu.x[10] = RAM;
    cpu.x[6] = 0x55;
    program(&mut cpu, &mut bus, 17, true, 0, 2);
    program(&mut cpu, &mut bus, 22, true, 0, 6);
    line(&mut bus, &[22]);
    step(&mut cpu, &mut bus);
    assert_eq!((cpu.pc, cpu.mepc, mil(&cpu)), (HANDLER, 4, lvl(6)));

    // In the level-6 handler a level-2 interrupt becomes pending; it waits.
    line(&mut bus, &[17]);
    cpu.pc = HANDLER + 8; // MRET
    step(&mut cpu, &mut bus);

    assert_eq!(cpu.mcause & 0xFFF, 17, "level 2 taken at the mret");
    assert_eq!((cpu.pc, cpu.mepc), (HANDLER, 4), "mepc is the return PC");
    assert_eq!(mil(&cpu), lvl(2));
    assert_eq!(
        cpu.load(&mut bus, RAM, 4).unwrap(),
        0,
        "the store at the return PC has not run"
    );
}

#[test]
fn clic_mmio_follows_espressif_layout() {
    let (mut cpu, mut bus) = clic_hart(&[]);
    // CLIC_INT_INFO: NUM_INT 48, CTLBITS 3; CLIC_INT_CONFIG: NVBITS 1.
    assert_eq!(cpu.load(&mut bus, 0x1080_0004, 4).unwrap(), 48 | 3 << 21);
    assert_eq!(cpu.load(&mut bus, 0x1080_0000, 4).unwrap() & 1, 1);
    // CTL resets to 0x1F and ATTR.MODE reads 0b11.
    assert_eq!(cpu.load(&mut bus, CTRL + 4 * 47, 4).unwrap(), 0x1FC0_0000);
    // Outside the modeled registers the bus answers, and nothing is mapped
    // there. A hart with no linked peer has no peer window either.
    assert!(cpu.load(&mut bus, 0x1080_000C, 4).is_err());
    assert!(cpu.load(&mut bus, CTRL + 4 * 48, 4).is_err());
    assert!(cpu.load(&mut bus, 0x1081_0008, 4).is_err());
}

#[test]
fn mintstatus_is_read_only_and_clic_csrs_need_a_clic() {
    let (mut cpu, mut bus) = clic_hart(&[csrw(0xFB1, 5)]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.mcause & 0xFFF, 2, "write to mintstatus is illegal");

    // Profiles without a CLIC keep trapping on the CLIC CSRs.
    for profile in [RiscVCoreProfile::Esp32C3, RiscVCoreProfile::EspressifHp] {
        let mut bus = crate::bus::SystemBus::new();
        bus.flash.data = csrr(7, 0x307).to_le_bytes().to_vec();
        let mut cpu = RiscV::new_for(profile);
        cpu.mtvec = 0x100;
        step(&mut cpu, &mut bus);
        assert_eq!((cpu.pc, cpu.mcause), (0x100, 2), "profile={profile:?}");
    }
}

const WFI: u32 = 0x1050_0073;

#[test]
fn idle_clic_wfi_samples_before_resuming() {
    let (mut cpu, mut bus) = clic_hart(&[WFI, 0x0010_0093]); // addi x1,x0,1
    program(&mut cpu, &mut bus, 17, true, 2, 3);
    step(&mut cpu, &mut bus);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 4);
    assert_eq!(cpu.idle_fast_forward_budget(&bus), Some(u64::MAX));
    line(&mut bus, &[17]);
    assert_eq!(cpu.idle_fast_forward_budget(&bus), None);
    step(&mut cpu, &mut bus);
    assert_eq!((cpu.pc, cpu.mepc, cpu.x[1]), (HANDLER, 4, 0));
    assert_eq!(cpu.idle_fast_forward_budget(&bus), None);
}

#[test]
fn idle_clic_irq_on_wfi_does_not_park_handler() {
    let (mut cpu, mut bus) = clic_hart(&[WFI]);
    program(&mut cpu, &mut bus, 17, true, 0, 3);
    line(&mut bus, &[17]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, HANDLER);
    assert!(!cpu.waiting_for_interrupt);
}

#[test]
fn idle_clic_dual_wfi_matches_single_cycles_and_requires_both_harts() {
    use crate::DebugControl;
    for active in [false, true] {
        let run = |fast| {
            let (cpu, mut bus) = clic_hart(&[WFI, 0x0010_8093, 0xffdf_f06f]);
            let (mut other, _) = clic_hart(&[]);
            other.pc = if active { 4 } else { 0 };
            other.hart_id = 1;
            bus.legacy_walk_disabled = true;
            let mut m = crate::Machine::new(cpu, bus).with_secondary_cpu(other);
            m.config.idle_fast_forward_enabled = fast;
            m.run(Some(64)).unwrap();
            let sec = m.cpu_secondary.unwrap();
            (
                (
                    m.cpu.pc,
                    m.cpu.mtime,
                    m.cpu.x[1],
                    sec.pc,
                    sec.mtime,
                    sec.x[1],
                ),
                m.idle_fast_forward_cycles_skipped,
            )
        };
        let (reference, _) = run(false);
        let (result, skipped) = run(true);
        assert_eq!(reference, result);
        assert_eq!(result, (4, 64, 0, 4, 64, if active { 32 } else { 0 }));
        let can_skip = !active && crate::cycle_clock::event_scheduler_enabled();
        assert_eq!(skipped, if can_skip { 63 } else { 0 });
    }
}

#[test]
fn idle_clic_latches_masked_edges_and_rechecks_peer_enables() {
    let (mut cpu, mut bus) = clic_hart(&[WFI, NOP]);
    let (mut peer, _) = clic_hart(&[]);
    cpu.link_clic_peer(&mut peer);
    program(&mut cpu, &mut bus, 17, false, 2, 3);
    step(&mut cpu, &mut bus);
    for ids in [&[17][..], &[]] {
        line(&mut bus, ids);
        assert_eq!(cpu.idle_fast_forward_budget(&bus), None);
        step(&mut cpu, &mut bus);
        assert_eq!(cpu.pc, 4);
        assert_eq!(cpu.idle_fast_forward_budget(&bus), Some(u64::MAX));
    }
    let clic = peer.clic.as_mut().unwrap();
    let params = clic.params();
    clic.write(params.peer_offset + params.ctrl_offset + 17 * 4 + 1, 1, 1);
    assert_eq!(cpu.idle_fast_forward_budget(&bus), None);
    step(&mut cpu, &mut bus);
    assert_eq!((cpu.pc, cpu.mepc), (HANDLER, 4));
}
