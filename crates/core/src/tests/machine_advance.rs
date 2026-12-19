//! Permanent boundary and adapter tests for the authoritative
//! `Machine::advance` lifecycle.
//!
//! Production callers enter through `Machine::advance` or its public adapters.

use crate::bus::SystemBus;
use crate::memory::LinearMemory;
use crate::runtime_snapshot::CpuKind;
use crate::snapshot::{ArmCpuSnapshot, CpuSnapshot};
use crate::{
    AdvanceReport, AdvanceRequest, AdvanceStop, BatchPolicy, BreakpointPolicy, Bus, Cpu,
    DebugControl, HostTimeMode, IdlePolicy, Machine, SimResult, SimulationConfig, SimulationError,
    SimulationObserver, StepProfile, StopReason,
};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Default)]
pub(crate) struct CountingCpu {
    pc: u32,
    sp: u32,
    steps: u32,
    pending: Vec<u64>,
    first_pending_at_step: Option<u32>,
    first_pending_at_cycle: Option<u64>,
    halted: bool,
    // Non-architectural test injection; intentionally omitted from snapshots.
    fail_step: bool,
    // Non-architectural push-capture injection; intentionally omitted from snapshots.
    push_level: Option<bool>,
    // Non-architectural execution probes; intentionally omitted from snapshots.
    zero_batch: bool,
    idle_budget_after_zero: Option<u64>,
    // Non-architectural WAITI-park injection (dual-core coalesced-idle batching).
    parked: bool,
    // Non-architectural APP-release injection: publish an APPCPU boot address
    // once the primary has retired this many instructions, so a test can put
    // the release in the MIDDLE of a coalesced reset-held window rather than
    // before it starts.
    release_appcpu_at_step: Option<u32>,
    // Non-architectural stand-in for a core-internal timer edge (CCOMPARE0).
    wake_deadline: Option<u64>,
    fail_batch_after: Option<u32>,
    idle_budget: Option<u64>,
    idle_skipped: u64,
    gpio_write_at_step: Option<(u32, u64, u32)>,
    step_cycles: u32,
    max_step_cycles_hint: u32,
}

impl Cpu for CountingCpu {
    fn reset(&mut self, _bus: &mut dyn Bus) -> SimResult<()> {
        self.pc = 0;
        self.sp = 0;
        self.steps = 0;
        self.pending.clear();
        self.halted = false;
        Ok(())
    }

    fn step(
        &mut self,
        bus: &mut dyn Bus,
        _observers: &[Arc<dyn SimulationObserver>],
        _config: &SimulationConfig,
    ) -> SimResult<()> {
        if self.first_pending_at_step.is_none() && self.pending.iter().any(|word| *word != 0) {
            self.first_pending_at_step = Some(self.steps);
            self.first_pending_at_cycle = Some(bus.current_cycle());
        }
        if self.fail_step {
            return Err(SimulationError::Other(
                "CountingCpu injected step failure".to_string(),
            ));
        }
        if let Some(level) = self.push_level {
            bus.logic_tap().unwrap().push(0, level);
        }
        if !self.halted {
            self.steps += 1;
            if let Some((step, address, value)) = self.gpio_write_at_step {
                if step == self.steps {
                    bus.write_u32(address, value)?;
                }
            }
            // Publish an APPCPU boot address mid-window, the way
            // `ets_set_appcpu_boot_addr` does from firmware, so a test can
            // land the release INSIDE a coalesced reset-held window.
            if self.release_appcpu_at_step == Some(self.steps) {
                crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_BOOT_ADDR
                    .with(|slot| slot.set(Some(0x4008_0000)));
            }
            self.pc = self.pc.wrapping_add(2);
        }
        Ok(())
    }

    fn step_retired(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
    ) -> SimResult<u32> {
        if self.zero_batch {
            if let Some(budget) = self.idle_budget_after_zero {
                self.parked = true;
                self.idle_budget = Some(budget);
            }
            return Ok(0);
        }
        self.step(bus, observers, config)?;
        Ok(1)
    }

    fn step_batch(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
        max_count: u32,
    ) -> SimResult<u32> {
        if self.zero_batch {
            if let Some(budget) = self.idle_budget_after_zero {
                self.parked = true;
                self.idle_budget = Some(budget);
            }
            return Ok(0);
        }
        let tap = bus.logic_tap().filter(|tap| tap.push_armed());
        for i in 0..max_count {
            if self.fail_batch_after == Some(i) {
                return Err(SimulationError::Other(
                    "CountingCpu injected batch failure".to_string(),
                ));
            }
            if let Some(tap) = &tap {
                tap.bump_clock();
            }
            self.step(bus, observers, config)?;
            if config.idle_fast_forward_enabled && self.idle_fast_forward_budget(bus).is_some() {
                return Ok(i + 1);
            }
        }
        Ok(max_count)
    }

    fn instruction_cycles_are_time(&self) -> bool {
        self.step_cycles > 0
    }
    fn clock_cycles(&self) -> u64 {
        u64::from(self.steps) * u64::from(self.step_cycles)
    }
    fn max_step_cycles(&self) -> u32 {
        self.step_cycles.max(self.max_step_cycles_hint).max(1)
    }

    fn is_parked_idle(&self) -> bool {
        self.parked && !self.halted
    }

    fn secondary_execution_state(&self) -> crate::SecondaryExecutionState {
        if self.halted {
            crate::SecondaryExecutionState::ResetHeld
        } else if self.parked {
            crate::SecondaryExecutionState::ParkedIdle
        } else {
            crate::SecondaryExecutionState::Active
        }
    }

    fn parked_wake_deadline_cycles(&self) -> Option<u64> {
        self.wake_deadline
    }

    fn set_pc(&mut self, val: u32) {
        self.pc = val;
    }

    fn get_pc(&self) -> u32 {
        self.pc
    }

    fn set_sp(&mut self, val: u32) {
        self.sp = val;
    }

    fn set_exception_pending(&mut self, exception_num: u32) {
        let word = exception_num as usize / 64;
        let bit = exception_num % 64;
        if self.pending.len() <= word {
            self.pending.resize(word + 1, 0);
        }
        self.pending[word] |= 1_u64 << bit;
    }

    fn get_register(&self, id: u8) -> u32 {
        match id {
            0 => self.steps,
            13 => self.sp,
            15 => self.pc,
            _ => 0,
        }
    }

    fn set_register(&mut self, id: u8, val: u32) {
        match id {
            0 => self.steps = val,
            13 => self.sp = val,
            15 => self.pc = val,
            _ => {}
        }
    }

    fn snapshot(&self) -> CpuSnapshot {
        let mut registers = vec![0; 16];
        registers[0] = self.steps;
        registers[13] = self.sp;
        registers[15] = self.pc;
        CpuSnapshot::Arm(ArmCpuSnapshot {
            registers,
            pc: self.pc,
            xpsr: 0,
            primask: false,
            pending_exceptions: self.pending.first().copied().unwrap_or(0),
            pending_exceptions_hi: self.pending.iter().skip(1).copied().collect(),
            vtor: 0,
            waiting_for_event: false,
            event_register: false,
        })
    }

    fn apply_snapshot(&mut self, snapshot: &CpuSnapshot) {
        if let CpuSnapshot::Arm(snapshot) = snapshot {
            self.steps = snapshot.registers.first().copied().unwrap_or(0);
            self.sp = snapshot.registers.get(13).copied().unwrap_or(0);
            self.pc = snapshot.pc;
            self.pending.clear();
            self.pending.push(snapshot.pending_exceptions);
            self.pending
                .extend(snapshot.pending_exceptions_hi.iter().copied());
        }
    }

    fn runtime_snapshot(&self) -> Option<(CpuKind, Vec<u8>)> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&self.pc.to_le_bytes());
        bytes.extend_from_slice(&self.sp.to_le_bytes());
        bytes.extend_from_slice(&self.steps.to_le_bytes());
        bytes.push(u8::from(self.halted));
        bytes.extend_from_slice(&(self.pending.len() as u64).to_le_bytes());
        for word in &self.pending {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        Some((CpuKind::ArmCortexM, bytes))
    }

    fn apply_runtime_snapshot(&mut self, kind: CpuKind, bytes: &[u8]) -> SimResult<()> {
        if kind != CpuKind::ArmCortexM {
            return Err(SimulationError::NotImplemented(format!(
                "CountingCpu runtime snapshot has wrong CPU kind: {kind:?}"
            )));
        }

        const HEADER_LEN: usize = 21;
        if bytes.len() < HEADER_LEN {
            return Err(SimulationError::NotImplemented(format!(
                "CountingCpu runtime snapshot is truncated: {} bytes",
                bytes.len()
            )));
        }

        let read_u32 = |offset: usize| {
            let mut raw = [0_u8; 4];
            raw.copy_from_slice(&bytes[offset..offset + 4]);
            u32::from_le_bytes(raw)
        };
        let mut pending_len_raw = [0_u8; 8];
        pending_len_raw.copy_from_slice(&bytes[13..21]);
        let pending_len = usize::try_from(u64::from_le_bytes(pending_len_raw)).map_err(|_| {
            SimulationError::NotImplemented(
                "CountingCpu runtime snapshot pending length does not fit usize".to_string(),
            )
        })?;
        let expected_len = pending_len
            .checked_mul(8)
            .and_then(|pending_bytes| HEADER_LEN.checked_add(pending_bytes))
            .ok_or_else(|| {
                SimulationError::NotImplemented(
                    "CountingCpu runtime snapshot length overflow".to_string(),
                )
            })?;
        if bytes.len() != expected_len {
            return Err(SimulationError::NotImplemented(format!(
                "CountingCpu runtime snapshot length mismatch: expected {expected_len}, got {}",
                bytes.len()
            )));
        }
        let halted = match bytes[12] {
            0 => false,
            1 => true,
            value => {
                return Err(SimulationError::NotImplemented(format!(
                    "CountingCpu runtime snapshot has invalid halted flag: {value}"
                )));
            }
        };
        let mut pending = Vec::with_capacity(pending_len);
        for chunk in bytes[HEADER_LEN..].chunks_exact(8) {
            let mut raw = [0_u8; 8];
            raw.copy_from_slice(chunk);
            pending.push(u64::from_le_bytes(raw));
        }

        self.pc = read_u32(0);
        self.sp = read_u32(4);
        self.steps = read_u32(8);
        self.pending = pending;
        self.halted = halted;
        Ok(())
    }

    fn get_register_names(&self) -> Vec<String> {
        (0..=12)
            .map(|id| format!("R{id}"))
            .chain(["SP", "LR", "PC"].into_iter().map(String::from))
            .collect()
    }

    fn index_of_register(&self, name: &str) -> Option<u8> {
        if name.eq_ignore_ascii_case("SP") {
            return Some(13);
        }
        if name.eq_ignore_ascii_case("LR") {
            return Some(14);
        }
        if name.eq_ignore_ascii_case("PC") {
            return Some(15);
        }
        let id = name
            .strip_prefix('R')
            .or_else(|| name.strip_prefix('r'))?
            .parse::<u8>()
            .ok()?;
        (id <= 12).then_some(id)
    }

    fn halt(&mut self) {
        self.halted = true;
    }

    fn unhalt(&mut self) {
        self.halted = false;
    }

    fn idle_fast_forward_budget(&self, _bus: &dyn Bus) -> Option<u64> {
        self.idle_budget
    }

    fn fast_forward_idle_cycles(&mut self, cycles: u64) {
        self.idle_skipped += cycles;
    }
}

fn counting_dual_core_machine() -> Machine<CountingCpu> {
    Machine::new(CountingCpu::default(), crate::bus::SystemBus::new())
        .with_secondary_cpu(CountingCpu::default())
}

#[derive(Debug)]
struct EveryTickIrq;

impl crate::Peripheral for EveryTickIrq {
    fn read(&self, _offset: u64) -> SimResult<u8> {
        Ok(0)
    }

    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }

    fn tick(&mut self) -> crate::PeripheralTickResult {
        crate::PeripheralTickResult {
            irq: true,
            ..Default::default()
        }
    }
}

#[test]
fn step_adapter_advances_both_cores_once() {
    let mut machine = counting_dual_core_machine();

    machine.step().expect("step should succeed");

    assert_eq!(machine.cpu.steps, 1);
    assert_eq!(machine.cpu_secondary.as_ref().map(|cpu| cpu.steps), Some(1));
    assert_eq!(machine.total_cycles, 1);
}

#[test]
fn step_adapter_publishes_and_profiles_one_cycle() {
    let mut machine = Machine::new(CountingCpu::default(), crate::bus::SystemBus::new());
    machine.reset_step_profile();

    machine.step().expect("step should succeed");

    assert_eq!(machine.total_cycles, 1);
    assert_eq!(machine.bus.current_cycle, 1);
    let profile = machine.step_profile();
    assert_eq!(profile.cpu_instructions, 1);
    assert_eq!(profile.cpu_batches, 1);
}

#[test]
fn reset_step_profile_clears_dirty_counters() {
    let mut machine = Machine::new(CountingCpu::default(), crate::bus::SystemBus::new());
    machine.step().expect("step should succeed");
    assert_ne!(machine.step_profile(), StepProfile::default());

    machine.reset_step_profile();

    assert_eq!(machine.step_profile(), StepProfile::default());
}

#[test]
fn counting_cpu_runtime_snapshot_round_trips() {
    let source = CountingCpu {
        pc: 0x1234_5678,
        sp: 0x2000_0100,
        steps: 42,
        pending: vec![0x8000_0000_0000_0001, 0x55AA],
        halted: true,
        fail_step: false,
        push_level: None,
        ..Default::default()
    };
    let (kind, bytes) = source
        .runtime_snapshot()
        .expect("CountingCpu models a runtime snapshot");
    let mut restored = CountingCpu::default();

    restored
        .apply_runtime_snapshot(kind, &bytes)
        .expect("valid CountingCpu runtime snapshot should restore");

    assert_eq!(restored.pc, source.pc);
    assert_eq!(restored.sp, source.sp);
    assert_eq!(restored.steps, source.steps);
    assert_eq!(restored.pending, source.pending);
    assert_eq!(restored.halted, source.halted);
}

#[test]
fn counting_cpu_runtime_snapshot_rejects_malformed_or_wrong_kind() {
    let mut cpu = CountingCpu::default();

    assert!(matches!(
        cpu.apply_runtime_snapshot(CpuKind::ArmCortexM, &[0; 3]),
        Err(SimulationError::NotImplemented(_))
    ));
    assert!(matches!(
        cpu.apply_runtime_snapshot(CpuKind::RiscV, &[]),
        Err(SimulationError::NotImplemented(_))
    ));
}

#[test]
fn counting_cpu_register_names_match_cortex_m() {
    let cpu = CountingCpu::default();
    let expected: Vec<String> = (0..=12)
        .map(|id| format!("R{id}"))
        .chain(["SP", "LR", "PC"].into_iter().map(String::from))
        .collect();

    assert_eq!(cpu.get_register_names(), expected);
    assert_eq!(cpu.index_of_register("r0"), Some(0));
    assert_eq!(cpu.index_of_register("R12"), Some(12));
    assert_eq!(cpu.index_of_register("sp"), Some(13));
    assert_eq!(cpu.index_of_register("Lr"), Some(14));
    assert_eq!(cpu.index_of_register("pc"), Some(15));
    assert_eq!(cpu.index_of_register("R13"), None);
}

#[test]
fn step_adapter_with_halted_primary_still_consumes_one_scheduling_quantum() {
    let mut machine = counting_dual_core_machine();
    machine.cpu.halt();

    machine.step().expect("step should succeed");

    assert_eq!(machine.cpu.steps, 0);
    assert_eq!(machine.cpu_secondary.as_ref().map(|cpu| cpu.steps), Some(1));
    assert_eq!(machine.total_cycles, 1);
    assert_eq!(machine.step_profile().cpu_instructions, 1);
}

#[test]
fn single_request_is_one_non_batched_non_idle_quantum() {
    let request = AdvanceRequest::single();

    assert_eq!(request.limits().fuel, Some(1));
    assert_eq!(request.limits().simulated_cycles, None);
    assert_eq!(request.breakpoint_policy(), BreakpointPolicy::Ignore);
    assert_eq!(request.idle_policy(), IdlePolicy::Disabled);
    assert_eq!(
        request.batch_policy(),
        BatchPolicy::AtMost(NonZeroU32::new(1).unwrap())
    );
    assert!(request.is_single());
}

#[test]
fn run_request_preserves_optional_fuel() {
    let request = AdvanceRequest::run(Some(64));

    assert_eq!(request.limits().fuel, Some(64));
    assert_eq!(request.limits().simulated_cycles, None);
    assert_eq!(AdvanceRequest::run(None).limits().fuel, None);
    assert_eq!(request.breakpoint_policy(), BreakpointPolicy::Honor);
    assert_eq!(request.idle_policy(), IdlePolicy::Configured);
    assert_eq!(request.batch_policy(), BatchPolicy::Auto);
    assert!(!request.is_single());
}

#[test]
fn request_builders_override_only_their_policy() {
    let cap = NonZeroU32::new(7).unwrap();
    let request = AdvanceRequest::single()
        .with_cycle_limit(9)
        .with_work_limit(11)
        .with_batch_cap(cap)
        .with_breakpoints(BreakpointPolicy::Honor);

    assert_eq!(request.limits().fuel, Some(1));
    assert_eq!(request.limits().simulated_cycles, Some(9));
    assert_eq!(request.limits().work, Some(11));
    assert_eq!(request.batch_policy(), BatchPolicy::AtMost(cap));
    assert_eq!(request.breakpoint_policy(), BreakpointPolicy::Honor);
    assert_eq!(request.idle_policy(), IdlePolicy::Disabled);
    assert!(
        request.is_single(),
        "builders must preserve boundary timing mode"
    );
}

#[test]
fn advance_report_constructor_assigns_every_field() {
    let report = AdvanceReport::new(AdvanceStop::NoProgress, 1, 2, 3, 4, 5, 6);

    assert_eq!(report.stop, AdvanceStop::NoProgress);
    assert_eq!(report.fuel_consumed, 1);
    assert_eq!(report.primary_steps, 2);
    assert_eq!(report.secondary_steps, 3);
    assert_eq!(report.elapsed_cycles, 4);
    assert_eq!(report.idle_cycles, 5);
    assert_eq!(report.cpu_batches, 6);
}

#[test]
fn run_advances_in_capped_batches_and_reports_progress() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.config.peripheral_tick_interval = 64;

    let report = machine
        .advance(AdvanceRequest::run(Some(7)).with_batch_cap(NonZeroU32::new(3).unwrap()))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.fuel_consumed, 7);
    assert_eq!(report.primary_steps, 7);
    assert_eq!(report.secondary_steps, 0);
    assert_eq!(report.elapsed_cycles, 7);
    assert_eq!(report.idle_cycles, 0);
    assert_eq!(report.cpu_batches, 3);
    assert_eq!(machine.cpu.steps, 7);
    assert_eq!(machine.step_profile().cpu_instructions, 7);
    assert_eq!(machine.step_profile().cpu_batches, 3);
}

/// A faulting CPU store on a single-core machine records the boundary PC and
/// cycle through the live `Machine::step`/`Machine::advance` paths. Regression
/// for the single-core guards: without them the gate keeps its zeroed defaults.
#[test]
fn single_core_violation_records_boundary_pc_and_cycle() {
    let bus_with_flash_policy = || {
        let mut bus = SystemBus::new();
        bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
        bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
        bus.memory_policy.flash = crate::bus::CpuWritePolicy::Fault;
        bus
    };

    // SingleDirect (`Machine::step`): the guard stamps the step-entry PC, so
    // the violation carries the PC of the faulting instruction.
    let mut machine = Machine::new(
        CountingCpu {
            pc: 0x0800_0000,
            gpio_write_at_step: Some((1, 0x0800_1000, 0xAB)),
            ..Default::default()
        },
        bus_with_flash_policy(),
    );
    machine.total_cycles = 100;
    let err = machine.step().unwrap_err();
    assert!(matches!(err, SimulationError::MemoryViolation(0x0800_1000)));
    let first = machine
        .bus
        .memory_policy
        .first_flash
        .as_ref()
        .expect("first flash violation recorded");
    assert_eq!(first.pc, Some(0x0800_0000), "single-step entry PC");
    assert_eq!(first.cycle, 100, "cycle published for the single step");

    // RunBatch (`Machine::advance`): the guard stamps at batch entry, so the
    // violation carries the batch-start PC, not the store instruction's.
    let mut machine = Machine::new(
        CountingCpu {
            pc: 0x0800_0000,
            gpio_write_at_step: Some((2, 0x0800_1000, 0xAB)),
            ..Default::default()
        },
        bus_with_flash_policy(),
    );
    machine.total_cycles = 100;
    machine.config.peripheral_tick_interval = 64;
    let err = machine.advance(AdvanceRequest::run(Some(4))).unwrap_err();
    assert!(matches!(err, SimulationError::MemoryViolation(0x0800_1000)));
    let first = machine
        .bus
        .memory_policy
        .first_flash
        .as_ref()
        .expect("first flash violation recorded");
    assert_eq!(first.pc, Some(0x0800_0000), "batch-start PC");
    assert_eq!(first.cycle, 100, "cycle published at batch start");
}

#[test]
fn unified_run_advances_both_cores_one_quantum_at_a_time() {
    let mut machine = counting_dual_core_machine();
    machine.config.peripheral_tick_interval = 64;

    let report = machine.advance(AdvanceRequest::run(Some(4))).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!((report.primary_steps, report.secondary_steps), (4, 4));
    assert_eq!((report.fuel_consumed, report.elapsed_cycles), (4, 4));
    assert_eq!(report.cpu_batches, 4);
    assert_eq!(machine.cpu.steps, 4);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 4);
    assert_eq!(machine.step_profile().cpu_instructions, 4);
    assert_eq!(machine.step_profile().cpu_batches, 4);
}

/// A WAITI-parked secondary keeps a wide primary batch while still servicing
/// peripherals and re-deriving interrupts at every requested tick boundary.
#[test]
fn parked_secondary_batches_without_skipping_per_cycle_ticks() {
    let mut machine = counting_dual_core_machine();
    machine.bus.add_peripheral(
        "every-tick-irq",
        0x5100_0000,
        0x100,
        Some(7),
        Box::new(EveryTickIrq),
    );
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;

    let report = machine.advance(AdvanceRequest::run(Some(64))).unwrap();

    assert_eq!(report.primary_steps, 64);
    assert_eq!(
        report.cpu_batches, 1,
        "per-cycle interrupt visibility must not collapse the parked-secondary batch"
    );
    assert_eq!(
        machine.step_profile().peripheral_ticks,
        64,
        "one peripheral boundary per retired instruction at interval 1"
    );
    assert_eq!(
        machine.cpu.first_pending_at_step,
        Some(1),
        "the IRQ raised after instruction 1 must be visible before instruction 2"
    );
}

/// A reset-held secondary cannot observe CPU time, so host orchestration may
/// be coalesced while peripherals retain the requested per-cycle visibility.
/// Unlike the retired wide-window attempt, this path accounts elapsed cycles
/// internally and never reports execution by the held core.
#[test]
fn reset_held_secondary_coalesces_without_skipping_per_cycle_ticks() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().halt();
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;

    let report = machine.advance(AdvanceRequest::run(Some(64))).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!((report.primary_steps, report.secondary_steps), (64, 0));
    assert_eq!((report.fuel_consumed, report.elapsed_cycles), (64, 64));
    assert_eq!(report.cpu_batches, 1);
    assert_eq!(machine.total_cycles, 64);
    assert_eq!(machine.step_profile().peripheral_ticks, 64);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 0);
}

/// Above tick_interval 1 a reset-held secondary gets no per-instruction tick
/// from `boundary.rs`, and its window is not committed as coalesced (the held
/// core never steps). So the window itself must end on the tick grid, or a
/// window that starts off-grid never lands on it again and peripherals stop
/// ticking -- #68, where the ESP32-S3 GDMA M2M transfer never ran batched.
///
/// Starts off-grid on purpose: the first advance's fuel limit ends its window
/// at cycle 100. From there, 1024-wide windows would end at 1124, 2148, 3172
/// and 4196 -- no multiple of 512 -- and tick zero times.
#[test]
fn reset_held_secondary_windows_end_on_the_tick_grid_above_interval_one() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().halt();
    machine.config.peripheral_tick_interval = 512;
    machine.bus.config.peripheral_tick_interval = 512;

    machine.advance(AdvanceRequest::run(Some(100))).unwrap();
    assert_eq!(machine.total_cycles, 100, "precondition: off the 512 grid");
    let ticks_before = machine.step_profile().peripheral_ticks;

    let report = machine.advance(AdvanceRequest::run(Some(4096))).unwrap();

    assert_eq!(report.primary_steps, 4096);
    assert_eq!(machine.total_cycles, 4196);
    // Grid points crossed in (100, 4196]: 512, 1024, ..., 4096.
    assert_eq!(
        machine.step_profile().peripheral_ticks - ticks_before,
        8,
        "a reset-held batch must tick at every 512-cycle grid point it reaches"
    );
}

/// The coalesced path must use the CPU's retired count, not assume that a
/// requested one-instruction sub-window made progress. This is the
/// zero-progress/accounting defect that invalidated the earlier generalisation.
#[test]
fn reset_held_secondary_zero_progress_does_not_charge_time() {
    let mut machine = counting_dual_core_machine();
    machine.cpu.zero_batch = true;
    machine.cpu_secondary.as_mut().unwrap().halt();
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;

    let report = machine.advance(AdvanceRequest::run(Some(64))).unwrap();

    assert_eq!(report.stop, AdvanceStop::NoProgress);
    assert_eq!((report.primary_steps, report.fuel_consumed), (0, 0));
    assert_eq!(report.elapsed_cycles, 0);
    assert_eq!(machine.total_cycles, 0);
    assert_eq!(machine.step_profile().peripheral_ticks, 0);
}

#[test]
fn one_step_parked_secondary_batch_commits_once() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;

    let report = machine.advance(AdvanceRequest::run(Some(1))).unwrap();

    assert_eq!(report.elapsed_cycles, 1);
    assert_eq!(machine.total_cycles, 1);
    assert_eq!(machine.step_profile().peripheral_ticks, 1);
}

/// The coalescing win itself is preserved wherever it was ever sound: at a
/// relaxed tick interval the parked-secondary window is still wide.
#[test]
fn parked_secondary_still_coalesces_at_a_relaxed_tick_interval() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;

    let report = machine.advance(AdvanceRequest::run(Some(64))).unwrap();

    assert_eq!(report.primary_steps, 64);
    assert_eq!(
        report.cpu_batches, 1,
        "at interval 64 the whole 64-instruction window is one batch"
    );
}

/// A pending scheduler event must never be delivered late just because the
/// secondary core happens to be WAITI-parked: the flat 1024-cycle
/// coalesced-idle cap is itself narrowed by `next_event_deadline()`, exactly
/// like the non-parked (tick-boundary) path already is. Regression test for
/// the ~1000-cycle-late SYSTIMER TARGET0 delivery documented in
/// `docs/performance/2026-09-18-xtensa-batched.md`.
#[test]
fn secondary_parked_window_clamps_to_pending_scheduler_deadline() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    // `SCHEDULER_DEADLINE` only applies at `tick_interval > 1`; 64 keeps the
    // flat `SECONDARY_PARKED` cap (1024) as the only other contender.
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    assert_eq!(machine.total_cycles, 0);

    // A scheduled event well inside the flat 1024-cycle cap.
    machine.sched.schedule(500, 0, 0);

    let count = machine
        .plan_cpu_window(AdvanceRequest::run(Some(2000)), 0, 0)
        .steps;

    assert_eq!(
        count, 500,
        "the WAITI-parked window must end exactly at the pending scheduler \
         deadline, not run past it to the flat 1024-cycle clamp"
    );
}

/// The parked core's own timer edge (Xtensa CCOMPARE0) is not a scheduler
/// event; the window must still end on it so the edge is raised at the same
/// cycle a quantum-1 run raises it, not at the end of a fast-forwarded window.
#[test]
fn secondary_parked_window_clamps_to_parked_core_wake_deadline() {
    let mut machine = counting_dual_core_machine();
    {
        let sec = machine.cpu_secondary.as_mut().unwrap();
        sec.parked = true;
        sec.wake_deadline = Some(300);
    }
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;

    let count = machine
        .plan_cpu_window(AdvanceRequest::run(Some(2000)), 0, 0)
        .steps;

    assert_eq!(
        count, 300,
        "the WAITI-parked window must end on the parked core's timer edge"
    );
}

#[test]
fn debug_run_adapter_uses_unified_dual_core_execution() {
    let mut machine = counting_dual_core_machine();

    assert_eq!(machine.run(Some(4)).unwrap(), StopReason::MaxStepsReached);
    assert_eq!(machine.cpu.steps, 4);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 4);
    assert_eq!(machine.total_cycles, 4);
}

#[test]
fn cycle_limit_stops_at_atomic_batch_boundary() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.config.peripheral_tick_interval = 64;

    let report = machine
        .advance(AdvanceRequest::run(None).with_cycle_limit(3))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::CycleLimit);
    assert_eq!(report.elapsed_cycles, 3);
    assert_eq!(report.fuel_consumed, 3);
}

#[test]
fn zero_cycle_limit_does_not_mutate_machine() {
    let mut machine = counting_dual_core_machine();
    let before = serde_json::to_value(machine.snapshot()).unwrap();

    let report = machine
        .advance(AdvanceRequest::run(None).with_cycle_limit(0))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::CycleLimit);
    assert_eq!(report.fuel_consumed, 0);
    assert_eq!(report.elapsed_cycles, 0);
    assert_eq!(serde_json::to_value(machine.snapshot()).unwrap(), before);
    assert_eq!(machine.step_profile(), StepProfile::default());
}

#[test]
fn fuel_wins_when_fuel_and_cycle_limits_are_reached_together() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());

    let report = machine
        .advance(AdvanceRequest::run(Some(3)).with_cycle_limit(3))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!((report.fuel_consumed, report.elapsed_cycles), (3, 3));
}

#[test]
fn breakpoint_wins_when_reached_exactly_at_fuel_limit() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.add_breakpoint(4);

    let report = machine.advance(AdvanceRequest::run(Some(2))).unwrap();

    assert_eq!(report.stop, AdvanceStop::Breakpoint(4));
    assert_eq!(report.fuel_consumed, 2);
    assert_eq!(report.primary_steps, 2);
    assert_eq!(report.elapsed_cycles, 2);
    assert_eq!(machine.last_breakpoint, Some(4));

    let mut adapter = Machine::new(CountingCpu::default(), SystemBus::new());
    adapter.add_breakpoint(4);
    assert_eq!(adapter.run(Some(2)).unwrap(), StopReason::Breakpoint(4));
}

#[test]
fn honor_breakpoint_stops_before_current_pc_and_inside_wide_window() {
    let mut current = Machine::new(CountingCpu::default(), SystemBus::new());
    current.add_breakpoint(0);
    let report = current.advance(AdvanceRequest::run(Some(8))).unwrap();
    assert_eq!(report.stop, AdvanceStop::Breakpoint(0));
    assert_eq!(report.primary_steps, 0);

    let mut inside = Machine::new(CountingCpu::default(), SystemBus::new());
    inside.config.peripheral_tick_interval = 64;
    inside.add_breakpoint(4);
    let report = inside.advance(AdvanceRequest::run(Some(8))).unwrap();
    assert_eq!(report.stop, AdvanceStop::Breakpoint(4));
    assert_eq!(report.primary_steps, 2);
    assert_eq!(inside.cpu.pc, 4);
}

#[test]
fn ignore_breakpoints_neither_stops_nor_touches_sticky_state() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.add_breakpoint(0);
    machine.last_breakpoint = Some(0);

    let report = machine
        .advance(AdvanceRequest::run(Some(2)).with_breakpoints(BreakpointPolicy::Ignore))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.primary_steps, 2);
    assert_eq!(machine.last_breakpoint, Some(0));
}

#[test]
fn ignored_single_at_sticky_halted_pc_preserves_rearm_sequence() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.cpu.halt();
    machine.add_breakpoint(0);
    assert_eq!(
        machine.advance(AdvanceRequest::run(Some(1))).unwrap().stop,
        AdvanceStop::Breakpoint(0)
    );

    machine.advance(AdvanceRequest::single()).unwrap();
    assert_eq!(machine.last_breakpoint, Some(0));
    assert_eq!(
        machine.advance(AdvanceRequest::run(Some(1))).unwrap().stop,
        AdvanceStop::Breakpoint(0)
    );
}

#[test]
fn zero_progress_restores_clocks_and_does_not_profile_a_batch() {
    let mut machine = Machine::new(
        CountingCpu {
            zero_batch: true,
            ..Default::default()
        },
        SystemBus::new(),
    );
    machine.total_cycles = 9;
    machine.bus.set_current_cycle(9);

    let report = machine.advance(AdvanceRequest::run(Some(4))).unwrap();

    assert_eq!(report.stop, AdvanceStop::NoProgress);
    assert_eq!(report.primary_steps, 0);
    assert_eq!(report.cpu_batches, 0);
    assert_eq!(machine.total_cycles, 9);
    assert_eq!(machine.bus.current_cycle, 9);
    assert_eq!(machine.step_profile(), StepProfile::default());
}

#[test]
fn debug_reset_resets_both_cores() {
    let mut machine = counting_dual_core_machine();
    machine.cpu.pc = 0x1111;
    machine.cpu.sp = 0x2222;
    machine.cpu.steps = 3;
    machine.cpu.pending.push(1);
    machine.cpu.halted = true;
    let secondary = machine.cpu_secondary.as_mut().unwrap();
    secondary.pc = 0x3333;
    secondary.sp = 0x4444;
    secondary.steps = 5;
    secondary.pending.push(2);
    secondary.halted = true;

    DebugControl::reset(&mut machine).unwrap();

    assert_eq!(
        (machine.cpu.pc, machine.cpu.sp, machine.cpu.steps),
        (0, 0, 0)
    );
    assert!(machine.cpu.pending.is_empty());
    assert!(!machine.cpu.halted);
    let secondary = machine.cpu_secondary.as_ref().unwrap();
    assert_eq!((secondary.pc, secondary.sp, secondary.steps), (0, 0, 0));
    assert!(secondary.pending.is_empty());
    assert!(!secondary.halted);
}

#[test]
fn zero_tick_interval_matches_interval_one() {
    let mut zero = Machine::new(CountingCpu::default(), SystemBus::new());
    let mut one = Machine::new(CountingCpu::default(), SystemBus::new());
    zero.config.peripheral_tick_interval = 0;
    one.config.peripheral_tick_interval = 1;

    let zero_report = zero.advance(AdvanceRequest::run(Some(3))).unwrap();
    let one_report = one.advance(AdvanceRequest::run(Some(3))).unwrap();

    assert_eq!(zero_report, one_report);
    assert_eq!(zero.cpu.steps, one.cpu.steps);
    assert_eq!(zero.total_cycles, one.total_cycles);
    assert_eq!(zero.step_profile(), one.step_profile());
}

#[test]
fn primary_error_in_single_mode_preserves_precommit_state() {
    let mut machine = Machine::new(
        CountingCpu {
            fail_step: true,
            ..Default::default()
        },
        SystemBus::new(),
    );

    let error = machine.advance(AdvanceRequest::single()).unwrap_err();

    assert!(matches!(
        error,
        SimulationError::Other(ref message)
            if message == "CountingCpu injected step failure"
    ));
    assert_eq!(machine.total_cycles, 1);
    // The bus clock is published BEFORE the cycle is charged (the cycle the
    // instruction executes in), on every execution mode — see
    // `execute_cpu_window_inner`.
    assert_eq!(machine.bus.current_cycle, 0);
    assert_eq!(machine.step_profile(), StepProfile::default());
}

#[test]
fn cpu_error_preserves_pending_scb_reset_and_aircr_fields() {
    const AIRCR: u64 = 0xE000_ED0C;
    const PRIGROUP: u32 = 5 << 8;
    let mut bus = SystemBus::new();
    let (_cpu, _nvic) = crate::system::cortex_m::configure_cortex_m(&mut bus);
    let mut machine = Machine::new(
        CountingCpu {
            fail_step: true,
            ..Default::default()
        },
        bus,
    );
    machine
        .bus
        .write_u32(AIRCR, (0x05fa << 16) | PRIGROUP | (1 << 2))
        .unwrap();

    assert!(machine.advance(AdvanceRequest::run(Some(1))).is_err());

    assert_eq!(machine.bus.read_u32(AIRCR).unwrap() & 0x700, PRIGROUP);
    assert_ne!(machine.bus.read_u32(AIRCR).unwrap() & (1 << 2), 0);
}

#[test]
fn mid_batch_error_keeps_cpu_partial_progress_uncommitted() {
    let mut machine = Machine::new(
        CountingCpu {
            fail_batch_after: Some(2),
            ..Default::default()
        },
        SystemBus::new(),
    );
    machine.config.peripheral_tick_interval = 64;

    assert!(machine.advance(AdvanceRequest::run(Some(4))).is_err());
    assert_eq!(machine.cpu.steps, 2);
    assert_eq!(machine.total_cycles, 0);
    assert_eq!(machine.bus.current_cycle, 0);
    assert_eq!(machine.step_profile(), StepProfile::default());
}

fn rtc_reset_machine() -> Machine<CountingCpu> {
    use crate::peripherals::esp32::rtc_cntl::RtcCntl;

    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "rtc_cntl",
        u64::from(RtcCntl::BASE),
        0x1000,
        None,
        Box::new(RtcCntl::new()),
    );
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.config.peripheral_tick_interval = 64;
    machine
        .bus
        .write_u32(u64::from(RtcCntl::BASE), 1 << 31)
        .unwrap();
    machine
}

#[test]
fn rtc_reset_is_drained_at_the_first_unified_boundary() {
    let mut machine = rtc_reset_machine();

    let report = machine.advance(AdvanceRequest::run(Some(8))).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.fuel_consumed, 8);
    assert_eq!(report.primary_steps, 8);
    assert_eq!(report.secondary_steps, 0);
    assert_eq!(report.elapsed_cycles, 8);
    assert_eq!(report.idle_cycles, 0);
    // Quantum-1 only while SW_SYS_RST is latched; remaining fuel batches under
    // tick_interval 64 once the latch is drained.
    assert_eq!(report.cpu_batches, 2);
    assert_eq!(machine.cpu.pc, 0x4000_0400 + 14);
    assert_eq!(machine.cpu.sp, 0x3FFE_0000);
}

#[test]
fn rtc_reset_is_drained_through_debug_run_adapter() {
    let mut machine = rtc_reset_machine();

    assert_eq!(machine.run(Some(8)).unwrap(), StopReason::MaxStepsReached);
    assert_eq!(machine.cpu.pc, 0x4000_0400 + 14);
    assert_eq!(machine.cpu.sp, 0x3FFE_0000);
}

#[test]
fn run_batch_cap_one_preserves_paused_push_last_write_wins() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.cpu.push_level = Some(false);
    arm_synthetic_push_channel(&mut machine);
    machine.bus.logic_tap.push(0, true);

    let report = machine
        .advance(
            AdvanceRequest::run(Some(1))
                .with_batch_cap(NonZeroU32::new(1).unwrap())
                .with_breakpoints(BreakpointPolicy::Ignore),
        )
        .unwrap();

    assert_eq!(report.cpu_batches, 1);
    assert!(machine.logic_read_edges(0).edges.is_empty());
}

#[test]
fn push_capture_does_not_clamp_scb_free_auto_batch() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.config.peripheral_tick_interval = 64;
    machine.cpu.push_level = Some(true);
    arm_synthetic_push_channel(&mut machine);

    let request = AdvanceRequest::run(Some(8));
    assert_eq!(request.batch_policy(), BatchPolicy::Auto);
    let report = machine.advance(request).unwrap();
    let profile = machine.step_profile();
    let edges = machine.logic_read_edges(0).edges;

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.primary_steps, 8);
    assert_eq!(report.cpu_batches, 1);
    assert_eq!(profile.cpu_instructions, 8);
    assert_eq!(profile.cpu_batches, 1);
    assert_eq!(machine.total_cycles, 8);
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].ch, edges[0].cycle, edges[0].value), (0, 1, true));
    assert!(profile.cpu_batches < profile.cpu_instructions);
}

#[test]
fn run_dual_stamps_both_cores_at_one_end_boundary() {
    let mut machine = counting_dual_core_machine();
    machine.cpu.push_level = Some(true);
    machine.cpu_secondary.as_mut().unwrap().push_level = Some(false);
    arm_synthetic_push_channel(&mut machine);

    let report = machine.advance(AdvanceRequest::run(Some(1))).unwrap();

    assert_eq!((report.primary_steps, report.secondary_steps), (1, 1));
    assert!(
        machine.logic_read_edges(0).edges.is_empty(),
        "primary true and secondary false at the same end boundary collapse to the final level"
    );
}

#[derive(Debug)]
struct CostTicker;

impl crate::Peripheral for CostTicker {
    fn read(&self, _offset: u64) -> SimResult<u8> {
        Ok(0)
    }

    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }

    fn tick(&mut self) -> crate::PeripheralTickResult {
        crate::PeripheralTickResult {
            cycles: 1,
            ..Default::default()
        }
    }
}

#[test]
fn cycle_limit_allows_atomic_boundary_tick_cost_overshoot() {
    let mut bus = SystemBus::new();
    bus.add_peripheral("cost", 0x5100_0000, 0x100, None, Box::new(CostTicker));
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.config.peripheral_tick_interval = 1;

    let report = machine
        .advance(AdvanceRequest::run(None).with_cycle_limit(1))
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::CycleLimit);
    assert_eq!(report.primary_steps, 1);
    assert_eq!(report.fuel_consumed, 1);
    assert_eq!(report.elapsed_cycles, 2);
    assert_eq!(machine.step_profile().peripheral_ticks, 1);
}

#[cfg(feature = "event-scheduler")]
#[test]
fn idle_fast_forward_is_reconciled_in_report_and_cpu() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(5),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;

    let report = machine.advance(AdvanceRequest::run(Some(5))).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.fuel_consumed, 5);
    assert_eq!(report.idle_cycles, 5);
    assert_eq!(report.primary_steps, 0);
    assert_eq!(report.cpu_batches, 0);
    assert_eq!(report.elapsed_cycles, 5);
    assert_eq!(machine.cpu.idle_skipped, 5);
    assert_eq!(machine.idle_fast_forward_cycles_skipped, 5);
}

/// On an active single core with no WFI/poll-loop candidate, neither the idle
/// fast-forward probe nor the commit boundary should drain an empty scheduler.
#[test]
fn active_cpu_skips_redundant_idle_scheduler_preflight() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.config.idle_fast_forward_enabled = true;

    // The first advance performs scheduler bootstrap; start profiling only
    // once the machine is in its steady state.
    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::start();
    let report = machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::stop();

    assert_eq!(report.primary_steps, 1);
    assert_eq!(machine.total_cycles, 2);
    assert_eq!(
        crate::profile::snapshot().sched_calls,
        0,
        "an empty, bootstrapped scheduler needs no preflight or boundary drain"
    );
}

#[test]
fn steady_state_empty_scheduler_skips_each_cpu_window_drain() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(CountingCpu::default(), bus);

    // Bootstrap once before profiling the steady-state empty scheduler.
    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::start();
    let report = machine
        .advance(AdvanceRequest::run(Some(4)).with_batch_cap(NonZeroU32::new(1).unwrap()))
        .unwrap();
    crate::profile::stop();

    assert_eq!(report.primary_steps, 4);
    assert_eq!(report.fuel_consumed, 4);
    assert_eq!(machine.total_cycles, 5);
    assert_eq!(
        crate::profile::snapshot().sched_calls,
        0,
        "a bootstrapped scheduler with no due or buffered work needs no boundary drain"
    );
}

#[test]
fn active_cpu_keeps_idle_preflight_for_due_or_buffered_events() {
    let expected_scheduler_calls = if crate::cycle_clock::event_scheduler_enabled() {
        1
    } else {
        0
    };
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.config.idle_fast_forward_enabled = true;

    // Bootstrap the scheduler before arranging a due-now heap event.
    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    machine.sched.schedule(machine.total_cycles, 0, 0);
    crate::profile::start();
    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::stop();
    assert_eq!(
        crate::profile::snapshot().sched_calls,
        expected_scheduler_calls,
        "a due-now heap event is drained by preflight before the CPU window"
    );

    // A buffered peripheral event is not visible in the scheduler heap until
    // preflight drains it, so preflight must retain its full drain path.
    machine
        .bus
        .pending_schedule
        .push((0, machine.total_cycles, 0));
    crate::profile::start();
    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::stop();
    assert_eq!(
        crate::profile::snapshot().sched_calls,
        expected_scheduler_calls,
        "a buffered event is enqueued and drained before the CPU window, not again at commit"
    );
}

fn timer_poll_machine() -> Machine<CountingCpu> {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.add_peripheral(
        "systimer",
        0x6002_3000,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32s3::systimer::Systimer::new(
            160_000_000,
        )),
    );
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.config.idle_fast_forward_enabled = true;
    machine
}

/// Model the MMIO evidence left by a completed CPU window that only sampled
/// the free-running counter. Use actual peripheral accesses so the shared
/// access classification, rather than a board-specific hint, permits the skip.
fn sample_timer_poll(machine: &mut Machine<CountingCpu>) {
    machine.bus.reset_mmio_activity_counters();
    machine.bus.write_u32(0x6002_3004, 1 << 30).unwrap();
    machine.bus.read_u32(0x6002_3044).unwrap();
}

#[test]
fn active_cpu_keeps_idle_preflight_for_timer_poll_activity() {
    let expected_scheduler_calls = if crate::cycle_clock::event_scheduler_enabled() {
        1
    } else {
        0
    };
    let mut machine = timer_poll_machine();
    let systimer = machine
        .bus
        .find_peripheral_index_by_name("systimer")
        .unwrap();

    machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    machine.bus.note_mmio_activity(systimer, 0x04);
    machine.bus.note_mmio_activity(systimer, 0x44);
    crate::profile::start();
    let report = machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    crate::profile::stop();

    assert_eq!(report.primary_steps, 1);
    assert_eq!(
        crate::profile::snapshot().sched_calls,
        expected_scheduler_calls,
        "timer-poll evidence must be consumed by idle preflight before it is reset"
    );
}

/// A responsive call must leave room to skip virtual time while bounding
/// actual execution, instead of exhausting fuel on one CPU window.
#[test]
fn timer_poll_work_limit_preserves_fast_forward_and_consumes_evidence() {
    for work in [250, 1000] {
        let mut machine = timer_poll_machine();
        for _ in 0..4 {
            sample_timer_poll(&mut machine);
            let report = machine
                .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(work))
                .unwrap();

            assert_eq!(report.stop, AdvanceStop::WorkLimit);
            if crate::cycle_clock::event_scheduler_enabled() {
                assert!(report.idle_cycles > work);
                assert_eq!(report.primary_steps, work - 1);
            } else {
                assert_eq!(report.idle_cycles, 0);
                assert_eq!(report.primary_steps, work);
            }
            assert_eq!(report.elapsed_cycles, report.fuel_consumed);
        }

        // A skip consumes the evidence. A later call with no fresh timer
        // accesses must resume the CPU instead of starving it.
        let report = machine
            .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(work))
            .unwrap();
        assert_eq!(report.stop, AdvanceStop::WorkLimit);
        assert_eq!(report.idle_cycles, 0);
        assert_eq!(report.primary_steps, work);
        assert_eq!(report.elapsed_cycles, work);
    }
}

/// A one-unit work budget permits one idle boundary, even when it advances
/// 1500 virtual cycles. The scheduled IRQ still lands at its exact deadline.
#[test]
fn timer_poll_work_limit_preserves_scheduled_irq_deadline() {
    let mut machine = timer_poll_machine();
    // SYSTIMER runs at 16 MHz, so 150 ticks are 1500 cycles at 160 MHz.
    machine.bus.write_u32(0x6002_3064, 1).unwrap();
    machine.bus.write_u32(0x6002_301c, 0).unwrap();
    machine.bus.write_u32(0x6002_3020, 150).unwrap();
    machine.bus.write_u32(0x6002_3050, 1).unwrap();
    let conf = machine.bus.read_u32(0x6002_3000).unwrap();
    machine
        .bus
        .write_u32(0x6002_3000, conf | (1 << 24))
        .unwrap();

    sample_timer_poll(&mut machine);
    let first = machine
        .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(1))
        .unwrap();
    assert_eq!(first.stop, AdvanceStop::WorkLimit);
    let scheduler = crate::cycle_clock::event_scheduler_enabled();
    assert_eq!(first.idle_cycles, if scheduler { 1500 } else { 0 });
    assert_eq!(first.elapsed_cycles, if scheduler { 1500 } else { 1 });
    assert_eq!(machine.cpu.first_pending_at_cycle, None);
    assert_eq!(
        machine.bus.read_u32(0x6002_3070).unwrap(),
        u32::from(scheduler)
    );

    machine
        .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(2000))
        .unwrap();
    assert_eq!(machine.bus.read_u32(0x6002_3070).unwrap(), 1);
    assert_eq!(machine.cpu.first_pending_at_cycle, Some(1500));
}

#[test]
fn work_limit_bounds_cpu_quanta_and_custom_window_runners() {
    for work in [250, 1000] {
        for custom_runner in [false, true] {
            let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty());
            machine.config.peripheral_tick_interval = 1024;
            let request = AdvanceRequest::run(Some(50_000)).with_work_limit(work);
            let report = if custom_runner {
                machine.advance_with_window_runner(request, |cpu, bus, observers, config, count| {
                    cpu.step_batch(bus, observers, config, count)
                })
            } else {
                machine.advance(request)
            }
            .unwrap();
            assert_eq!(report.stop, AdvanceStop::WorkLimit);
            assert_eq!(report.primary_steps, work);
            assert_eq!(report.fuel_consumed, work);
            assert_eq!(report.elapsed_cycles, work);
        }
    }
}

#[test]
fn work_limit_bounds_timed_core_tick_fill() {
    let mut machine = Machine::new(
        CountingCpu {
            step_cycles: 1,
            max_step_cycles_hint: 4,
            ..Default::default()
        },
        SystemBus::empty(),
    );
    machine.config.peripheral_tick_interval = 64;
    // The initial conservative window is 64 / 4 = 16. Tick filling may
    // execute five more cheap instructions, but must not fill all 64 cycles.
    let report = machine
        .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(21))
        .unwrap();
    assert_eq!(report.stop, AdvanceStop::WorkLimit);
    assert_eq!(report.primary_steps, 21);
    assert_eq!(report.elapsed_cycles, 21);
}

#[test]
fn work_limit_charges_each_idle_boundary_including_zero_retirement_waits() {
    for enters_wait in [false, true] {
        let cpu = CountingCpu {
            zero_batch: enters_wait,
            idle_budget_after_zero: enters_wait.then_some(5),
            idle_budget: (!enters_wait).then_some(5),
            ..Default::default()
        };
        let mut machine = Machine::new(cpu, SystemBus::empty());
        machine.config.idle_fast_forward_enabled = true;
        let report = machine
            .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(3))
            .unwrap();
        if crate::cycle_clock::event_scheduler_enabled() {
            assert_eq!(report.stop, AdvanceStop::WorkLimit);
            assert_eq!(report.idle_cycles, 15);
            assert_eq!(report.primary_steps, 0);
        } else if enters_wait {
            assert_eq!(report.stop, AdvanceStop::NoProgress);
            assert_eq!(report.elapsed_cycles, 0);
        } else {
            assert_eq!(report.stop, AdvanceStop::WorkLimit);
            assert_eq!(report.primary_steps, 3);
        }
    }
}

#[test]
fn zero_work_limit_cannot_advance_a_core_held_in_reset() {
    let mut bus = SystemBus::empty();
    bus.supply = crate::power::SupplySupervisor::new(Some(labwired_config::SupplyMonitor {
        por_rising_v: 1.72,
        pdr_falling_v: 1.68,
        bor_levels: Default::default(),
        bor_level: None,
    }));
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.attach_supply();
    assert!(machine.bus.supply.is_held());
    let report = machine
        .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(0))
        .unwrap();
    assert_eq!(report.stop, AdvanceStop::WorkLimit);
    assert_eq!(report.elapsed_cycles, 0);
    assert_eq!(machine.total_cycles, 0);
    let report = machine
        .advance(AdvanceRequest::run(Some(50_000)).with_work_limit(1))
        .unwrap();
    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.idle_cycles, 50_000);
}

/// The skip moves machine time without stepping either core. With the
/// secondary running (an ESP32 loopTask on APP_CPU while PRO_CPU sits in
/// WAITI), a skip takes that time away from it: the primary's idle budget
/// alone must not skip. Holds with and without `event-scheduler` (without it
/// nothing skips), so it carries no cfg.
#[test]
fn idle_fast_forward_waits_for_an_active_secondary() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(5),
            ..Default::default()
        },
        bus,
    )
    .with_secondary_cpu(CountingCpu::default());
    machine.config.idle_fast_forward_enabled = true;

    let report = machine.advance(AdvanceRequest::run(Some(5))).unwrap();

    assert_eq!(
        report.idle_cycles, 0,
        "an active secondary must run, not be skipped"
    );
    assert_eq!(machine.idle_fast_forward_cycles_skipped, 0);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 5);
}

/// Both cores parked: the skip runs, and the parked secondary's clock moves
/// with it (its CCOUNT is the FreeRTOS tick source on APP_CPU).
#[cfg(feature = "event-scheduler")]
#[test]
fn idle_fast_forward_moves_a_parked_secondary_with_the_primary() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(5),
            ..Default::default()
        },
        bus,
    )
    .with_secondary_cpu(CountingCpu {
        parked: true,
        idle_budget: Some(u64::MAX),
        ..Default::default()
    });
    machine.config.idle_fast_forward_enabled = true;

    let report = machine.advance(AdvanceRequest::run(Some(5))).unwrap();

    assert_eq!(report.idle_cycles, 5);
    assert_eq!(machine.cpu.idle_skipped, 5);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().idle_skipped, 5);
}

#[cfg(feature = "event-scheduler")]
#[test]
fn ignored_breakpoint_does_not_block_idle_fast_forward() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(3),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    machine.add_breakpoint(0);

    let report = machine
        .advance(AdvanceRequest::run(Some(3)).with_breakpoints(BreakpointPolicy::Ignore))
        .unwrap();

    assert_eq!(report.idle_cycles, 3);
    assert_eq!(machine.cpu.steps, 0);
    assert_eq!(machine.last_breakpoint, None);
}

#[cfg(feature = "event-scheduler")]
#[test]
fn honored_breakpoint_does_not_block_idle_fast_forward() {
    // The skip moves time, not the pc, so a debugged run keeps it: a
    // breakpoint elsewhere must not turn an idle wait into one step per cycle.
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(3),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    machine.add_breakpoint(0x100);

    let report = machine.advance(AdvanceRequest::run(Some(3))).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.idle_cycles, 3);
    assert_eq!(machine.cpu.steps, 0);
}

#[test]
fn breakpoint_on_the_secondary_core_stops_the_run() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().pc = 0x40;
    machine.add_breakpoint(0x44);

    let report = machine.advance(AdvanceRequest::run(Some(16))).unwrap();

    // Lockstep: core 1 reaches 0x44 after two instructions, before running it.
    assert_eq!(report.stop, AdvanceStop::Breakpoint(0x44));
    assert_eq!(report.primary_steps, 2);
    assert_eq!(machine.breakpoint_core, 1);
    assert_eq!(machine.last_breakpoint_secondary, Some(0x44));
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().pc, 0x44);

    // The next run steps past it and the primary's own breakpoint wins again.
    machine.add_breakpoint(8);
    let report = machine.advance(AdvanceRequest::run(Some(16))).unwrap();
    assert_eq!(report.stop, AdvanceStop::Breakpoint(8));
    assert_eq!(machine.breakpoint_core, 0);
    assert_eq!(machine.last_breakpoint_secondary, None);
}

#[cfg(feature = "event-scheduler")]
#[test]
fn terminal_idle_skip_flushes_pending_push_observation() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(2),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    arm_synthetic_push_channel(&mut machine);
    machine.bus.logic_tap.push(0, true);

    let report = machine.advance(AdvanceRequest::run(Some(2))).unwrap();

    assert_eq!(report.idle_cycles, 2);
    assert_eq!(machine.logic_read_edges(0).edges.len(), 1);
}

#[test]
fn debug_run_adapter_matches_advance_single_core_contract() {
    let mut adapter = Machine::new(CountingCpu::default(), SystemBus::new());
    let mut direct = Machine::new(CountingCpu::default(), SystemBus::new());
    adapter.config.peripheral_tick_interval = 64;
    direct.config.peripheral_tick_interval = 64;

    let adapter_stop = adapter.run(Some(7)).unwrap();
    let report = direct.advance(AdvanceRequest::run(Some(7))).unwrap();

    assert_eq!(adapter_stop, StopReason::MaxStepsReached);
    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.fuel_consumed, 7);
    assert_eq!(report.primary_steps, 7);
    assert_eq!(report.secondary_steps, 0);
    assert_eq!(report.elapsed_cycles, 7);
    assert_eq!(report.idle_cycles, 0);
    assert_eq!(report.cpu_batches, 1);
    assert_eq!(
        serde_json::to_value(direct.cpu.snapshot()).unwrap(),
        serde_json::to_value(adapter.cpu.snapshot()).unwrap()
    );
    assert_eq!(
        serde_json::to_value(direct.snapshot()).unwrap(),
        serde_json::to_value(adapter.snapshot()).unwrap()
    );
    assert_eq!(direct.total_cycles, adapter.total_cycles);
    assert_eq!(direct.bus.current_cycle, adapter.bus.current_cycle);
    assert_eq!(direct.step_profile(), adapter.step_profile());
}

#[test]
fn step_adapter_matches_advance_single_contract() {
    let mut adapter = counting_dual_core_machine();
    let mut direct = counting_dual_core_machine();

    adapter.step().unwrap();
    let report = direct.advance(AdvanceRequest::single()).unwrap();

    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!((report.primary_steps, report.secondary_steps), (1, 1));
    assert_eq!(report.fuel_consumed, 1);
    assert_eq!(report.elapsed_cycles, 1);
    assert_eq!(report.idle_cycles, 0);
    assert_eq!(report.cpu_batches, 1);
    assert_eq!(
        serde_json::to_value(direct.cpu.snapshot()).unwrap(),
        serde_json::to_value(adapter.cpu.snapshot()).unwrap()
    );
    assert_eq!(
        serde_json::to_value(direct.cpu_secondary.as_ref().unwrap().snapshot()).unwrap(),
        serde_json::to_value(adapter.cpu_secondary.as_ref().unwrap().snapshot()).unwrap()
    );
    assert_eq!(
        serde_json::to_value(direct.snapshot()).unwrap(),
        serde_json::to_value(adapter.snapshot()).unwrap()
    );
    assert_eq!(direct.total_cycles, adapter.total_cycles);
    assert_eq!(direct.bus.current_cycle, adapter.bus.current_cycle);
    assert_eq!(direct.step_profile(), adapter.step_profile());
}

fn arm_synthetic_push_channel(machine: &mut Machine<CountingCpu>) {
    machine.logic_capture.install(
        &[Some(crate::logic_capture::LogicSource::pad(usize::MAX, 0))],
        &[Some(false)],
        &[true],
    );
    machine.bus.logic_tap.clear_events();
    machine.bus.logic_tap.set_clock(machine.total_cycles + 1);
    machine.bus.logic_tap.set_armed(true);
}

#[test]
fn advance_single_preserves_paused_push_same_boundary_last_write_wins() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.cpu.push_level = Some(false);
    arm_synthetic_push_channel(&mut machine);

    machine.bus.logic_tap.push(0, true);
    machine.advance(AdvanceRequest::single()).unwrap();

    let batch = machine.logic_read_edges(0);
    assert!(
        batch.edges.is_empty(),
        "paused true then instruction false at one boundary must be invisible"
    );
    assert_eq!(machine.total_cycles, 1);
    assert_eq!(machine.bus.current_cycle, 1);
    assert_eq!(machine.step_profile().cpu_instructions, 1);
}

#[test]
fn advance_single_preserves_primary_accounting_on_secondary_error() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().fail_step = true;
    machine.config.peripheral_tick_interval = 1;

    let error = machine.advance(AdvanceRequest::single()).unwrap_err();

    assert!(matches!(
        error,
        SimulationError::Other(ref message)
            if message == "CountingCpu injected step failure"
    ));
    assert_eq!(machine.cpu.steps, 1);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 0);
    assert_eq!(machine.total_cycles, 1);
    // Pre-charge publication: the clock holds the instruction's own cycle.
    assert_eq!(machine.bus.current_cycle, 0);
    assert_eq!(machine.step_profile().cpu_instructions, 1);
    assert_eq!(machine.step_profile().cpu_batches, 1);
    assert_eq!(machine.step_profile().peripheral_ticks, 0);
}

fn assert_real_cpu_step_adapter_boundary<C: Cpu>(mut machine: Machine<C>, expected_pc: u32) {
    machine.step().unwrap();

    assert_eq!(machine.cpu.get_pc(), expected_pc);
    assert_eq!(machine.total_cycles, 1);
    assert_eq!(machine.bus.current_cycle, 1);
    assert_eq!(machine.step_profile().cpu_instructions, 1);
    assert_eq!(machine.step_profile().cpu_batches, 1);
}

#[test]
fn arm_step_adapter_commits_one_boundary() {
    let mut bus = SystemBus::new();
    let (mut cpu, _) = crate::system::cortex_m::configure_cortex_m(&mut bus);
    bus.write_u16(0, 0xBF00).unwrap();
    cpu.set_pc(0);

    assert_real_cpu_step_adapter_boundary(Machine::new(cpu, bus), 2);
}

#[test]
fn riscv_step_adapter_commits_one_boundary() {
    let mut bus = SystemBus::new();
    let mut cpu = crate::system::riscv::configure_riscv(&mut bus);
    bus.write_u32(0, 0x0000_0013).unwrap();
    cpu.set_pc(0);

    assert_real_cpu_step_adapter_boundary(Machine::new(cpu, bus), 4);
}

#[test]
fn xtensa_step_adapter_commits_one_boundary() {
    let mut bus = SystemBus::new();
    let mut cpu = crate::cpu::xtensa_lx7::XtensaLx7::new();
    bus.write_u8(0, 0x3d).unwrap();
    bus.write_u8(1, 0xf0).unwrap();
    cpu.set_pc(0);

    assert_real_cpu_step_adapter_boundary(Machine::new(cpu, bus), 2);
}

struct AppCpuBootAddrReset;

impl Drop for AppCpuBootAddrReset {
    fn drop(&mut self) {
        crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_BOOT_ADDR
            .with(|slot| slot.set(None));
    }
}

/// APP released in the MIDDLE of a coalesced reset-held window.
///
/// The coalesced path exists because a reset-held secondary cannot observe CPU
/// time, so host orchestration may be batched while peripherals keep per-cycle
/// visibility. That argument stops holding the instant the secondary is
/// released: from that instruction on it CAN observe time, and any further
/// primary instruction retired in the same window is one the released core
/// never got to interleave with.
///
/// So the coalesced window must END at the release rather than run to its
/// planned count; `advance` then continues in lockstep for any remaining fuel.
/// The two existing reset-held tests cover a window where the state never
/// changes; neither can see a window that should have been cut short.
#[test]
fn reset_held_release_ends_the_coalesced_window_at_the_release() {
    let _reset = AppCpuBootAddrReset;
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().halt();
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    // Firmware publishes the boot address on the 8th primary instruction, so
    // the release lands inside a window planned for 64.
    machine.cpu.release_appcpu_at_step = Some(8);

    let report = machine.advance(AdvanceRequest::run(Some(64))).unwrap();

    // The fully-held sibling finishes all 64 steps in ONE coalesced batch.
    // Ending that window at the release forces the remaining fuel onto the
    // lockstep path, so the run must take more than one batch.
    assert!(
        report.cpu_batches > 1,
        "expected the coalesced window to end at the release (then continue as          lockstep), but the whole run stayed in one batch ({})",
        report.cpu_batches
    );
    assert_eq!(
        report.primary_steps, 64,
        "fuel 64 must still be consumed; cutting the coalesced window is not a          stop of advance()"
    );
    assert_eq!(
        machine.total_cycles, 64,
        "cycles charged must match the instructions actually retired"
    );

    let cpu1 = machine.cpu_secondary.as_ref().unwrap();
    assert!(
        !cpu1.halted,
        "APP is still held after its boot address landed"
    );
    // One step at the release boundary inside the coalesced window, then one
    // per remaining primary instruction on the lockstep path (64 - 8 = 56).
    assert_eq!(
        cpu1.steps, 57,
        "APP must run once at the release boundary and then lockstep for the \
         remaining fuel -- the same place the reference path would have run it"
    );
}

#[test]
fn unified_single_releases_and_steps_app_cpu() {
    let _reset = AppCpuBootAddrReset;
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().halt();
    crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_BOOT_ADDR
        .with(|slot| slot.set(Some(0x4008_0000)));

    machine.advance(AdvanceRequest::single()).unwrap();

    let cpu1 = machine.cpu_secondary.as_ref().unwrap();
    assert!(!cpu1.halted);
    assert_eq!(cpu1.pc, 0x4008_0002);
    assert_eq!(cpu1.steps, 1);
}

/// The rom-boot reset edge releases the secondary core, and `Machine::advance`
/// is what acts on it — for EVERY driver, not just the one that remembered.
///
/// This lived in the native runner's step loop. On an ESP32-S3 a core left in
/// reset is not a missing core, it is a dead run: ESP-IDF's `start_other_core`
/// spins `while (!s_cpu_up[1]) esp_rom_delay_us(100)` before app_main, so the
/// run stops inside the mask ROM's `ets_delay_us` at 0x40041a76 with nothing on
/// the console past the boot banner — indistinguishable from a hung sketch.
///
/// Deleting the release arm at the top of `advance` must fail this test.
#[test]
fn rom_boot_reset_edge_releases_the_secondary_core() {
    use crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_RESET_RELEASED;

    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().halted = true;

    // No edge yet: a halted core stays halted, or the release is unconditional
    // and this test proves nothing.
    APPCPU_RESET_RELEASED.with(|s| s.set(false));
    machine.step().expect("step should succeed");
    assert!(
        machine.cpu_secondary.as_ref().unwrap().halted,
        "core 1 came out of reset with no reset edge to release it"
    );

    APPCPU_RESET_RELEASED.with(|s| s.set(true));
    machine.step().expect("step should succeed");
    assert!(
        !machine.cpu_secondary.as_ref().unwrap().halted,
        "the SYSTEM_CORE_1_RESETING edge did not release core 1"
    );
    assert!(
        !APPCPU_RESET_RELEASED.with(|s| s.get()),
        "the edge must be consumed, not left latched for the next boundary"
    );
}

#[test]
fn realtime_advance_sleeps_when_virtual_time_leads_wall() {
    let clock = crate::host_time::FakeClock::new();
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty())
        .with_host_clock(Box::new(clock.clone()));
    machine.config.host_time_mode = HostTimeMode::Realtime;
    machine.bus.cpu_hz = 1_000_000;

    // 1000 cycles at 1 MHz = 1 ms, the realtime threshold with wall origin 0.
    let report = machine.advance(AdvanceRequest::run(Some(1000))).unwrap();
    assert_eq!(report.stop, AdvanceStop::FuelLimit);
    assert_eq!(report.elapsed_cycles, 1000);
    let sleeps = clock.sleeps();
    assert_eq!(
        sleeps.len(),
        1,
        "expected one catch-up sleep, got {sleeps:?}"
    );
    assert_eq!(sleeps[0], Duration::from_millis(1));
}

#[test]
fn max_speed_advance_does_not_sleep() {
    let clock = crate::host_time::FakeClock::new();
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty())
        .with_host_clock(Box::new(clock.clone()));
    machine.config.host_time_mode = HostTimeMode::MaxSpeed;
    machine.bus.cpu_hz = 1_000_000;

    machine.advance(AdvanceRequest::run(Some(1000))).unwrap();
    assert!(clock.sleeps().is_empty());
}

/// A max-speed run must not read the host clock at all.
///
/// `advance` computes its wall origin before the loop. Doing that
/// unconditionally put a clock read on the single-step loop's per-instruction
/// path — the CLI drives `advance(AdvanceRequest::single())` once per step —
/// worth 91 Ir/step under callgrind, +8.5% on every ARM board in the
/// throughput gate. `pace_realtime` consumes the origin only in `Realtime`,
/// so the read has to be gated the same way.
#[test]
fn max_speed_advance_never_reads_the_host_clock() {
    let clock = crate::host_time::FakeClock::new();
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty())
        .with_host_clock(Box::new(clock.clone()));
    machine.config.host_time_mode = HostTimeMode::MaxSpeed;
    machine.bus.cpu_hz = 1_000_000;

    machine.step().expect("step should succeed");
    assert_eq!(
        clock.now_calls(),
        0,
        "max-speed step read the host clock; that read is a per-instruction \
         cost on the CLI single-step loop"
    );
}

#[test]
fn realtime_advance_cpu_hz_zero_does_not_sleep() {
    let clock = crate::host_time::FakeClock::new();
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty())
        .with_host_clock(Box::new(clock.clone()));
    machine.config.host_time_mode = HostTimeMode::Realtime;
    machine.bus.cpu_hz = 0;

    machine.advance(AdvanceRequest::run(Some(1000))).unwrap();
    assert!(clock.sleeps().is_empty());
}

/// An out-of-tree window runner — the browser JIT shape: core plans the
/// window, the runner retires it — must be indistinguishable from the
/// interpreter path at the machine boundary.
///
/// The runner here stands in for a compiled block search that always hits:
/// it executes exactly the planned window through `Cpu::step_batch`. What is
/// under test is the machine contract around it — window planning (tick
/// boundary clamp included), cycle accounting, peripheral tick cadence, and
/// interrupt delivery. A second dispatcher that ticked per compiled block,
/// or that forgot to clamp windows to the tick boundary, fails the counts.
#[test]
fn window_runner_matches_advance_tick_cadence() {
    // interval -> expected peripheral ticks over 97 cycles: every tick
    // boundary up to the final, unaligned cycle.
    for (interval, expected_ticks) in [(1u32, 97u32), (3, 32), (64, 1)] {
        let mut reference = Machine::new(CountingCpu::default(), SystemBus::new());
        let mut jitted = Machine::new(CountingCpu::default(), SystemBus::new());
        for machine in [&mut reference, &mut jitted] {
            machine.bus.add_peripheral(
                "every-tick-irq",
                0x5100_0000,
                0x100,
                Some(7),
                Box::new(EveryTickIrq),
            );
            machine.config.peripheral_tick_interval = interval;
            machine.bus.config.peripheral_tick_interval = interval;
        }

        let expected = reference.advance(AdvanceRequest::run(Some(97))).unwrap();
        let actual = jitted
            .advance_with_window_runner(
                AdvanceRequest::run(Some(97)),
                |cpu, bus, observers, config, count| cpu.step_batch(bus, observers, config, count),
            )
            .unwrap();

        assert_eq!(
            actual, expected,
            "interval {interval}: advance report diverged under a window runner"
        );
        assert_eq!(
            jitted.total_cycles, reference.total_cycles,
            "interval {interval}: cycle count"
        );
        assert_eq!(
            jitted.bus.current_cycle, reference.bus.current_cycle,
            "interval {interval}: published cycle"
        );
        assert_eq!(
            jitted.step_profile().peripheral_ticks,
            reference.step_profile().peripheral_ticks,
            "interval {interval}: peripheral tick count"
        );
        assert_eq!(
            jitted.step_profile().peripheral_ticks,
            u64::from(expected_ticks),
            "interval {interval}: tick cadence is the interpreter's"
        );
        assert_eq!(
            jitted.cpu.first_pending_at_step, reference.cpu.first_pending_at_step,
            "interval {interval}: interrupt visibility"
        );
    }
}

/// The runner seam is only for single-core `RunBatch` windows. Single-step
/// (cycle-publication timing) and dual-core (CPU lockstep) windows belong to
/// the in-tree path; consulting a runner there would either skip a core or
/// change single-step timing.
#[test]
fn window_runner_is_not_consulted_for_single_or_dual_core_windows() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    let report = machine
        .advance_with_window_runner(AdvanceRequest::single(), |_cpu, _bus, _obs, _cfg, _n| {
            panic!("single-step windows must stay on the in-tree path")
        })
        .unwrap();
    assert_eq!(report.elapsed_cycles, 1);
    assert_eq!(machine.cpu.steps, 1);

    let mut machine = counting_dual_core_machine();
    let report = machine
        .advance_with_window_runner(
            AdvanceRequest::run(Some(4)),
            |_cpu, _bus, _obs, _cfg, _n| panic!("dual-core windows must stay on the in-tree path"),
        )
        .unwrap();
    assert_eq!(report.elapsed_cycles, 4);
    assert_eq!(machine.cpu.steps, 4);
    assert_eq!(machine.cpu_secondary.as_ref().unwrap().steps, 4);
}

/// A runner that cannot retire an instruction — a compiled backend whose only
/// block is shorter than the plan is a normal miss, but a broken one must not
/// spin the advance loop forever.
#[test]
fn stuck_window_runner_reports_no_progress() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());

    let report = machine
        .advance_with_window_runner(
            AdvanceRequest::run(Some(64)),
            |_cpu, _bus, _obs, _cfg, _n| Ok(0),
        )
        .unwrap();

    assert_eq!(report.stop, AdvanceStop::NoProgress);
    assert_eq!(report.elapsed_cycles, 0);
    assert_eq!(report.primary_steps, 0);
}

#[derive(Debug)]
struct ScheduledResidentProbe {
    grid: bool,
    due: Option<u64>,
    arm_addresses: Vec<u64>,
    armed: bool,
    seen: Arc<std::sync::Mutex<Vec<(u64, u64)>>>,
}
impl crate::sim_input::SimInput for ScheduledResidentProbe {
    fn input_channels(&self) -> &[crate::sim_input::InputChannel] {
        &[]
    }
    fn set_input(&mut self, key: &str, _value: f64) -> Result<(), crate::sim_input::SimInputError> {
        Err(crate::sim_input::SimInputError::UnknownChannel(key.into()))
    }
}
impl crate::bus::BusResidentDevice for ScheduledResidentProbe {
    fn service(&mut self, pins: &mut dyn crate::bus::DevicePins, now: u64) {
        if !self.armed
            && self
                .arm_addresses
                .first()
                .is_some_and(|addr| pins.output_bit(*addr, 0) == Some(true))
        {
            self.due = Some(now + 20);
            self.armed = true;
        }
        let interval = pins.peripheral_tick_interval();
        self.service_scheduled_edges(pins, now, interval);
    }
    fn as_sim_input(&mut self) -> &mut dyn crate::sim_input::SimInput {
        self
    }
    fn id(&self) -> &str {
        "scheduled-probe"
    }
    fn needs_per_cycle_service(&self) -> bool {
        !self.grid
    }
    fn has_grid_schedules(&self) -> bool {
        self.grid
    }
    fn edge_service_addrs(&self) -> &[u64] {
        &self.arm_addresses
    }
    fn next_edge_deadline_cycle(&self, _now: u64, interval: u64) -> Option<u64> {
        self.due.map(|at| {
            if self.grid {
                at.div_ceil(interval) * interval
            } else {
                at
            }
        })
    }
    fn service_scheduled_edges(
        &mut self,
        pins: &mut dyn crate::bus::DevicePins,
        now: u64,
        interval: u64,
    ) {
        if self
            .next_edge_deadline_cycle(now, interval)
            .is_some_and(|at| at <= now)
        {
            self.seen
                .lock()
                .unwrap()
                .push((now, pins.peripheral_tick_interval()));
            self.due = None;
        }
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

fn attach_schedule_probe(
    machine: &mut Machine<CountingCpu>,
    grid: bool,
    due: u64,
) -> Arc<std::sync::Mutex<Vec<(u64, u64)>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    machine
        .bus
        .gpio_devices
        .push(Box::new(ScheduledResidentProbe {
            grid,
            due: Some(due),
            arm_addresses: Vec::new(),
            armed: false,
            seen: seen.clone(),
        }));
    seen
}

#[test]
fn resident_exact_deadline_runs_between_coarse_ticks() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    let seen = attach_schedule_probe(&mut machine, false, 3);
    machine.advance(AdvanceRequest::run(Some(8))).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(3, 64)]);
    assert_eq!(machine.bus.current_cycle, 8);
}

#[test]
fn exact_windows_run_at_one_cycle_while_the_walk_is_live() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.exact_batch_boundaries = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    machine.bus.recompute_walk_deletable();
    let wide = if machine.bus.legacy_walk_disabled {
        64
    } else {
        1
    };
    let intervals = |machine: &mut Machine<CountingCpu>| {
        machine.plan_cpu_window(AdvanceRequest::run(Some(2000)), 0, 0);
        (
            machine.config.peripheral_tick_interval,
            machine.bus.config.peripheral_tick_interval,
        )
    };
    assert_eq!(intervals(&mut machine), (wide, wide));

    // A dynamic model woke the walk (firmware started a walk-stepped timer).
    machine.bus.legacy_walk_disabled = false;
    assert_eq!(intervals(&mut machine), (1, 1));

    // The model went idle again and the walk was deleted.
    machine.bus.recompute_walk_deletable();
    assert_eq!(intervals(&mut machine), (wide, wide));
}

#[cfg(feature = "event-scheduler")]
#[test]
fn exact_windows_narrow_during_a_bus_transfer_and_reopen_afterward() {
    use crate::peripherals::nrf52::twim::Nrf52Twim;

    const TWIM: u64 = 0x4000_4000;
    let mut bus = SystemBus::empty();
    bus.add_peripheral("twim1", TWIM, 0x1000, None, Box::new(Nrf52Twim::new()));
    bus.recompute_walk_deletable();
    let mut machine = Machine::new(CountingCpu::default(), bus);
    machine.exact_batch_boundaries = true;
    machine.set_peripheral_tick_interval(1024);
    machine.bus.write_u32(TWIM + 0x500, 6).unwrap(); // ENABLE
    machine.bus.write_u32(TWIM + 0x524, 0x0640_0000).unwrap(); // 400 kHz
    machine.bus.write_u32(TWIM + 0x014, 1).unwrap(); // TASKS_STOP
    assert!(machine.bus.legacy_walk_disabled);

    // The bus pump runs even without the legacy walk. Repeated short
    // windows must not each charge 1024 cycles toward the 1440-cycle STOP.
    for _ in 0..4 {
        machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    }
    assert_eq!(machine.bus.read_u32(TWIM + 0x104).unwrap(), 0); // STOPPED
    assert_eq!(machine.config.peripheral_tick_interval, 1);
    assert_eq!(machine.bus.config.peripheral_tick_interval, 1);

    machine.advance(AdvanceRequest::run(Some(1500))).unwrap();
    assert_eq!(machine.bus.read_u32(TWIM + 0x104).unwrap(), 1);
    assert_eq!(machine.config.peripheral_tick_interval, 1024);
    assert_eq!(machine.bus.config.peripheral_tick_interval, 1024);
}

#[test]
fn resident_grid_clamps_parked_window_before_a_midwindow_arm() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.bus.legacy_walk_disabled = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    attach_schedule_probe(&mut machine, true, 500);
    let count = machine
        .plan_cpu_window(AdvanceRequest::run(Some(2000)), 0, 0)
        .steps;
    assert_eq!(
        count,
        if cfg!(feature = "event-scheduler") {
            64
        } else {
            1
        }
    );
}

#[test]
fn resident_grid_keeps_configured_grid_during_coalesced_tick() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.bus.legacy_walk_disabled = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    machine.total_cycles = 17;
    machine.bus.set_current_cycle(17);
    let seen = attach_schedule_probe(&mut machine, true, 25);
    machine.advance(AdvanceRequest::run(Some(47))).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(64, 64)]);
}

#[cfg(feature = "event-scheduler")]
#[test]
fn resident_grid_idle_skip_clamps_and_services_published_deadline() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.legacy_walk_disabled = true;
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(200),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    let seen = attach_schedule_probe(&mut machine, true, 25);
    let report = machine.advance(AdvanceRequest::run(Some(128))).unwrap();
    assert_eq!(report.primary_steps, 0);
    assert_eq!(report.idle_cycles, 128);
    assert_eq!(*seen.lock().unwrap(), vec![(64, 64)]);
}

#[test]
fn resident_grid_deadline_recomputes_when_configured_interval_changes() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::new());
    machine.bus.legacy_walk_disabled = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    let seen = attach_schedule_probe(&mut machine, true, 25);
    machine.advance(AdvanceRequest::run(Some(17))).unwrap();
    machine.config.peripheral_tick_interval = 20;
    machine.bus.config.peripheral_tick_interval = 20;
    machine.advance(AdvanceRequest::run(Some(23))).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(40, 20)]);
}

#[test]
fn resident_grid_armed_inside_parked_batch_is_serviced_at_first_grid() {
    let mut machine = counting_dual_core_machine();
    machine.cpu_secondary.as_mut().unwrap().parked = true;
    machine.bus.legacy_walk_disabled = true;
    machine.bus.add_peripheral(
        "grid-arm-gpio",
        0x4800_0000,
        0x400,
        None,
        Box::new(crate::peripherals::gpio::GpioPort::new_with_layout(
            crate::peripherals::gpio::GpioRegisterLayout::Stm32V2,
        )),
    );
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    machine.cpu.gpio_write_at_step = Some((3, 0x4800_0014, 1));
    let seen = attach_schedule_probe(&mut machine, true, 500);
    let probe = machine
        .bus
        .gpio_devices_of_mut::<ScheduledResidentProbe>()
        .next()
        .unwrap();
    probe.due = None;
    probe.arm_addresses.push(0x4800_0014);
    machine.advance(AdvanceRequest::run(Some(128))).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(64, 64)]);
}

#[test]
fn resident_exact_edge_inside_multicycle_instruction_waits_for_boundary() {
    let mut machine = Machine::new(
        CountingCpu {
            step_cycles: 4,
            ..Default::default()
        },
        SystemBus::new(),
    );
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    let seen = attach_schedule_probe(&mut machine, false, 2);
    let report = machine.advance(AdvanceRequest::run(Some(1))).unwrap();
    assert_eq!(report.primary_steps, 1);
    assert_eq!(report.elapsed_cycles, 4);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(4, 64)],
        "the engine cannot observe a pad inside an indivisible instruction"
    );
}

/// A DHT22 between reads, or (`start_frame`) one whose response frame was just
/// armed by a 1 ms start pulse.
fn idle_dht22(start_frame: bool) -> Box<dyn crate::bus::BusResidentDevice> {
    use crate::bus::{BusResidentDevice, DevicePins};
    use crate::peripherals::components::declarative_gpio::{BoundPin, DeclarativeGpioDevice};
    #[derive(Default)]
    struct Pads(u32);
    impl DevicePins for Pads {
        fn output_bit(&self, _addr: u64, bit: u8) -> Option<bool> {
            Some((self.0 >> bit) & 1 != 0)
        }
        fn drive_idr_bit(&mut self, _addr: u64, _bit: u8, _high: bool) {}
        fn drive_input_bit(&mut self, _addr: u64, _bit: u8, _high: bool) -> bool {
            false
        }
    }
    let desc = labwired_config::DeviceDescriptor::embedded("dht22")
        .unwrap()
        .unwrap();
    let pin = |addr| {
        vec![BoundPin {
            role: "DATA".into(),
            addr,
            bit: 0,
        }]
    };
    let mut dht = DeclarativeGpioDevice::new(
        "dht".into(),
        &desc,
        pin(0x10),
        pin(0x20),
        1_000_000,
        crate::peripherals::components::declarative_i2c::owned_channels(&desc),
    )
    .unwrap();
    if start_frame {
        let mut pads = Pads(1);
        dht.service(&mut pads, 0);
        pads.0 = 0;
        dht.service(&mut pads, 10);
        pads.0 = 1;
        dht.service(&mut pads, 1010);
    }
    Box::new(dht)
}

/// Idle cycles skipped over 8 steps of a CPU parked in WFI.
fn wfi_idle_cycles(dht: Option<Box<dyn crate::bus::BusResidentDevice>>) -> u64 {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.legacy_walk_disabled = true;
    bus.gpio_devices.extend(dht);
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(128),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    let report = machine.advance(AdvanceRequest::run(Some(8))).unwrap();
    report.idle_cycles
}

/// An idle DHT22 pins the bus cycle-accurate but skips WFI waits exactly as
/// an empty bus does (both zero where the build has no idle fast-forward).
#[test]
fn idle_exact_schedule_resident_allows_wfi_skip() {
    let dht = idle_dht22(false);
    assert!(dht.needs_per_cycle_service());
    assert_eq!(wfi_idle_cycles(Some(dht)), wfi_idle_cycles(None));
}

#[test]
fn in_flight_exact_schedule_blocks_wfi_skip() {
    assert_eq!(wfi_idle_cycles(Some(idle_dht22(true))), 0);
}

#[test]
fn resident_exact_edges_disable_idle_skipping() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.legacy_walk_disabled = true;
    let mut machine = Machine::new(
        CountingCpu {
            idle_budget: Some(128),
            ..Default::default()
        },
        bus,
    );
    machine.config.idle_fast_forward_enabled = true;
    machine.config.peripheral_tick_interval = 64;
    machine.bus.config.peripheral_tick_interval = 64;
    let seen = attach_schedule_probe(&mut machine, false, 3);
    let report = machine.advance(AdvanceRequest::run(Some(8))).unwrap();
    assert_eq!(report.primary_steps, 8);
    assert_eq!(report.idle_cycles, 0);
    assert_eq!(*seen.lock().unwrap(), vec![(3, 64)]);
}

#[test]
fn zero_retirement_single_restores_time_and_has_no_tick_or_profile() {
    let mut machine = Machine::new(
        CountingCpu {
            zero_batch: true,
            parked: true,
            ..Default::default()
        },
        SystemBus::new(),
    );
    machine.total_cycles = 9;
    machine.bus.set_current_cycle(9);
    arm_synthetic_push_channel(&mut machine);
    let report = machine.advance(AdvanceRequest::single()).unwrap();
    assert_eq!(report.stop, AdvanceStop::NoProgress);
    assert_eq!(report.primary_steps, 0);
    assert_eq!(report.elapsed_cycles, 0);
    assert_eq!(machine.total_cycles, 9);
    assert_eq!(machine.bus.current_cycle, 9);
    assert_eq!(machine.cpu.steps, 0);
    assert_eq!(machine.bus.logic_tap.clock(), 9);
    assert!(machine.logic_read_edges(0).edges.is_empty());
    assert_eq!(machine.step_profile(), StepProfile::default());
}

#[test]
fn waiting_without_deadline_never_charges_single_or_batch() {
    for single in [true, false] {
        for enabled in [true, false] {
            let mut machine = Machine::new(
                CountingCpu {
                    zero_batch: true,
                    parked: true,
                    ..Default::default()
                },
                SystemBus::new(),
            );
            machine.config.idle_fast_forward_enabled = enabled;
            machine.bus.config.idle_fast_forward_enabled = enabled;
            let report = machine
                .advance(if single {
                    AdvanceRequest::single()
                } else {
                    AdvanceRequest::run(Some(4))
                })
                .unwrap();
            assert_eq!(report.stop, AdvanceStop::NoProgress);
            assert_eq!(
                (
                    report.primary_steps,
                    report.elapsed_cycles,
                    report.fuel_consumed
                ),
                (0, 0, 0)
            );
            assert_eq!(machine.step_profile(), StepProfile::default());
        }
    }
}

#[cfg(feature = "event-scheduler")]
#[test]
fn newly_waiting_zero_retirement_can_advance_only_configured_idle_time() {
    // The empty bus permits the existing idle path. STM32 defaults retain
    // active legacy work, which must continue to block fast-forward.
    for safe in [false, true] {
        let mut machine = Machine::new(
            CountingCpu {
                zero_batch: true,
                idle_budget_after_zero: Some(12),
                ..Default::default()
            },
            if safe {
                SystemBus::empty()
            } else {
                SystemBus::new()
            },
        );
        machine.config.idle_fast_forward_enabled = true;
        machine.bus.config.idle_fast_forward_enabled = true;
        let report = machine.advance(AdvanceRequest::run(Some(4))).unwrap();
        assert_eq!(
            report.stop,
            if safe {
                AdvanceStop::FuelLimit
            } else {
                AdvanceStop::NoProgress
            }
        );
        assert_eq!(report.primary_steps, 0);
        assert_eq!(report.elapsed_cycles, if safe { 4 } else { 0 });
        assert_eq!(report.idle_cycles, if safe { 4 } else { 0 });
        assert_eq!(machine.cpu.steps, 0);
        assert_eq!(report.cpu_batches, 0);
    }
}

/// A manifest cap constrains both authoritative advance APIs even when a
/// native caller bypasses the setter and writes mismatched public configs.
/// Check executed tick cadence, not only the stored field.
#[test]
fn manifest_tick_cap_applies_before_native_and_custom_windows() {
    for (cap, requested, effective) in [
        (None, 64, 64),
        (NonZeroU32::new(32), 1024, 32),
        (NonZeroU32::new(32), 8, 8),
        (NonZeroU32::new(32), 0, 1),
    ] {
        let mut native = Machine::new(CountingCpu::default(), SystemBus::new());
        let mut custom = Machine::new(CountingCpu::default(), SystemBus::new());
        for machine in [&mut native, &mut custom] {
            machine.bus.max_peripheral_tick_interval = cap;
            machine.bus.add_peripheral(
                "every-tick-irq",
                0x5100_0000,
                0x100,
                Some(7),
                Box::new(EveryTickIrq),
            );
            machine.config.peripheral_tick_interval = requested;
            // Capped systems must synchronize this stale host-side setting.
            machine.bus.config.peripheral_tick_interval =
                if cap.is_some() { 999 } else { requested };
        }
        let expected = native.advance(AdvanceRequest::run(Some(97))).unwrap();
        let mut runner_calls = 0;
        let actual = custom
            .advance_with_window_runner(
                AdvanceRequest::run(Some(97)),
                |cpu, bus, observers, config, count| {
                    runner_calls += 1;
                    assert_eq!(config.peripheral_tick_interval, effective);
                    assert_eq!(bus.config.peripheral_tick_interval, effective);
                    assert!(count <= effective);
                    cpu.step_batch(bus, observers, config, count)
                },
            )
            .unwrap();
        assert_eq!(actual, expected);
        for machine in [&native, &custom] {
            assert_eq!(machine.cpu.steps, 97);
            assert_eq!(machine.config.peripheral_tick_interval, effective);
            assert_eq!(machine.bus.config.peripheral_tick_interval, effective);
            assert_eq!(
                machine.step_profile().peripheral_ticks,
                u64::from(97 / effective),
            );
        }
        if effective > 1 {
            assert!(runner_calls > 0, "custom execution path was not exercised");
        }
    }
}

#[test]
fn manifest_tick_cap_setter_reports_effective_interval_and_preserves_uncapped_requests() {
    let mut machine = Machine::new(CountingCpu::default(), SystemBus::empty());
    assert_eq!(machine.set_peripheral_tick_interval(2048), 2048);
    assert_eq!(machine.config.peripheral_tick_interval, 2048);
    assert_eq!(machine.bus.config.peripheral_tick_interval, 2048);
    machine.bus.max_peripheral_tick_interval = NonZeroU32::new(32);
    for (requested, effective) in [(2048, 32), (8, 8), (0, 1)] {
        assert_eq!(machine.set_peripheral_tick_interval(requested), effective);
        assert_eq!(machine.config.peripheral_tick_interval, effective);
        assert_eq!(machine.bus.config.peripheral_tick_interval, effective);
    }
}

#[test]
fn idle_skip_honors_secondary_budget() {
    let mut m = Machine::new(
        CountingCpu {
            idle_budget: Some(50),
            ..Default::default()
        },
        SystemBus::empty(),
    )
    .with_secondary_cpu(CountingCpu {
        parked: true,
        idle_budget: Some(7),
        ..Default::default()
    });
    m.config.idle_fast_forward_enabled = true;
    let skipped = m.try_idle_fast_forward(Some(50), 0).map(|s| s.cycles);
    let expected = crate::cycle_clock::event_scheduler_enabled().then_some(7);
    assert_eq!(skipped, expected);
    assert_eq!(m.cpu_secondary.unwrap().idle_skipped, expected.unwrap_or(0));
}

#[test]
fn idle_skip_waits_for_bus_assisted_dma() {
    #[derive(Debug)]
    struct Transfer(bool);
    impl crate::Peripheral for Transfer {
        fn read(&self, _: u64) -> SimResult<u8> {
            Ok(u8::from(self.0))
        }
        fn write(&mut self, _: u64, _: u8) -> SimResult<()> {
            Ok(())
        }
        fn uses_scheduler(&self) -> bool {
            true
        }
        fn needs_bus_tick(&self) -> bool {
            self.0
        }
        fn tick_with_bus(&mut self, _: &mut dyn Bus) {
            self.0 = false;
        }
    }
    let mut bus = SystemBus::empty();
    bus.add_peripheral("dma", 0x40000000, 4, None, Box::new(Transfer(true)));
    let mut m = Machine::new(
        CountingCpu {
            idle_budget: Some(50),
            ..Default::default()
        },
        bus,
    );
    m.config.idle_fast_forward_enabled = true;
    let report = m.advance(AdvanceRequest::run(Some(50))).unwrap();
    assert_eq!(m.bus.read_u8(0x40000000).unwrap(), 0);
    assert_eq!(
        report.idle_cycles,
        if crate::cycle_clock::event_scheduler_enabled() {
            49
        } else {
            0
        }
    );
}
