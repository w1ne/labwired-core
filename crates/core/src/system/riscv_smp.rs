// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Two-hart RISC-V SMP composition: two harts, one CLIC per hart, the
//! per-core interrupt matrices, the cross-core doorbells and the core-1
//! release gate over one shared bus.
//!
//! The harts run on [`Machine`]'s existing dual-core path
//! (`Machine::with_secondary_cpu`, the one the dual Xtensa ESP32-S3 uses):
//! hart 0 then hart 1 per machine step, one instruction each, so a run is
//! deterministic. Hart 1 starts held in reset and leaves it when its gate
//! peripheral reports the release (`APPCPU_RESET_RELEASED`), then runs from
//! its reset vector (or from `APPCPU_BOOT_ADDR` when the frontend sets
//! `Machine::secondary_awaits_boot_addr`).

use crate::bus::SystemBus;
use crate::cpu::riscv::clic::ClicParams;
use crate::cpu::riscv::smp::SharedReservations;
use crate::cpu::riscv::RiscVCoreProfile;
use crate::cpu::RiscV;
use crate::peripherals::esp32s3::core1_control::Esp32s3Core1Control;
use crate::peripherals::esp32s3::crosscore_ipi::Esp32s3CrossCoreIpi;
use crate::peripherals::esp32s3::intmatrix::Esp32s3IntMatrix;
use crate::Machine;

/// Where a dual-hart RISC-V SoC puts its interrupt and core-control blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiscvSmpLayout {
    pub profile: RiscVCoreProfile,
    pub clic: ClicParams,
    /// `INTERRUPT_CORE0` base; `INTERRUPT_CORE1` is at +0x800.
    pub intmatrix_base: u64,
    /// `CPU_INT_FROM_CPU_0..3` doorbell block (4 words).
    pub from_cpu_base: u64,
    /// The core-1 clock/reset control word.
    pub core1_gate_base: u64,
    /// Where a hart starts when it leaves reset.
    pub reset_vector: u32,
}

impl RiscvSmpLayout {
    /// ESP32-S31 (IDF v6.2 `soc/esp32s31/register/soc/reg_base.h`):
    /// `DR_REG_INTR0_BASE` 0x2058_5000, `DR_REG_HP_SYS_BASE` 0x2058_6000
    /// (+0x10 `HP_SYSTEM_CPU_INT_FROM_CPU_0_REG`), `DR_REG_HP_SYS_CLKRST_BASE`
    /// 0x2058_7000 (+0x20 `HP_SYS_CLKRST_HPCORE1_CTRL0_REG`), and the ROM
    /// entry 0x2F80_0000 (`esp32s31_rev0_rom.elf`).
    pub const ESP32S31: Self = Self {
        profile: RiscVCoreProfile::EspressifHp,
        clic: ClicParams::ESP32S31,
        intmatrix_base: 0x2058_5000,
        from_cpu_base: 0x2058_6010,
        core1_gate_base: 0x2058_7020,
        reset_vector: 0x2F80_0000,
    };
}

fn hart(
    layout: &RiscvSmpLayout,
    id: u32,
    reservations: &std::sync::Arc<SharedReservations>,
) -> RiscV {
    let mut cpu = RiscV::new_for(layout.profile);
    cpu.attach_clic(layout.clic);
    cpu.attach_smp(id, reservations.clone());
    cpu.pc = layout.reset_vector;
    cpu.reset_vector = layout.reset_vector;
    cpu
}

/// Compose the two-hart machine over `bus`: map both interrupt-matrix
/// halves, the doorbells and the core-1 gate, then attach hart 0 (running)
/// and hart 1 (held in reset), each with its own CLIC (linked through the
/// peer window) and the shared reservation set.
pub fn build_riscv_smp_machine(bus: SystemBus, layout: &RiscvSmpLayout) -> Machine<RiscV> {
    compose(bus, layout, std::convert::identity)
}

/// Select the S31 composition in both concrete and type-erased frontends.
pub fn machine_for_chip<C: crate::Cpu>(
    cpu: C,
    bus: SystemBus,
    name: &str,
    wrap: impl Fn(RiscV) -> C,
) -> Machine<C> {
    if name.eq_ignore_ascii_case("esp32s31") {
        compose(bus, &RiscvSmpLayout::ESP32S31, wrap)
    } else {
        Machine::new(cpu, bus)
    }
}

fn compose<C: crate::Cpu>(
    mut bus: SystemBus,
    layout: &RiscvSmpLayout,
    wrap: impl Fn(RiscV) -> C,
) -> Machine<C> {
    bus.add_peripheral(
        "interrupt_core0_1",
        layout.intmatrix_base,
        0x1000,
        None,
        Box::new(Esp32s3IntMatrix::new_esp32s31()),
    );
    bus.add_peripheral(
        "cpu_int_from_cpu",
        layout.from_cpu_base,
        0x10,
        None,
        Box::new(Esp32s3CrossCoreIpi::new_esp32s31()),
    );
    bus.add_peripheral(
        "hpcore1_ctrl0",
        layout.core1_gate_base,
        4,
        None,
        Box::new(Esp32s3Core1Control::new_esp32s31()),
    );
    let reservations = SharedReservations::new(2);
    let mut hart0 = hart(layout, 0, &reservations);
    let mut hart1 = hart(layout, 1, &reservations);
    hart0.link_clic_peer(&mut hart1);
    hart1.halted = true;
    let mut machine = Machine::new(wrap(hart0), bus).with_secondary_cpu(wrap(hart1));
    machine.config.batch_mode_enabled = false;
    machine
}

#[cfg(test)]
#[path = "riscv_smp_tests.rs"]
mod tests;
