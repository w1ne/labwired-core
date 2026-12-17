// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Two-hart ESP32-S31 composition on `Machine`'s dual-core path: hart IDs,
//! core-1 reset release, cross-core interrupts through the per-core matrix
//! halves, the shared LR/SC reservation, and deterministic step order.

use super::*;
use crate::Bus;

const NOP: u32 = 0x0000_0013;
/// Hart 1's code starts here; hart 0's at 0.
const HART1_PC: u32 = 0x400;
/// The handler is part of the NOP sled.
const HANDLER: u32 = 0x600;
const RAM: u32 = 0x2000_0000;
const S31: RiscvSmpLayout = RiscvSmpLayout::ESP32S31;

fn r(op: u32, f3: u32, rd: u32, rs1: u32, rs2: u32, f7: u32) -> u32 {
    f7 << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | rd << 7 | op
}
fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    r(0x13, 0, rd, rs1, 0, 0) | ((imm as u32) & 0xFFF) << 20
}
fn sw(rs2: u32, rs1: u32, imm: u32) -> u32 {
    r(0x23, 2, imm & 0x1F, rs1, rs2, imm >> 5)
}
fn csrr_mhartid(rd: u32) -> u32 {
    0xF14 << 20 | 2 << 12 | rd << 7 | 0x73
}
fn lr_w(rd: u32, rs1: u32) -> u32 {
    r(0x2F, 2, rd, rs1, 0, 0b00010 << 2)
}
fn sc_w(rd: u32, rs1: u32, rs2: u32) -> u32 {
    r(0x2F, 2, rd, rs1, rs2, 0b00011 << 2)
}
fn amoswap_w(rd: u32, rs1: u32, rs2: u32) -> u32 {
    r(0x2F, 2, rd, rs1, rs2, 0b00001 << 2)
}
fn lw(rd: u32, rs1: u32, imm: u32) -> u32 {
    r(0x03, 2, rd, rs1, 0, 0) | imm << 20
}
fn lui(rd: u32, addr: u32) -> u32 {
    r(0x37, 0, rd, 0, 0, 0) | (addr & !0xFFF)
}
/// `jal x0, off`.
fn j(off: i32) -> u32 {
    let o = off as u32;
    (o & 0x10_0000) << 11 | (o & 0x7FE) << 20 | (o & 0x800) << 9 | (o & 0xF_F000) | 0x6F
}
const WFI: u32 = 0x1050_0073;

/// The S31 two-hart machine with `hart0` at 0 and `hart1` at `HART1_PC`.
fn machine(hart0: &[u32], hart1: &[u32]) -> Machine<RiscV> {
    let mut bus = SystemBus::new();
    // NOP sled everywhere, so a hart that finishes its code keeps retiring.
    let mut flash = NOP.to_le_bytes().repeat(0x200);
    for (base, code) in [(0, hart0), (HART1_PC as usize, hart1)] {
        for (i, w) in code.iter().enumerate() {
            flash[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    bus.flash.data = flash;
    let mut m = build_riscv_smp_machine(bus, &S31);
    m.cpu.pc = 0;
    m.cpu_secondary.as_mut().unwrap().pc = HART1_PC;
    m
}

fn hart1(m: &mut Machine<RiscV>) -> &mut RiscV {
    m.cpu_secondary.as_mut().unwrap()
}

/// Arm a hart's CLIC for CLIC ID `id` at level 1 with `mtvec = HANDLER`.
fn arm_clic(cpu: &mut RiscV, id: u32) {
    cpu.mtvec = HANDLER | 3;
    cpu.mstatus = 1 << 3;
    let clic = cpu.clic.as_mut().unwrap();
    clic.write(clic.params().ctrl_offset + 4 * id, 4, 1 << 29 | 1 << 8);
}

fn run(m: &mut Machine<RiscV>, steps: usize) {
    for _ in 0..steps {
        m.step().unwrap();
    }
}

#[test]
fn hart1_stays_in_reset_until_hpcore1_ctrl0_releases_it() {
    let gate = S31.core1_gate_base as u32;
    let mut m = machine(
        &[
            r(0x37, 0, 5, 0, 0, 0) | (gate & !0xFFF), // lui x5, 0x20587
            addi(6, 0, 0b110),                        // CPU_CLK_EN | GLOBAL_RST_EN
            sw(6, 5, gate & 0xFFF),
            NOP,
            NOP,
            addi(6, 0, 0b010), // reset released
            sw(6, 5, gate & 0xFFF),
        ],
        &[csrr_mhartid(7), NOP, NOP],
    );
    hart1(&mut m).x[7] = 0xDEAD;
    run(&mut m, 5);
    let h1 = hart1(&mut m);
    assert!(h1.halted, "clock on but still in reset");
    assert_eq!(
        (h1.pc, h1.x[7]),
        (HART1_PC, 0xDEAD),
        "a parked hart retires nothing"
    );

    run(&mut m, 3);
    let h1 = hart1(&mut m);
    assert!(!h1.halted, "released once GLOBAL_RST_EN clears");
    assert_ne!(h1.pc, HART1_PC, "hart 1 runs from its reset vector");
    assert_eq!(h1.x[7], 1, "mhartid reads 1 on hart 1");
}

#[test]
fn mhartid_reads_0_and_1() {
    let mut m = machine(&[csrr_mhartid(7)], &[csrr_mhartid(7)]);
    m.cpu.x[7] = 0xFF;
    hart1(&mut m).halted = false;
    run(&mut m, 1);
    assert_eq!(m.cpu.x[7], 0);
    assert_eq!(hart1(&mut m).x[7], 1);
}

/// Hart 0 rings `HP_SYSTEM_CPU_INT_FROM_CPU_1` (source 66) and the source is
/// bound in the `INTERRUPT_CORE1` (`routed_core = 1`) or `INTERRUPT_CORE0`
/// (`routed_core = 0`) half to CLIC ID 20. Return each hart's `mcause`
/// afterwards (0 = no trap taken).
fn ring_from_cpu_1(routed_core: u64) -> (u32, u32) {
    let doorbell = S31.from_cpu_base as u32 + 4;
    let mut m = machine(
        &[
            r(0x37, 0, 5, 0, 0, 0) | (doorbell & !0xFFF),
            addi(6, 0, 1),
            sw(6, 5, doorbell & 0xFFF),
            NOP,
            NOP,
            NOP,
        ],
        &[NOP; 8],
    );
    // intr_matrix_route(66, 4) on the routed core: MAP = 4 + 16.
    m.bus
        .write_u32(S31.intmatrix_base + 0x800 * routed_core + 66 * 4, 20)
        .unwrap();
    arm_clic(&mut m.cpu, 20);
    let h1 = hart1(&mut m);
    h1.halted = false;
    arm_clic(h1, 20);
    run(&mut m, 6);
    (m.cpu.mcause, hart1(&mut m).mcause)
}

/// `mcause` of a CLIC interrupt 20 taken from level 0.
const TOOK_ID20: u32 = 0x8000_0000 | 20;

#[test]
fn ipi_from_hart0_reaches_hart1_handler() {
    assert_eq!(ring_from_cpu_1(1), (0, TOOK_ID20), "only hart 1 takes it");
}

/// Hart 1 idles in a `wfi` loop; hart 0's `FROM_CPU_INTR1` doorbell wakes it
/// and its handler runs (stores a marker), not before.
#[test]
fn ipi_wakes_hart1_from_wfi_and_runs_its_handler() {
    let doorbell = S31.from_cpu_base as u32 + 4;
    let mut hart0 = vec![NOP; 8];
    hart0.extend([lui(5, doorbell), addi(6, 0, 1), sw(6, 5, doorbell & 0xFFF)]);
    let mut m = machine(&hart0, &[WFI, j(-4)]);
    // Hart 1's handler: store 0x77 to RAM, then spin.
    let handler = [addi(6, 0, 0x77), sw(6, 10, 0), j(0)];
    for (i, w) in handler.iter().enumerate() {
        let at = HANDLER as usize + i * 4;
        m.bus.flash.data[at..at + 4].copy_from_slice(&w.to_le_bytes());
    }
    m.bus
        .write_u32(S31.intmatrix_base + 0x800 + 66 * 4, 20)
        .unwrap();
    let h1 = hart1(&mut m);
    h1.halted = false;
    h1.x[10] = RAM;
    arm_clic(h1, 20);

    run(&mut m, 8);
    let h1 = hart1(&mut m);
    assert!(
        [HART1_PC, HART1_PC + 4].contains(&h1.pc) && h1.mcause == 0,
        "no doorbell: hart 1 stays in its wfi loop (pc={:#x})",
        h1.pc
    );
    assert_eq!(m.bus.read_u32(u64::from(RAM)).unwrap(), 0);

    run(&mut m, 6);
    assert_eq!(hart1(&mut m).mcause, TOOK_ID20, "the doorbell woke hart 1");
    assert_eq!(
        m.bus.read_u32(u64::from(RAM)).unwrap(),
        0x77,
        "hart 1's handler ran"
    );
    assert_eq!(m.cpu.mcause, 0, "hart 0 is not interrupted");
}

/// A peripheral that holds one interrupt-matrix source asserted.
#[derive(Debug)]
struct LevelSource(u32);

impl crate::Peripheral for LevelSource {
    fn read(&self, _offset: u64) -> crate::SimResult<u8> {
        Ok(0)
    }
    fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
        Ok(())
    }
    fn tick(&mut self) -> crate::PeripheralTickResult {
        crate::PeripheralTickResult {
            explicit_irqs: Some(vec![self.0]),
            ..Default::default()
        }
    }
}

/// The S31 matrix has 169 sources: one above 127 must reach the hart it is
/// routed to through the bus aggregation and show in `INT_STATUS_REG_4`.
#[test]
fn source_above_127_reaches_hart1_and_int_status_4() {
    const SOURCE: u32 = 150;
    let mut m = machine(&[NOP; 4], &[NOP; 4]);
    m.bus.add_peripheral(
        "level_source",
        0x2060_0000,
        0x10,
        None,
        Box::new(LevelSource(SOURCE)),
    );
    m.bus
        .write_u32(S31.intmatrix_base + 0x800 + u64::from(SOURCE) * 4, 20)
        .unwrap();
    let h1 = hart1(&mut m);
    h1.halted = false;
    arm_clic(h1, 20);
    run(&mut m, 4);
    assert_eq!(
        hart1(&mut m).mcause,
        TOOK_ID20,
        "source 150 routed to hart 1"
    );
    assert_eq!(m.cpu.mcause, 0, "not routed on core 0");
    assert_eq!(
        m.bus.read_u32(S31.intmatrix_base + 0x2A8 + 16).unwrap(),
        1 << (SOURCE - 128),
        "INT_STATUS_REG_4 shows the source"
    );
}

/// Hart 0 releases hart 1 through `HPCORE1_CTRL0`, then writes 1 and 2 to a
/// shared word; hart 1 copies the word it sees first. The release takes
/// effect after the releasing store whether the machine is stepped or run
/// in batches, so both see the same word.
#[test]
fn hart1_release_is_the_same_stepped_and_batched() {
    let gate = S31.core1_gate_base as u32;
    let outcome = |batched: bool| {
        let mut m = machine(
            &[
                lui(5, gate),
                addi(6, 0, 0b110), // CPU_CLK_EN | GLOBAL_RST_EN
                sw(6, 5, gate & 0xFFF),
                addi(6, 0, 0b010), // reset released
                sw(6, 5, gate & 0xFFF),
                addi(7, 0, 1),
                sw(7, 10, 0),
                addi(7, 0, 2),
                sw(7, 10, 0),
            ],
            &[lw(8, 10, 0), sw(8, 10, 4)],
        );
        m.cpu.x[10] = RAM;
        hart1(&mut m).x[10] = RAM;
        if batched {
            m.advance(crate::AdvanceRequest::run(Some(20))).unwrap();
        } else {
            run(&mut m, 20);
        }
        let seen = m.bus.read_u32(u64::from(RAM) + 4).unwrap();
        (seen, m.cpu.pc, hart1(&mut m).pc)
    };
    let stepped = outcome(false);
    assert_eq!(stepped.0, 0, "hart 1 reads before hart 0's next store");
    assert_eq!(outcome(true), stepped, "batched run matches stepped");
}

/// Each hart reaches the other's CLIC at `DUALCORE_CLIC_CTRL_OFF`:
/// `INTERRUPT_OTHER_CORE_INT_THRESH_REG` and the peer's `CLIC_INT_CTRL_REG`.
#[test]
fn peer_clic_window_reaches_the_other_hart() {
    let peer = S31.clic.base + S31.clic.peer_offset;
    let ctrl20 = S31.clic.ctrl_offset + 4 * 20;
    let ie20 = peer + ctrl20 + 1;
    let sb = |rs2: u32, rs1: u32, imm: u32| r(0x23, 0, imm & 0x1F, rs1, rs2, imm >> 5);
    let mut m = machine(
        &[
            lui(5, peer),
            addi(6, 0, 0x7F),
            sb(6, 5, 0x8 + 3), // peer CLIC_INT_THRESH_REG[31:24] <- 0x7F
            lui(9, ie20),
            addi(6, 0, 1),
            sb(6, 9, ie20 & 0xFFF), // peer BYTE_CLIC_INT_IE_REG(20) <- 1
            lw(7, 5, 0x8),          // read back the peer THRESH word
        ],
        &[NOP; 8],
    );
    run(&mut m, 7);
    assert_eq!(m.cpu.x[7], 0x7F << 24, "peer THRESH reads back");
    let own = m.cpu.clic.as_ref().unwrap();
    assert_eq!(own.read(ctrl20 + 1, 1), 0, "hart 0's own IE(20) untouched");
    assert_eq!(own.mintthresh(), 0, "hart 0's own mintthresh untouched");
    let clic = hart1(&mut m).clic.as_ref().unwrap();
    assert_eq!(clic.mintthresh(), 0x7F, "hart 1's mintthresh");
    assert_eq!(clic.read(ctrl20 + 1, 1), 1, "hart 1's IE(20) set by hart 0");
}

#[test]
fn source_routed_in_core0_matrix_does_not_fire_on_hart1() {
    assert_eq!(ring_from_cpu_1(0), (TOOK_ID20, 0), "only hart 0 takes it");
}

/// Hart 0: `lr.w`, NOP, `sc.w` on `RAM`; hart 1 stores to `RAM + hart1_off`
/// in the first step. Return hart 0's `sc.w` result (0 = success).
fn sc_after_hart1_store(hart1_off: i32) -> u32 {
    let mut m = machine(&[lr_w(5, 10), NOP, sc_w(6, 10, 7)], &[sw(0, 10, 0)]);
    m.cpu.x[10] = RAM;
    m.cpu.x[7] = 0x55;
    let h1 = hart1(&mut m);
    h1.halted = false;
    h1.x[10] = RAM.wrapping_add(hart1_off as u32);
    run(&mut m, 3);
    m.cpu.x[6]
}

#[test]
fn store_by_other_hart_breaks_reservation() {
    assert_eq!(
        sc_after_hart1_store(0),
        1,
        "hart 1's store to the word fails hart 0's sc.w"
    );
    assert_eq!(
        sc_after_hart1_store(2),
        1,
        "any overlapping byte address counts"
    );
    assert_eq!(
        sc_after_hart1_store(8),
        0,
        "control: a store elsewhere keeps it"
    );
}

#[test]
fn two_runs_retire_the_same_interleaving() {
    // Both harts swap into the same word in the same machine step: hart 0
    // retires first, so hart 1 reads hart 0's value and wins the word.
    let trace = || {
        let mut m = machine(&[amoswap_w(5, 10, 6), NOP], &[amoswap_w(5, 10, 6), NOP]);
        m.cpu.x[10] = RAM;
        m.cpu.x[6] = 1;
        let h1 = hart1(&mut m);
        h1.halted = false;
        h1.x[10] = RAM;
        h1.x[6] = 2;
        let mut pcs = Vec::new();
        for _ in 0..2 {
            m.step().unwrap();
            pcs.push((m.cpu.pc, hart1(&mut m).pc, m.total_cycles));
        }
        let word = m.bus.read_u32(u64::from(RAM)).unwrap();
        (pcs, word, m.cpu.x[5], hart1(&mut m).x[5])
    };
    let first = trace();
    assert_eq!(first, trace(), "identical runs, identical trace");
    assert_eq!((first.1, first.2, first.3), (2, 0, 1), "hart 0 then hart 1");
}
