// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::bus::SystemBus;
use crate::cpu::CortexM;
use crate::peripherals::dwt::Dwt;
use crate::peripherals::itm::Itm;
use crate::peripherals::nvic::{Nvic, NvicState};
use crate::peripherals::scb::{Scb, ScbFaultState, SharedScbState};
use crate::peripherals::systick::Systick;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// Process-wide default for ARMv7-M fault escalation, read once from
/// `LABWIRED_CORTEXM_FAULTS`.
///
/// **True unless the variable is explicitly set to `0` or `false`.** Fault
/// escalation is the default; the variable is the opt-*out* that keeps the
/// legacy #880 abort behaviour for a corpus that needs it, without a
/// per-call-site plumbing change to `configure_cortex_m`, which has ~150
/// callers. `CortexM::set_faults_enabled` remains the explicit per-core
/// override, and is what the in-tree guards use.
///
/// Hoisted into a `OnceLock` for the same reason `trace_insn_enabled` is: an
/// `std::env::var` call walks the environment, and `configure_cortex_m` runs on
/// every machine build.
///
/// The notice fires only on the opt-out: escalation-on is the default, so the
/// noteworthy event is a run that deliberately disabled it. Keeping the default
/// path silent also keeps lab `stderr` free of a per-run banner.
fn faults_enabled_default() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = matches!(
            std::env::var("LABWIRED_CORTEXM_FAULTS").as_deref(),
            Ok("0") | Ok("false")
        );
        if off {
            eprintln!("[cortex-m] ARMv7-M fault escalation DISABLED (LABWIRED_CORTEXM_FAULTS)");
        }
        !off
    })
}

pub fn configure_cortex_m(bus: &mut SystemBus) -> (CortexM, Arc<NvicState>) {
    let vtor = Arc::new(AtomicU32::new(0));
    let vectactive = Arc::new(AtomicU32::new(0));
    let shpr1 = Arc::new(AtomicU32::new(0));
    let shpr2 = Arc::new(AtomicU32::new(0));
    let shpr3 = Arc::new(AtomicU32::new(0));
    let systick_pending_live = Arc::new(AtomicBool::new(false));
    let pendsv_pending_live = Arc::new(AtomicBool::new(false));
    let priority_group = Arc::new(AtomicU32::new(0));
    let nvic_state = Arc::new(NvicState::default());
    // Shared SYSRESETREQ latch: the SCB sets it on an AIRCR write, the CPU's
    // batch loop stops on it, and `Machine::drain_scb_reset_request` clears it.
    // Without this the plan had to pin the CPU quantum to 1 on every
    // Cortex-M bus just to keep the reset boundary exact.
    let sysreset_signal = Arc::new(AtomicBool::new(false));
    // Shared ARMv7-M fault register file (SHCSR/CFSR/HFSR/BFAR) + the master
    // switch for fault escalation. Seeded from the process default: escalation
    // is ON unless `LABWIRED_CORTEXM_FAULTS` opts out; with it off the SCB does
    // not serve those offsets at all and the core keeps #880's abort contract.
    // `CortexM::set_faults_enabled` is the per-core override.
    let faults = Arc::new(ScbFaultState::new(faults_enabled_default()));
    faults.armv6m.store(bus.armv6m, Ordering::Relaxed);
    faults
        .priority_group_supported
        .store(!bus.armv6m && !bus.armv8m_baseline, Ordering::Relaxed);

    let mut cpu = CortexM::default();
    cpu.set_shared_vtor(vtor.clone());
    cpu.set_shared_vectactive(vectactive.clone());
    cpu.set_shared_shpr(shpr1.clone(), shpr2.clone(), shpr3.clone());
    cpu.set_shared_systick_pending(systick_pending_live.clone());
    cpu.set_shared_pendsv_pending(pendsv_pending_live.clone());
    cpu.set_shared_priority_group(priority_group.clone());
    cpu.set_shared_nvic_state(nvic_state.clone());
    cpu.set_shared_sysreset_signal(sysreset_signal.clone());
    cpu.set_shared_faults(faults.clone());
    // A core with the FP extension (`cortex_m_fpu` at 0xE000_EF30) tracks
    // CONTROL.FPCA and stacks extended frames; every other core keeps the
    // basic frame.
    let fp_context = bus
        .peripherals
        .iter()
        .find_map(|p| p.dev.fp_context_state());
    let cpacr = fp_context.as_ref().map(|_| Arc::new(AtomicU32::new(0)));
    if let Some(fp) = fp_context {
        cpu.set_shared_fp_context(fp);
    }
    if let Some(cpacr) = &cpacr {
        cpu.set_shared_cpacr(cpacr.clone());
    }
    // An Armv8-M chip that declares the PMSAv8 MPU (`armv8m_mpu` at
    // 0xE000_ED90) serves the MPU offsets from it; the SCB window then ends
    // there, and the core gets the region table for TT.
    let mpu_v8 = bus
        .peripherals
        .iter()
        .find_map(|p| p.dev.armv8m_mpu_state());
    let scb_size = if mpu_v8.is_some() { 0x90 } else { 0xC8 };
    if let Some(mpu) = mpu_v8 {
        cpu.set_shared_mpu_v8(mpu);
    }

    bus.nvic = Some(nvic_state.clone());

    // Ensure SCB exists (VTOR relocation, ICSR.VECTACTIVE mirror, SHPR1/2/3).
    let mut scb = Scb::with_shared(SharedScbState {
        vtor,
        vectactive,
        shpr1,
        shpr2,
        shpr3,
        systick_pending_live,
        pendsv_pending_live,
        priority_group,
        sysreset_signal,
        faults,
        cpacr,
    });
    scb.event_state = Some(nvic_state.clone());
    // A Cortex-M7 chip that declares its L1 caches (`cortex_m7_cache` at
    // 0xE000_EF50) gets CLIDR/CTR/CCSIDR/CSSELR with that geometry; every
    // other chip keeps reading zero there.
    scb.l1_cache = bus
        .peripherals
        .iter()
        .find_map(|p| p.dev.l1_cache_geometry());
    // `replace_or_add_peripheral_at` attaches the bus cycle clock, so the SCB's
    // ICSR pend-drain rides the event scheduler (event-scheduler builds), and
    // rebuilds the routing/tick indices after the replacement.
    //
    // 0xC8 so the MPU block is served by the SCB/SCS model, not unmapped
    // space: TYPE/CTRL/RNR/RBAR/RASR at 0x90..0xA0 plus the ARMv8-M
    // (Cortex-M33) MAIR0/MAIR1 attribute registers at 0xC0/0xC4.
    // (0x90 when an `armv8m_mpu` block serves 0xED90.. instead.)
    bus.replace_or_add_peripheral_at("scb", 0xE000_ED00, scb_size, None, Box::new(scb));

    // Ensure NVIC exists (shared pending/enabled state).
    //
    // Window extent: the NVIC block of the System Control Space runs from
    // NVIC_ISER0 at 0xE000_E100 to NVIC_IPR123 at 0xE000_E5EC — see the
    // ARMv7-M ARM (DDI 0403E, B3.4.3 "NVIC register support in the SCS") and
    // the ARMv8-M ARM (DDI 0553, B11.1), which give the same map: both
    // architectures allow up to 496 external interrupts, so the byte-indexed
    // priority array NVIC_IPR spans 0xE000_E400..=0xE000_E5EF.
    //
    // `size` was 0x400, which stopped at 0xE000_E4FF — i.e. it truncated the
    // priority array at interrupt 255. That is not an ARMv7-M/ARMv8-M
    // distinction (NVIC_ITNS, the genuinely v8-M-only register, sits at
    // 0xE000_E380 and was always inside the window); it is simply a window
    // one interrupt-priority page too short. Any part with more than 256
    // interrupts hit it: Zephyr's `z_arm_interrupt_init` writes a default
    // priority to every NVIC_IPR byte from 0 to CONFIG_NUM_IRQS, and on
    // nRF54L15 (CONFIG_NUM_IRQS = 0x10F) the 257th store lands at
    // 0xE000_E500, outside the window.
    //
    // This is not a read-as-zero widening: `Nvic` already backs the whole
    // priority array with real storage (`NvicState::ipr`, 240 registers) and
    // `NvicState::ipr_priority` feeds it straight into
    // `CortexM::exception_priority`, so a priority written here is read back
    // verbatim and actually orders pre-emption. The registers were modelled;
    // only the bus window hid them.
    //
    // The set-enable / pending / active banks and CortexM pending-exception
    // bitmap cover the architectural 496 external IRQ limit. nRF54L IRQs
    // 264..270 therefore have real pending, enable, active, and priority state.
    let nvic = Nvic::new(nvic_state.clone());
    const NVIC_WINDOW_SIZE: u64 = 0x4F0;
    bus.replace_or_add_peripheral_at("nvic", 0xE000_E100, NVIC_WINDOW_SIZE, None, Box::new(nvic));

    // SysTick (SYST_CSR..SYST_CALIB, 0xE000_E010..0xE000_E01F) is part of the
    // System Control Space (ARMv7-M B3.3: always present; ARMv6-M and ARMv8-M
    // Baseline: optional, and firmware for a part without it never touches
    // the window). A chip that declares no window gets the default model; a
    // declared window keeps its CALIB / reference-clock config.
    if !bus.peripherals.iter().any(|p| p.base == 0xE000_E010) {
        bus.add_peripheral("systick", 0xE000_E010, 0x10, None, Box::new(Systick::new()));
    }

    // DEMCR is a firmware-visible register even without a connected debugger.
    // The RP2350 M33 register definitions place it at 0xE000_EDFC with TRCENA
    // at bit24; ordinary cycleCounterInit code writes it before DWT.CYCCNTENA.
    // Keep the same inactive state for a later SWD attachment. By default only
    // DEMCR is mapped; an explicit full window also exposes read-only DHCSR.
    let debug_state = crate::peripherals::scs_debug::DebugHaltState::new();
    cpu.set_debug_halt(debug_state.clone());
    // Keep an explicitly declared full window (RP2350) instead of replacing it
    // with the default four-byte window. Both share the CPU's debug state.
    let full_window = bus
        .peripherals
        .iter()
        .any(|p| p.name == "scs_debug" && p.base == 0xE000_EDF0 && p.size == 0x10);
    let (base, size, debug) = if full_window {
        (
            0xE000_EDF0,
            0x10,
            crate::peripherals::scs_debug::ScsDebug::without_probe(debug_state),
        )
    } else {
        (
            0xE000_EDFC,
            4,
            crate::peripherals::scs_debug::ScsDebug::demcr_only(debug_state),
        )
    };
    bus.replace_or_add_peripheral_at("scs_debug", base, size, None, Box::new(debug));

    // Ensure DWT exists. Size 0x1000 covers the full CoreSight DWT register space,
    // including the CYCCNT enable bit at offset 0 and CYCCNT at offset 4, as well as
    // extended offsets accessed by some HAL dwt_init routines (e.g. offset 0xfc).
    // `replace_or_add_peripheral_at` attaches the bus cycle clock, so CYCCNT
    // can be derived lazily (walk-free plan Part 1).
    let dwt = Dwt::new();
    bus.replace_or_add_peripheral_at("dwt", 0xE000_1000, 0x1000, None, Box::new(dwt));

    // Stimulus ports sit at 0xE0000000..0xE000007F. The window ends where DWT
    // begins (0xE0001000); do not widen DWT backwards to cover ITM.
    let itm = Itm::new();
    bus.replace_or_add_peripheral_at("itm", 0xE000_0000, 0x1000, None, Box::new(itm));

    (cpu, nvic_state)
}

pub fn attach_swd_dp(bus: &mut SystemBus, cpu: &mut CortexM, idcode: u32) -> crate::debug::SwdDp {
    let state = cpu
        .debug_halt
        .get_or_insert_with(crate::peripherals::scs_debug::DebugHaltState::new)
        .clone();
    bus.replace_or_add_peripheral(
        "scs_debug",
        0xE000_EDF0,
        0x10,
        None,
        Box::new(crate::peripherals::scs_debug::ScsDebug::new(state)),
    );
    crate::debug::SwdDp::new(idcode)
}

#[cfg(test)]
mod swd_attach_tests {
    use super::attach_swd_dp;
    use crate::inspect::PeekByte;
    use crate::system::cortex_m::configure_cortex_m;
    use crate::Bus;
    use crate::Machine;

    fn nrf_machine() -> Machine<crate::cpu::CortexM> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let chip =
            labwired_config::ChipDescriptor::from_file(root.join("configs/chips/nrf52840.yaml"))
                .expect("nrf52840 chip");
        let manifest: labwired_config::SystemManifest =
            serde_yaml::from_str("name: swd-gate\nchip: ignored\n").expect("manifest");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).expect("bus");
        let (cpu, _) = configure_cortex_m(&mut bus);
        Machine::new(cpu, bus)
    }

    #[test]
    fn dhcsr_stays_unmapped_until_attach() {
        let m = nrf_machine();
        let peek = m.peek(0xE000_EDF0, 4);
        assert!(
            peek.bytes.iter().all(|b| *b == PeekByte::Unmapped),
            "peek before attach: {:?}",
            peek.bytes
        );
    }

    #[test]
    fn firmware_can_enable_trace_without_attaching_or_enabling_a_debugger() {
        use crate::Cpu;
        let mut m = nrf_machine();
        // ldr r0,=DEMCR; ldr r1,[r0]; movs r2,1; lsls r2,24;
        // orrs r1,r2; str r1,[r0]; b .; nop; .word DEMCR.
        for (index, halfword) in [
            0x4803, 0x6801, 0x2201, 0x0612, 0x4311, 0x6001, 0xe7fe, 0xbf00,
        ]
        .into_iter()
        .enumerate()
        {
            m.bus
                .write_u16(0x2000_0000 + (index as u64) * 2, halfword)
                .unwrap();
        }
        m.bus.write_u32(0x2000_0010, 0xE000_EDFC).unwrap();
        m.cpu.set_pc(0x2000_0000);
        m.cpu.set_sp(0x2000_2000);
        for _ in 0..7 {
            m.step().unwrap();
        }
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), 1 << 24);
        assert_eq!(m.bus.read_u32(0xE000_ED28).unwrap(), 0, "no BusFault");
        assert!(!m.cpu.debug_halted());
        assert_eq!(m.cpu.debug_halt.as_ref().unwrap().read_dhcsr() & 1, 0);
        assert!(m
            .peek(0xE000_EDF0, 12)
            .bytes
            .iter()
            .all(|b| *b == PeekByte::Unmapped));

        // The already-existing DWT counter remains reachable and counts
        // instructions after the firmware's normal trace-enable sequence.
        m.bus.write_u32(0xE000_1004, 0).unwrap();
        m.bus.write_u32(0xE000_1000, 1).unwrap();
        for _ in 0..20 {
            m.step().unwrap();
        }
        assert!(m.bus.read_u32(0xE000_1004).unwrap() > 0);
    }

    #[test]
    fn trace_byte_lanes_and_reserved_bits_remain_bounded_before_attach() {
        let mut m = nrf_machine();
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), 0);
        m.bus.write_u8(0xE000_EDFF, 0xff).unwrap();
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), 1 << 24);
        m.bus.write_u8(0xE000_EDFC, 0x10).unwrap();
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), (1 << 24) | 0x10);
        m.bus.write_u8(0xE000_EDFF, 0).unwrap();
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), 0x10);
        assert!(
            !m.cpu.debug_halted(),
            "vector catch cannot halt with C_DEBUGEN clear"
        );
    }

    #[test]
    fn swd_attachment_preserves_the_firmware_demcr_state_and_keyed_halt() {
        let mut m = nrf_machine();
        m.bus.write_u32(0xE000_EDFC, (1 << 24) | (1 << 10)).unwrap();
        let original = m.cpu.debug_halt.as_ref().unwrap().clone();
        attach_swd_dp(&mut m.bus, &mut m.cpu, 0x2BA0_1477);
        assert!(std::sync::Arc::ptr_eq(
            &original,
            m.cpu.debug_halt.as_ref().unwrap()
        ));
        assert_eq!(m.bus.read_u32(0xE000_EDFC).unwrap(), (1 << 24) | (1 << 10));
        assert_eq!(
            m.bus
                .peripherals
                .iter()
                .filter(|p| p.name == "scs_debug")
                .count(),
            1
        );
        m.bus.write_u32(0xE000_EDF0, 3).unwrap();
        assert!(!m.cpu.debug_halted(), "wrong key");
        m.bus.write_u32(0xE000_EDF0, 0xA05F_0003).unwrap();
        assert!(m.cpu.debug_halted());
    }

    #[test]
    fn attach_makes_dhcsr_read_s_regrdy() {
        let mut m = nrf_machine();
        attach_swd_dp(&mut m.bus, &mut m.cpu, 0x2BA0_1477);
        assert_eq!(m.bus.read_u32(0xE000_EDF0).unwrap(), 0x0001_0000);
        let peek = m.peek(0xE000_EDF0, 4);
        assert_eq!(
            peek.bytes,
            vec![
                PeekByte::Mapped(0x00),
                PeekByte::Mapped(0x00),
                PeekByte::Mapped(0x01),
                PeekByte::Mapped(0x00),
            ]
        );
    }
}

#[cfg(test)]
mod systick_default_tests {
    use super::configure_cortex_m;
    use crate::Bus;

    fn bus_for(chip: &str) -> crate::bus::SystemBus {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let chip = labwired_config::ChipDescriptor::from_file(root.join(chip)).expect("chip");
        let manifest: labwired_config::SystemManifest =
            serde_yaml::from_str("name: systick-default\nchip: ignored\n").expect("manifest");
        crate::bus::SystemBus::from_config(&chip, &manifest).expect("bus")
    }

    fn systick_entries(bus: &crate::bus::SystemBus) -> usize {
        bus.peripherals
            .iter()
            .filter(|p| p.base == 0xE000_E010)
            .count()
    }

    #[test]
    fn chip_without_a_systick_window_gets_the_architectural_timer() {
        // EFM32PG12 (Cortex-M4F) declares no SysTick.
        let mut bus = bus_for("configs/chips/onboarding/efm32pg12.yaml");
        assert_eq!(systick_entries(&bus), 0);
        configure_cortex_m(&mut bus);
        assert_eq!(systick_entries(&bus), 1);
        bus.write_u32(0xE000_E014, 0x00AB_CDEF).unwrap();
        assert_eq!(bus.read_u32(0xE000_E014).unwrap(), 0x00AB_CDEF, "SYST_RVR");
        assert_eq!(
            bus.read_u32(0xE000_E01C).unwrap(),
            0x4000_0000,
            "SYST_CALIB"
        );
    }

    #[test]
    fn default_systick_vectors_exception_15_on_an_undeclared_chip() {
        // The window alone is not the contract: a wrap with TICKINT set must
        // take exception 15 through the vector table (ARMv7-M B3.3).
        let mut bus = bus_for("configs/chips/onboarding/efm32pg12.yaml");
        let (cpu, _nvic) = configure_cortex_m(&mut bus);
        let mut machine = crate::Machine::new(cpu, bus);
        const RAM: u64 = 0x2000_0000;
        const HANDLER: u32 = 0x2000_0100;
        // Flash at 0 holds the vector table; slot 15 is SysTick.
        machine.bus.write_u32(15 * 4, HANDLER | 1).unwrap();
        // NOP slab (0xBF00) for the thread code and the handler.
        for i in (0..0x200u64).step_by(2) {
            machine.bus.write_u16(RAM + i, 0xBF00).unwrap();
        }
        machine.cpu.pc = RAM as u32;
        machine.cpu.sp = 0x2000_8000;
        machine.bus.write_u32(0xE000_E014, 4).unwrap(); // SYST_RVR
        machine.bus.write_u32(0xE000_E010, 0b111).unwrap(); // CLKSOURCE|TICKINT|ENABLE

        let entered = (0..64).any(|_| {
            let _ = machine.step();
            machine.cpu.pc == HANDLER
        });
        assert!(
            entered,
            "SysTick handler not entered, pc={:#x}",
            machine.cpu.pc
        );
        assert_eq!(machine.cpu.lr, 0xFFFF_FFF9, "EXC_RETURN to thread/MSP");
        assert_eq!(machine.cpu.sp, 0x2000_8000 - 32, "basic frame stacked");
    }

    #[test]
    fn declared_systick_window_is_kept() {
        let mut bus = bus_for("configs/chips/nrf52840.yaml");
        assert_eq!(systick_entries(&bus), 1);
        configure_cortex_m(&mut bus);
        assert_eq!(systick_entries(&bus), 1);
    }
}
