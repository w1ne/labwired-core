// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::trace::TraceBuffer;
use anyhow::{anyhow, Result};
use labwired_core::peripherals::esp_xtensa_common::rom_thunks;
use labwired_core::session::machine::SessionMachine;
use labwired_core::system::arch_policy::{machine_family, MachineFamily};
use labwired_core::trace::{InstructionTrace, MemoryWrite};
use labwired_core::{DebugControl, Machine};
use labwired_loader::source_step::{self, Local, SourceDebug, StepKind, StepOutcome};
use labwired_loader::SymbolProvider;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const GPIO_F1_IDR_OFFSET: u64 = 0x08;
const GPIO_F1_ODR_OFFSET: u64 = 0x0C;
const GPIO_V2_IDR_OFFSET: u64 = 0x10;
const GPIO_V2_ODR_OFFSET: u64 = 0x14;

#[derive(Clone, Serialize)]
pub struct TelemetryData {
    pub pc: u32,
    pub cycles: u64,
    pub mips: f64,
    pub registers: HashMap<String, u32>,
    #[serde(default)]
    pub board_io: Vec<BoardIoState>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BreakpointResolution {
    pub requested_line: i64,
    pub verified: bool,
    pub resolved_line: Option<u32>,
    pub address: Option<u32>,
    pub message: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct BoardIoState {
    pub id: String,
    pub kind: String,
    pub signal: String,
    pub active: bool,
}

#[derive(Clone)]
struct ResolvedBoardIoBinding {
    id: String,
    kind: labwired_config::BoardIoKind,
    signal: labwired_config::BoardIoSignal,
    active_high: bool,
    register_addr: u64,
    pin_mask: u32,
}

#[derive(Clone, Copy)]
struct GpioOffsets {
    idr_offset: u64,
    odr_offset: u64,
    ra_output_packed: bool,
}

/// Source location resolved from DWARF debug info.
pub struct SourceLocation {
    pub file: String,
    pub line: u32,
}

/// A call that changed the machine, as the adapter made it. Replaying the
/// list from a fresh load reproduces the machine exactly (the simulator is
/// deterministic); that is how [`LabwiredAdapter::snapshot_restore`] works.
#[derive(Debug, Clone)]
enum JournalOp {
    Step,
    StepSource(StepKind, u32),
    StepBack,
    Run(u32),
    WriteMemory(u64, Vec<u8>),
    SetRegister(u8, u32),
    SetPc(u32),
    Reset,
    ClearBreakpoints,
    AddBreakpoint(u32),
    RemoveBreakpoint(u32),
}

/// A saved point keeps the calls that led to it, not a position in the live
/// journal: a restore replaces the live journal with the restored point's, so
/// a position would point past its end (a later point) or into another branch.
#[derive(Debug, Clone)]
struct SavedPoint {
    id: u32,
    label: String,
    ops: Arc<[JournalOp]>,
    cycles: u64,
    digest: u64,
}

#[derive(Debug, Default)]
struct Journal {
    /// `load_firmware`'s arguments; `None` until a firmware is loaded.
    launch: Option<(PathBuf, Option<PathBuf>)>,
    ops: Vec<JournalOp>,
    points: Vec<SavedPoint>,
    next_id: u32,
}

/// A saved point, as the DAP `labwired/snapshot` request reports it.
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotInfo {
    pub id: u32,
    pub label: String,
    pub cycles: u64,
}

/// The thread-local ESP32-classic boot hooks of one session, as a value.
///
/// `rom_thunks` keeps them thread-local because a `Machine` normally runs on
/// one thread. This adapter steps on its request thread and runs `continue`
/// on a worker, so it carries them across (see
/// [`LabwiredAdapter::on_this_thread`]); otherwise the worker runs the
/// firmware with them unset (no `pxCurrentTCB` for
/// `xTaskGetCurrentTaskHandle`, no pending APP_CPU release).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Esp32ThreadState {
    px_current_tcb: Option<u32>,
    appcpu_boot_addr: Option<u32>,
    appcpu_reset_released: bool,
    appcpu_up_flags: Vec<u32>,
}

fn esp32_thread_state() -> Esp32ThreadState {
    Esp32ThreadState {
        px_current_tcb: rom_thunks::PX_CURRENT_TCB_ADDR.with(|s| s.get()),
        appcpu_boot_addr: rom_thunks::APPCPU_BOOT_ADDR.with(|s| s.get()),
        appcpu_reset_released: rom_thunks::APPCPU_RESET_RELEASED.with(|s| s.get()),
        appcpu_up_flags: rom_thunks::APPCPU_UP_FLAGS.with(|f| f.borrow().clone()),
    }
}

fn set_esp32_thread_state(state: &Esp32ThreadState) {
    rom_thunks::PX_CURRENT_TCB_ADDR.with(|s| s.set(state.px_current_tcb));
    rom_thunks::APPCPU_BOOT_ADDR.with(|s| s.set(state.appcpu_boot_addr));
    rom_thunks::APPCPU_RESET_RELEASED.with(|s| s.set(state.appcpu_reset_released));
    rom_thunks::APPCPU_UP_FLAGS.with(|f| *f.borrow_mut() = state.appcpu_up_flags.clone());
}

/// A console capture buffer a machine builder attaches.
type ConsoleSink = Arc<Mutex<Vec<u8>>>;

#[derive(Clone)]
pub struct LabwiredAdapter {
    plugins: Arc<Vec<Arc<dyn labwired_core::plugin::ChipPlugin>>>,
    pub machine: Arc<Mutex<Option<Box<dyn SessionMachine>>>>,
    pub symbols: Arc<Mutex<Option<SymbolProvider>>>,
    pub uart_sink: Arc<Mutex<Vec<u8>>>,
    /// SEGGER RTT up-channel bytes from a manifest-built machine with an RTT model.
    pub rtt_sink: Arc<Mutex<Vec<u8>>>,
    pub last_telemetry: Arc<Mutex<(u64, Instant)>>, // cycles, time
    pub trace_buffer: Arc<Mutex<TraceBuffer>>,
    pub cycle_count: Arc<AtomicU64>,
    board_io_bindings: Arc<Mutex<Vec<ResolvedBoardIoBinding>>>,
    mem_tracker: Arc<MemoryTracker>,
    /// Conditional breakpoint expressions keyed by address.
    conditional_breakpoints: Arc<Mutex<std::collections::HashMap<u32, String>>>,
    /// Data breakpoint (watchpoint) addresses.
    data_breakpoints: Arc<Mutex<std::collections::HashSet<u64>>>,
    /// Every machine-changing call since the firmware loaded, for snapshots.
    journal: Arc<Mutex<Journal>>,
    /// The console capture of a machine built from a board manifest (its
    /// builder attaches its own); drained alongside `uart_sink`.
    console: Arc<Mutex<Option<ConsoleSink>>>,
    /// The firmware's line table, for source-level stepping and locals.
    source: Arc<Mutex<Option<SourceDebug>>>,
    /// The loaded machine's architecture family.
    family: Arc<Mutex<Option<MachineFamily>>>,
    /// The inline frame the last source step stopped in, as `(pc, depth)`;
    /// see [`SourceDebug::location_at`]. Ignored once the pc moves on.
    source_view: Arc<Mutex<Option<(u32, usize)>>>,
    /// A classic-ESP32 Arduino machine's thread-local boot hooks, carried to
    /// whichever thread runs the machine next (see [`Self::on_this_thread`]).
    esp32_thread: Arc<Mutex<Option<Esp32ThreadState>>>,
}

#[derive(Debug, Default)]
struct MemoryTracker {
    writes: Mutex<Vec<MemoryWrite>>,
}

impl labwired_core::SimulationObserver for MemoryTracker {
    fn on_simulation_start(&self) {}
    fn on_simulation_stop(&self) {}
    fn on_step_start(&self, _pc: u32, _opcode: u32) {
        self.writes.lock().unwrap().clear();
    }
    fn on_memory_write(&self, addr: u64, old: u8, new: u8) {
        self.writes.lock().unwrap().push(MemoryWrite {
            address: addr,
            old_value: old,
            new_value: new,
        });
    }

    fn on_step_end(&self, _cycles: u32, _registers: &[u32]) {
        // Implementation here if needed, or leave empty
    }
}

impl Default for LabwiredAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl LabwiredAdapter {
    fn resolve_arch(arch: labwired_core::Arch) -> Result<labwired_core::Arch> {
        match arch {
            labwired_core::Arch::Arm => Ok(labwired_core::Arch::Arm),
            labwired_core::Arch::RiscV => Ok(labwired_core::Arch::RiscV),
            labwired_core::Arch::XtensaLx7 => Ok(labwired_core::Arch::XtensaLx7),
            other => Err(anyhow!(
                "Unsupported or unknown firmware architecture: {:?}",
                other
            )),
        }
    }

    pub fn new() -> Self {
        Self::with_plugins(Vec::new())
    }

    /// Create an adapter whose board manifests may name chips and peripheral
    /// models supplied by out-of-tree plugins.
    pub fn with_plugins(plugins: Vec<Arc<dyn labwired_core::plugin::ChipPlugin>>) -> Self {
        let uart_sink = Arc::new(Mutex::new(Vec::new()));
        Self {
            plugins: Arc::new(plugins),
            machine: Arc::new(Mutex::new(None)),
            symbols: Arc::new(Mutex::new(None)),
            uart_sink,
            rtt_sink: Arc::new(Mutex::new(Vec::new())),
            last_telemetry: Arc::new(Mutex::new((0, Instant::now()))),
            trace_buffer: Arc::new(Mutex::new(TraceBuffer::new(100_000))),
            cycle_count: Arc::new(AtomicU64::new(0)),
            board_io_bindings: Arc::new(Mutex::new(Vec::new())),
            mem_tracker: Arc::new(MemoryTracker::default()),
            conditional_breakpoints: Arc::new(Mutex::new(std::collections::HashMap::new())),
            data_breakpoints: Arc::new(Mutex::new(std::collections::HashSet::new())),
            journal: Arc::new(Mutex::new(Journal::default())),
            console: Arc::new(Mutex::new(None)),
            source: Arc::new(Mutex::new(None)),
            family: Arc::new(Mutex::new(None)),
            source_view: Arc::new(Mutex::new(None)),
            esp32_thread: Arc::new(Mutex::new(None)),
        }
    }

    fn record(&self, op: JournalOp) {
        self.journal.lock().unwrap().ops.push(op);
    }

    /// Drop the reverse-step history: the machine moved in a way the history
    /// did not record, so undoing the recorded steps would no longer land on
    /// states the firmware was ever in.
    fn forget_history(&self) {
        *self.trace_buffer.lock().unwrap() = TraceBuffer::new(100_000);
    }

    /// Run `f`, which advances the machine, with the session's thread-local
    /// ESP32 hooks installed on this thread, and keep what it leaves there.
    /// The server steps on its request thread and runs `continue` on a
    /// worker; without this the worker would run an Arduino-ESP32 sketch with
    /// the hooks its boot installed on the other thread unset.
    fn on_this_thread<R>(&self, f: impl FnOnce() -> R) -> R {
        let state = self.esp32_thread.lock().unwrap().clone();
        let Some(state) = state else {
            return f();
        };
        set_esp32_thread_state(&state);
        let out = f();
        *self.esp32_thread.lock().unwrap() = Some(esp32_thread_state());
        out
    }

    pub fn get_telemetry(&self) -> Option<TelemetryData> {
        let machine_guard = self.machine.lock().unwrap();
        let machine = machine_guard.as_ref()?;

        let pc = machine.read_core_reg(15);
        let cycles = machine.get_cycle_count();

        let mut last_guard = self.last_telemetry.lock().unwrap();
        let (last_cycles, last_time) = *last_guard;
        let now = Instant::now();
        let elapsed = now.duration_since(last_time).as_secs_f64();

        let mips = if elapsed > 0.0 {
            let delta = cycles.saturating_sub(last_cycles);
            (delta as f64 / elapsed) / 1_000_000.0
        } else {
            0.0
        };

        *last_guard = (cycles, now);

        let mut registers = HashMap::with_capacity(16);
        let names = machine.get_register_names();
        for (i, name) in names.iter().enumerate().take(16) {
            let val = machine.read_core_reg(i as u8);
            registers.insert(name.clone(), val);
        }

        let board_io = {
            let bindings = self.board_io_bindings.lock().unwrap();
            bindings
                .iter()
                .filter_map(|binding| {
                    let active = self.read_board_io_state(machine.as_ref(), binding)?;
                    Some(BoardIoState {
                        id: binding.id.clone(),
                        kind: board_io_kind_str(binding.kind).to_string(),
                        signal: board_io_signal_str(binding.signal).to_string(),
                        active,
                    })
                })
                .collect::<Vec<_>>()
        };

        Some(TelemetryData {
            pc,
            cycles,
            mips,
            registers,
            board_io,
        })
    }

    pub fn load_firmware(
        &self,
        firmware_path: PathBuf,
        system_path: Option<PathBuf>,
    ) -> Result<()> {
        {
            let mut journal = self.journal.lock().unwrap();
            journal.launch = Some((firmware_path.clone(), system_path.clone()));
            journal.ops.clear();
            journal.points.clear();
        }
        self.forget_history();
        *self.source_view.lock().unwrap() = None;
        self.cycle_count.store(0, Ordering::SeqCst);
        self.board_io_bindings.lock().unwrap().clear();
        *self.console.lock().unwrap() = None;
        *self.source.lock().unwrap() = None;
        *self.family.lock().unwrap() = None;
        *self.esp32_thread.lock().unwrap() = None;

        let (mut machine, family) = match &system_path {
            Some(sys_path) => {
                let elf = std::fs::read(&firmware_path).map_err(|e| {
                    anyhow!("Failed to read firmware {}: {e}", firmware_path.display())
                })?;
                self.build_from_system(&elf, sys_path)?
            }
            None => self.build_on_default_bus(&firmware_path)?,
        };
        machine.add_observer(self.mem_tracker.clone()); // Attach memory tracker
        *self.machine.lock().unwrap() = Some(machine);
        *self.family.lock().unwrap() = Some(family);

        // Load symbols
        if let Ok(syms) = SymbolProvider::new(&firmware_path) {
            *self.symbols.lock().unwrap() = Some(syms);
        } else {
            tracing::warn!(
                "No debug symbols found or failed to parse: {:?}",
                firmware_path
            );
        }
        // The line table for source stepping; a firmware without DWARF lines
        // still runs, and steps by instruction.
        match std::fs::read(&firmware_path)
            .map_err(|e| e.to_string())
            .and_then(SourceDebug::from_elf)
        {
            Ok(debug) => *self.source.lock().unwrap() = Some(debug),
            Err(e) => tracing::warn!("No source line information: {e}"),
        }

        Ok(())
    }

    /// The machine a board manifest describes, built the way every other
    /// frontend builds it (`build_machine`): any chip family, dual-core ESP32,
    /// AVR. A classic-ESP32 Arduino sketch boots through the one Arduino fast
    /// boot path, as in the browser. Idle fast-forward is on, as in the
    /// browser, so a `delay()` costs no host time.
    fn build_from_system(
        &self,
        elf: &[u8],
        sys_path: &std::path::Path,
    ) -> Result<(Box<dyn SessionMachine>, MachineFamily)> {
        use labwired_core::system::builder::{
            build_machine_with_plugins, BlobMap, BootMode, BuildOptions, BuildRequest,
            FirmwareSource, RttCapture,
        };
        let mut manifest = labwired_config::SystemManifest::from_file(sys_path)?;
        let chip_dir = sys_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let chip =
            labwired_config::ChipDescriptor::resolve_with(&manifest.chip, chip_dir, &|name| {
                self.plugins
                    .iter()
                    .find_map(|plugin| plugin.chip_yaml(name))
            })?;
        *self.board_io_bindings.lock().unwrap() = resolve_board_io_bindings(&chip, &manifest);
        if !labwired_config::is_builtin_chip_spec(&manifest.chip) {
            manifest.chip = chip_dir.join(&manifest.chip).to_string_lossy().into_owned();
        }
        let family = machine_family(&chip)?;

        // An Arduino-ESP32 sketch: the core's `loopTask` (C++-mangled) and its
        // handle.
        let arduino_esp32 = family == MachineFamily::Xtensa
            && !chip.is_esp32s3()
            && SymbolProvider::from_bytes(elf.to_vec()).is_ok_and(|s| {
                ["_Z8loopTaskPv", "loopTaskHandle"]
                    .iter()
                    .any(|name| s.resolve_symbol(name).is_some())
            });
        let plugin_refs: Vec<&dyn labwired_core::plugin::ChipPlugin> =
            self.plugins.iter().map(|plugin| plugin.as_ref()).collect();
        let mut machine: Box<dyn SessionMachine> = if arduino_esp32 {
            use labwired_core::boot::esp32_arduino::{
                build_arduino_elf_machine, ArduinoElfBootOpts,
            };
            let image = labwired_loader::load_elf_bytes(elf)?;
            let symbols = labwired_loader::extract_arduino_esp32_thunks(elf);
            let mut built = build_arduino_elf_machine(
                &image,
                symbols,
                &manifest,
                &ArduinoElfBootOpts {
                    chip_cpu_hz: Some(chip.cpu_hz),
                    ..ArduinoElfBootOpts::default()
                },
            )
            .map_err(|e| anyhow!("Arduino-ESP32 boot: {e}"))?;
            built
                .machine
                .bus
                .attach_plugin_peripherals(&chip, &manifest, &plugin_refs)
                .map_err(|e| anyhow!("Arduino-ESP32 plugin peripherals: {e:#}"))?;
            *self.console.lock().unwrap() = Some(built.uart_sink);
            *self.esp32_thread.lock().unwrap() = Some(esp32_thread_state());
            Box::new(built.machine)
        } else {
            let built = build_machine_with_plugins(
                BuildRequest {
                    chip: &chip,
                    system: &manifest,
                    firmware: FirmwareSource::Elf(elf),
                    boot: BootMode::FastBoot,
                    blobs: &BlobMap::new(),
                    options: BuildOptions {
                        uart_rx: manifest.debug_uart.clone(),
                        // RTT only for firmware that carries a control block.
                        rtt: labwired_loader::resolve_symbol_in_elf(elf, "_SEGGER_RTT").map(
                            |control_block| RttCapture {
                                sink: self.rtt_sink.clone(),
                                control_block: Some(control_block),
                            },
                        ),
                        ..Default::default()
                    },
                },
                &plugin_refs,
            )?;
            *self.console.lock().unwrap() = Some(built.uart.sink);
            built.machine
        };
        machine.set_idle_fast_forward(true);
        Ok((machine, family))
    }

    /// No board manifest: the CPU alone on a default bus (Cortex-M, RISC-V,
    /// Xtensa), as this adapter has always done.
    fn build_on_default_bus(
        &self,
        firmware_path: &std::path::Path,
    ) -> Result<(Box<dyn SessionMachine>, MachineFamily)> {
        let image = labwired_loader::load_elf(firmware_path)?;
        let mut bus = labwired_core::bus::SystemBus::new();
        let arch = Self::resolve_arch(image.arch)?;
        bus.attach_uart_tx_sink(self.uart_sink.clone(), false);
        let (machine, family): (Box<dyn SessionMachine>, MachineFamily) = match arch {
            labwired_core::Arch::Arm => {
                let (cpu, _nvic) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
                let mut machine = Machine::new(cpu, bus);
                machine
                    .load_firmware(&image)
                    .map_err(|e| anyhow!("Failed to load firmware: {:?}", e))?;
                (Box::new(machine), MachineFamily::CortexM)
            }
            labwired_core::Arch::RiscV => {
                let cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
                let mut machine = Machine::new(cpu, bus);
                machine
                    .load_firmware(&image)
                    .map_err(|e| anyhow!("Failed to load firmware: {:?}", e))?;
                (Box::new(machine), MachineFamily::RiscV)
            }
            labwired_core::Arch::XtensaLx7 => {
                let cpu = labwired_core::system::xtensa::configure_xtensa(&mut bus);
                let mut machine = Machine::new(cpu, bus);
                machine
                    .load_firmware(&image)
                    .map_err(|e| anyhow!("Failed to load firmware: {:?}", e))?;
                (Box::new(machine), MachineFamily::Xtensa)
            }
            _ => return Err(anyhow!("Unsupported architecture: {:?}", arch)),
        };
        Ok((machine, family))
    }

    fn read_board_io_state(
        &self,
        machine: &dyn DebugControl,
        binding: &ResolvedBoardIoBinding,
    ) -> Option<bool> {
        let register_value = read_u32_le(machine, binding.register_addr)?;
        let pin_is_set = (register_value & binding.pin_mask) != 0;
        Some(if binding.active_high {
            pin_is_set
        } else {
            !pin_is_set
        })
    }

    pub fn lookup_source(&self, addr: u64) -> Option<labwired_loader::SourceLocation> {
        self.symbols.lock().unwrap().as_ref()?.lookup(addr)
    }

    pub fn resolve_symbol(&self, name: &str) -> Option<u64> {
        self.symbols.lock().unwrap().as_ref()?.resolve_symbol(name)
    }

    pub fn get_locals(&self, pc: u32) -> Vec<labwired_loader::LocalVariable> {
        self.symbols
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.find_locals(pc as u64))
            .unwrap_or_default()
    }

    pub fn lookup_source_reverse(&self, path: &str, line: u32) -> Option<u64> {
        self.symbols
            .lock()
            .unwrap()
            .as_ref()?
            .location_to_pc(path, line)
    }

    pub fn get_pc(&self) -> Result<u32> {
        let guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_ref() {
            // The core a debugger follows: core 1 once a breakpoint stopped it.
            Ok(machine.debug_cpu().get_pc())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn get_register(&self, id: u8) -> Result<u32> {
        let guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_ref() {
            Ok(machine.debug_cpu().get_register(id))
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn set_register(&self, id: u8, val: u32) -> Result<()> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            self.record(JournalOp::SetRegister(id, val));
            machine.write_core_reg(id, val);
            Ok(())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn set_pc(&self, addr: u32) -> Result<()> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            self.record(JournalOp::SetPc(addr));
            machine.set_pc(addr);
            Ok(())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn reset(&self) -> Result<()> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            self.record(JournalOp::Reset);
            self.forget_history();
            machine
                .reset()
                .map_err(|e| anyhow!("Reset failed: {:?}", e))
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn get_register_names(&self) -> Result<Vec<String>> {
        let guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_ref() {
            Ok(machine.get_register_names())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn poll_uart(&self) -> Vec<u8> {
        let mut out = std::mem::take(&mut *self.uart_sink.lock().unwrap());
        if let Some(console) = self.console.lock().unwrap().as_ref() {
            out.extend(std::mem::take(&mut *console.lock().unwrap()));
        }
        out
    }

    pub fn poll_rtt(&self) -> Vec<u8> {
        std::mem::take(&mut *self.rtt_sink.lock().unwrap())
    }

    pub fn step(&self) -> Result<labwired_core::StopReason> {
        self.on_this_thread(|| self.step_inner())
    }

    fn step_inner(&self) -> Result<labwired_core::StopReason> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            self.record(JournalOp::Step);
            // Capture state BEFORE execution
            let pc_before = machine.get_pc();
            let registers_before: Vec<u32> = (0..16).map(|i| machine.read_core_reg(i)).collect();

            // Read the instruction bytes at the current PC
            let instr_bytes = machine
                .read_memory(pc_before, 4)
                .unwrap_or(vec![0, 0, 0, 0]);
            let opcode = (instr_bytes[0] as u32) | ((instr_bytes[1] as u32) << 8);

            // Execute instruction
            let reason = machine
                .step_single()
                .map_err(|e| anyhow!("Step failed: {:?}", e))?;

            // Capture state AFTER execution
            let registers_after: Vec<u32> = (0..16).map(|i| machine.read_core_reg(i)).collect();

            // Calculate register delta (only changed registers: ID -> (old, new))
            let mut register_delta = std::collections::BTreeMap::new();
            for i in 0..16 {
                if registers_before[i] != registers_after[i] {
                    register_delta.insert(i as u8, (registers_before[i], registers_after[i]));
                }
            }

            // Capture memory writes recorded during the step
            let memory_writes = {
                let mut writes = self.mem_tracker.writes.lock().unwrap();
                let captured = writes.clone();
                writes.clear();
                captured
            };

            // Increment cycle count
            let cycle = self.cycle_count.fetch_add(1, Ordering::SeqCst);

            // Disassemble mnemonic (for the trace log)
            let mnemonic = {
                let instr = labwired_core::decoder::decode_thumb_16(opcode as u16);
                Some(format!("{:?}", instr))
            };

            // Resolve function name from symbols
            let function = {
                let symbol_guard = self.symbols.lock().unwrap();
                symbol_guard
                    .as_ref()
                    .and_then(|s| s.lookup(pc_before as u64))
                    .and_then(|loc| loc.function)
            };

            // Record trace
            let trace = InstructionTrace {
                pc: pc_before,
                instruction: opcode,
                cycle,
                function,
                register_delta,
                memory_writes,
                stack_depth: machine.read_core_reg(13),
                mnemonic,
            };

            let mut trace_buffer = self.trace_buffer.lock().unwrap();
            trace_buffer.record(trace);

            Ok(reason)
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    /// Where `pc` is in the source, with its function. At a function's first
    /// instruction this is the first statement's line, as the browser shows it.
    ///
    /// Inside inlined code it is the frame the last source step stopped in,
    /// else the line a breakpoint there was set on (see
    /// [`SourceDebug::default_depth`]).
    pub fn source_location(&self, pc: u32) -> Option<source_step::SourceLocation> {
        let source = self.source.lock().unwrap();
        let debug = source.as_ref()?;
        let depth = self.view_at(pc).unwrap_or_else(|| debug.default_depth(pc));
        debug.location_at(pc, depth)
    }

    /// The inline depth the last source step left at `pc`, if it is still there.
    fn view_at(&self, pc: u32) -> Option<usize> {
        self.source_view
            .lock()
            .unwrap()
            .filter(|(at, _)| *at == pc)
            .map(|(_, depth)| depth)
    }

    /// Whether the firmware carries a DWARF line table.
    pub fn has_source(&self) -> bool {
        self.source.lock().unwrap().is_some()
    }

    /// The code addresses of `file:line` (file matched by path suffix), and
    /// the line they belong to.
    pub fn source_line_pcs(&self, file: &str, line: u32) -> Option<(u32, Vec<u32>)> {
        let hit = self
            .source
            .lock()
            .unwrap()
            .as_ref()?
            .line_to_pc(file, line)?;
        Some((hit.line, hit.pcs.iter().map(|p| *p as u32).collect()))
    }

    /// The locals and parameters in scope where the debugged core stopped.
    pub fn source_locals(&self) -> Result<Vec<Local>> {
        let source = self.source.lock().unwrap();
        let debug = source
            .as_ref()
            .ok_or_else(|| anyhow!("the firmware has no DWARF line information"))?;
        let family = self
            .family
            .lock()
            .unwrap()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let guard = self.machine.lock().unwrap();
        let machine = guard
            .as_ref()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let pc = machine.debug_cpu().get_pc();
        Ok(debug.locals(&**machine, family, pc))
    }

    /// The call stack of the debugged core, innermost first (see
    /// [`SourceDebug::call_stack`]). Frame 0 is the frame the stop shows.
    pub fn call_stack(&self, max_frames: usize) -> Result<Vec<source_step::StackFrame>> {
        let source = self.source.lock().unwrap();
        let debug = source
            .as_ref()
            .ok_or_else(|| anyhow!("the firmware has no DWARF line information"))?;
        let family = self
            .family
            .lock()
            .unwrap()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let guard = self.machine.lock().unwrap();
        let machine = guard
            .as_ref()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let view = self.view_at(machine.debug_cpu().get_pc());
        Ok(debug.call_stack(&**machine, family, view, max_frames))
    }

    /// The variables of call-stack frame `index`, with typed values.
    pub fn frame_variables(&self, index: usize) -> Result<Vec<labwired_loader::VariableValue>> {
        let source = self.source.lock().unwrap();
        let debug = source
            .as_ref()
            .ok_or_else(|| anyhow!("the firmware has no DWARF line information"))?;
        let family = self
            .family
            .lock()
            .unwrap()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let guard = self.machine.lock().unwrap();
        let machine = guard
            .as_ref()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let view = self.view_at(machine.debug_cpu().get_pc());
        debug
            .frame_variables(&**machine, family, view, index)
            .ok_or_else(|| anyhow!("no frame {index}"))
    }

    /// One source-level step (into, over or out), the same algorithm the
    /// browser runs: calls stepped over run at engine speed with idle
    /// fast-forward, and the debugger follows the core a breakpoint stopped.
    /// `None` when the firmware has no line table (the caller falls back to an
    /// instruction step). Clears reverse-step history: a run-through is not
    /// recorded instruction by instruction.
    pub fn step_source(
        &self,
        kind: StepKind,
        max_instructions: u32,
    ) -> Result<Option<StepOutcome>> {
        let source = self.source.lock().unwrap();
        let Some(debug) = source.as_ref() else {
            return Ok(None);
        };
        let family = self
            .family
            .lock()
            .unwrap()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let mut guard = self.machine.lock().unwrap();
        let machine = guard
            .as_mut()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        self.record(JournalOp::StepSource(kind, max_instructions));
        self.forget_history();
        let view = self.view_at(machine.debug_cpu().get_pc());
        let target: &mut dyn labwired_core::debug::SourceStepTarget = &mut **machine;
        let out = self.on_this_thread(|| {
            source_step::step(target, debug, family, kind, max_instructions, &[], view)
                .map_err(|e| anyhow!(e))
        })?;
        *self.source_view.lock().unwrap() = Some((out.pc, out.depth));
        Ok(Some(out))
    }

    pub fn step_over_source_line(
        &self,
        max_instructions: u32,
    ) -> Result<labwired_core::StopReason> {
        let start_pc = self.get_pc()?;
        let start_loc = self.lookup_source(start_pc as u64);

        // If we don't have source mapping, fall back to single-instruction stepping.
        let Some(start_loc) = start_loc else {
            return self.step();
        };

        let max_instructions = max_instructions.max(1);
        let mut last_reason = labwired_core::StopReason::StepDone;

        for _ in 0..max_instructions {
            let reason = self.step()?;
            last_reason = reason.clone();

            match reason {
                labwired_core::StopReason::Breakpoint(_)
                | labwired_core::StopReason::ManualStop
                | labwired_core::StopReason::MaxStepsReached => return Ok(reason),
                _ => {}
            }

            let pc = self.get_pc()?;
            let Some(curr_loc) = self.lookup_source(pc as u64) else {
                if pc != start_pc {
                    return Ok(reason);
                }
                continue;
            };

            let changed_line = curr_loc.file != start_loc.file || curr_loc.line != start_loc.line;
            if changed_line {
                return Ok(reason);
            }
        }

        Ok(last_reason)
    }

    /// Decoded peripheral state for the extension's Peripherals tree.
    ///
    /// Delegates to [`labwired_core::Machine::inspect`] — the same walk MCP's
    /// `labwired_inspect` and the playground use — rather than re-implementing
    /// register decode here. Two things follow from that:
    ///
    /// * **It cannot perturb the run.** The previous implementation read every
    ///   register through `read_memory`, i.e. the real bus read path, so merely
    ///   expanding a peripheral in the tree fired read side effects and could
    ///   clear a read-to-clear status register out from under the firmware.
    ///   `inspect` peeks throughout.
    /// * **The debugger and the agent surface can't disagree**, because there is
    ///   only one decoder left.
    ///
    /// `kind` is passed through verbatim (`"native"` when a peripheral advertises
    /// no register schema) so the UI can say so plainly instead of implying the
    /// peripheral has no registers.
    pub fn get_peripherals_json(&self) -> serde_json::Value {
        use serde_json::json;

        let machine_guard = self.machine.lock().unwrap();
        let Some(machine) = machine_guard.as_ref() else {
            return json!({ "peripherals": [] });
        };

        // Sizes are not part of the inspect view; take them from the bus map.
        let sizes: std::collections::HashMap<String, u64> = machine
            .get_peripherals()
            .into_iter()
            .map(|(name, _base, size)| (name, size))
            .collect();

        let inspected = machine.inspect(None, &labwired_core::inspect::InspectOpts::default());

        let peripherals = inspected
            .peripherals
            .into_iter()
            .map(|p| {
                let registers = p
                    .registers
                    .into_iter()
                    .map(|r| {
                        let fields = r
                            .fields
                            .into_iter()
                            .map(|f| {
                                let (msb, lsb) = (f.bits[0], f.bits[1]);
                                json!({
                                    "name": f.name,
                                    "bitOffset": lsb,
                                    "bitWidth": msb.saturating_sub(lsb) + 1,
                                    "value": f.value,
                                })
                            })
                            .collect::<Vec<_>>();

                        json!({
                            "name": r.name,
                            "offset": r.offset,
                            "size": r.size,
                            // `null` when the model did not answer the probe.
                            // Rendering that as 0 is what made every named-but-
                            // unmodeled register look like real data; `readable`
                            // is the same fact as a flag for clients that would
                            // rather branch than null-check.
                            "value": r.value,
                            "readable": r.value.is_some(),
                            "access": r.access,
                            "fields": fields,
                        })
                    })
                    .collect::<Vec<_>>();

                json!({
                    "name": p.name,
                    "base": p.base,
                    "size": sizes.get(&p.name).copied().unwrap_or(0),
                    "kind": p.kind,
                    "registers": registers,
                })
            })
            .collect::<Vec<_>>();

        json!({ "peripherals": peripherals })
    }

    pub fn get_rtos_state_json(&self) -> serde_json::Value {
        use serde_json::json;
        // Mock RTOS state for now, but centralized here for testing
        json!({
            "tasks": [
                { "name": "Idle", "state": "Running", "stackUsage": 11, "priority": 0 },
                { "name": "MainTask", "state": "Ready", "stackUsage": 42, "priority": 1 },
                { "name": "SensorPoller", "state": "Blocked", "stackUsage": 28, "priority": 2 },
            ]
        })
    }

    /// Get instruction trace for a specific cycle range
    pub fn get_instruction_trace(&self, start_cycle: u64, end_cycle: u64) -> Vec<InstructionTrace> {
        let trace_buffer = self.trace_buffer.lock().unwrap();
        trace_buffer
            .get_range(start_cycle, end_cycle)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Get all instruction traces
    pub fn get_all_traces(&self) -> Vec<InstructionTrace> {
        let trace_buffer = self.trace_buffer.lock().unwrap();
        trace_buffer.get_all()
    }

    /// Get current cycle count
    pub fn get_cycle_count(&self) -> u64 {
        self.cycle_count.load(Ordering::SeqCst)
    }

    pub fn step_back(&self) -> Result<labwired_core::StopReason> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            let mut trace_buffer = self.trace_buffer.lock().unwrap();
            if let Some(trace) = trace_buffer.pop_trace() {
                self.record(JournalOp::StepBack);
                // 1. Undo memory writes (in reverse order)
                for write in trace.memory_writes.iter().rev() {
                    machine
                        .write_memory(write.address as u32, &[write.old_value])
                        .map_err(|e| anyhow!("Failed to undo memory write: {:?}", e))?;
                }

                // 2. Undo register changes
                for (reg_id, (old_val, _new_val)) in trace.register_delta {
                    machine.write_core_reg(reg_id, old_val);
                }

                // 3. Revert PC
                machine.set_pc(trace.pc);

                // 4. Update cycle count
                self.cycle_count.fetch_sub(1, Ordering::SeqCst);

                Ok(labwired_core::StopReason::StepDone)
            } else {
                Err(anyhow!(
                    "No history available for reverse stepping: only single steps are \
                     recorded, and a continue, reset or restore clears the history"
                ))
            }
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn step_out(&self) -> Result<labwired_core::StopReason> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            // Record initial stack pointer (SP is R13 in ARM)
            let initial_sp = machine.read_core_reg(13);

            // Drop the lock before stepping to avoid deadlock
            drop(guard);

            // Continue stepping until SP >= initial_sp (function has returned)
            // We use a maximum step count to prevent infinite loops
            const MAX_STEPS: u32 = 100_000;
            let mut steps = 0;

            loop {
                // Step once
                let reason = self.step()?;
                steps += 1;

                // Check if we've exceeded max steps
                if steps >= MAX_STEPS {
                    return Err(anyhow!(
                        "Step-out exceeded maximum steps (possible infinite loop)"
                    ));
                }

                // Re-acquire lock to check SP
                let guard = self.machine.lock().unwrap();
                if let Some(machine) = guard.as_ref() {
                    let current_sp = machine.read_core_reg(13);

                    // If SP has increased (or stayed same), we've returned from the function
                    // In ARM, SP grows downward, so returning means SP increases
                    if current_sp >= initial_sp {
                        return Ok(labwired_core::StopReason::StepDone);
                    }
                }
                drop(guard);

                // Check for other stop reasons (breakpoints, etc.)
                match reason {
                    labwired_core::StopReason::Breakpoint(_) => return Ok(reason),
                    labwired_core::StopReason::MaxStepsReached => {
                        return Err(anyhow!("Step-out reached max steps"));
                    }
                    _ => {} // Continue stepping
                }
            }
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn continue_execution(&self) -> Result<labwired_core::StopReason> {
        self.continue_execution_chunk(100_000)
    }

    pub fn continue_execution_chunk(&self, max_steps: u32) -> Result<labwired_core::StopReason> {
        self.on_this_thread(|| self.continue_inner(max_steps))
    }

    fn continue_inner(&self, max_steps: u32) -> Result<labwired_core::StopReason> {
        let mut guard = self.machine.lock().unwrap();
        if let Some(machine) = guard.as_mut() {
            self.record(JournalOp::Run(max_steps));
            self.forget_history();
            let reason = machine
                .run(Some(max_steps))
                .map_err(|e| anyhow!("Run failed: {:?}", e))?;
            Ok(reason)
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn set_breakpoints(
        &self,
        path: String,
        lines: Vec<i64>,
    ) -> Result<Vec<BreakpointResolution>> {
        let mut resolutions = Vec::with_capacity(lines.len());
        let mut addresses = Vec::new();

        let syms_guard = self.symbols.lock().unwrap();
        let syms = syms_guard.as_ref();

        for requested_line in lines {
            if requested_line <= 0 {
                resolutions.push(BreakpointResolution {
                    requested_line,
                    verified: false,
                    resolved_line: None,
                    address: None,
                    message: Some("Invalid line number".to_string()),
                });
                continue;
            }

            // The line table first: every address the line compiled to (a
            // line can be split, or inlined in several places), as the
            // browser sets them.
            if let Some((resolved_line, pcs)) = self.source_line_pcs(&path, requested_line as u32) {
                if let Some(&first) = pcs.first() {
                    addresses.extend(pcs.iter().map(|a| a & !1));
                    resolutions.push(BreakpointResolution {
                        requested_line,
                        verified: true,
                        resolved_line: Some(resolved_line),
                        address: Some(first & !1),
                        message: (resolved_line != requested_line as u32).then(|| {
                            format!("Mapped to nearest executable line {}", resolved_line)
                        }),
                    });
                    continue;
                }
            }
            if let Some(syms) = syms {
                if let Some((addr, resolved_line)) =
                    syms.location_to_pc_nearest(&path, requested_line as u32)
                {
                    let addr32 = addr as u32;
                    addresses.push(addr32);
                    resolutions.push(BreakpointResolution {
                        requested_line,
                        verified: true,
                        resolved_line: Some(resolved_line),
                        address: Some(addr32),
                        message: if resolved_line != requested_line as u32 {
                            Some(format!(
                                "Mapped to nearest executable line {}",
                                resolved_line
                            ))
                        } else {
                            None
                        },
                    });
                } else {
                    tracing::warn!(
                        "Could not resolve breakpoint at {}:{}",
                        path,
                        requested_line
                    );
                    resolutions.push(BreakpointResolution {
                        requested_line,
                        verified: false,
                        resolved_line: None,
                        address: None,
                        message: Some("No executable location for this line".to_string()),
                    });
                }
            } else {
                resolutions.push(BreakpointResolution {
                    requested_line,
                    verified: false,
                    resolved_line: None,
                    address: None,
                    message: Some("Debug symbols unavailable".to_string()),
                });
            }
        }

        addresses.sort_unstable();
        addresses.dedup();

        let mut machine_guard = self.machine.lock().unwrap();
        if let Some(machine) = machine_guard.as_mut() {
            self.record(JournalOp::ClearBreakpoints);
            machine.clear_breakpoints();
            for addr in addresses {
                self.record(JournalOp::AddBreakpoint(addr));
                machine.add_breakpoint(addr);
                tracing::info!("Breakpoint set at {:#x}", addr);
            }
        }

        Ok(resolutions)
    }

    pub fn add_breakpoint_addr(&self, addr: u32) -> Result<()> {
        let mut machine_guard = self.machine.lock().unwrap();
        if let Some(machine) = machine_guard.as_mut() {
            self.record(JournalOp::AddBreakpoint(addr));
            machine.add_breakpoint(addr);
            tracing::info!("Breakpoint added at {:#x}", addr);
            Ok(())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    pub fn remove_breakpoint_addr(&self, addr: u32) -> Result<()> {
        let mut machine_guard = self.machine.lock().unwrap();
        if let Some(machine) = machine_guard.as_mut() {
            self.record(JournalOp::RemoveBreakpoint(addr));
            machine.remove_breakpoint(addr);
            tracing::info!("Breakpoint removed at {:#x}", addr);
            Ok(())
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }

    /// Store a condition expression for a breakpoint at the given address.
    pub fn set_breakpoint_condition(&self, addr: u32, condition: String) {
        self.conditional_breakpoints
            .lock()
            .unwrap()
            .insert(addr, condition);
    }

    /// Check if a breakpoint at the given address has a condition, and evaluate it.
    /// Returns true if the breakpoint should stop (condition met or no condition).
    pub fn evaluate_breakpoint_condition(&self, addr: u32) -> bool {
        let conditions = self.conditional_breakpoints.lock().unwrap();
        let Some(condition) = conditions.get(&addr) else {
            return true; // No condition = always stop
        };

        // Minimal expression evaluator: "Rn == value", "Rn != value", "Rn > value", "Rn < value"
        let condition = condition.trim();

        // Parse "LHS op RHS" pattern
        let ops = ["==", "!=", ">=", "<=", ">", "<"];
        for op in ops {
            if let Some(pos) = condition.find(op) {
                let lhs_str = condition[..pos].trim();
                let rhs_str = condition[pos + op.len()..].trim();

                let lhs_val = self.eval_simple_expr(lhs_str);
                let rhs_val = self.eval_simple_expr(rhs_str);

                if let (Some(lhs), Some(rhs)) = (lhs_val, rhs_val) {
                    return match op {
                        "==" => lhs == rhs,
                        "!=" => lhs != rhs,
                        ">=" => lhs >= rhs,
                        "<=" => lhs <= rhs,
                        ">" => lhs > rhs,
                        "<" => lhs < rhs,
                        _ => true,
                    };
                }

                // If we can't evaluate, stop anyway (safer)
                return true;
            }
        }

        true // Unparseable condition = always stop
    }

    /// Evaluate a simple expression: register name, hex literal, or decimal literal.
    fn eval_simple_expr(&self, expr: &str) -> Option<u32> {
        let expr = expr.trim();

        // Try as register name
        if let Ok(names) = self.get_register_names() {
            for (i, name) in names.iter().enumerate() {
                if name.eq_ignore_ascii_case(expr) {
                    return self.get_register(i as u8).ok();
                }
            }
        }

        // Try as hex literal
        if let Some(hex_str) = expr.strip_prefix("0x").or_else(|| expr.strip_prefix("0X")) {
            return u32::from_str_radix(hex_str, 16).ok();
        }

        // Try as decimal literal
        expr.parse::<u32>().ok()
    }

    /// Set data breakpoint (watchpoint) addresses.
    pub fn set_data_breakpoints(&self, addrs: Vec<u64>) {
        let mut db = self.data_breakpoints.lock().unwrap();
        db.clear();
        for addr in addrs {
            db.insert(addr);
        }
    }

    /// Check if any memory writes in the last step hit a data breakpoint.
    pub fn check_data_breakpoints(&self) -> Option<u64> {
        let db = self.data_breakpoints.lock().unwrap();
        if db.is_empty() {
            return None;
        }
        let writes = self.mem_tracker.writes.lock().unwrap();
        for w in writes.iter() {
            if db.contains(&w.address) {
                return Some(w.address);
            }
        }
        None
    }

    /// Get source file and line for a given address from DWARF info.
    pub fn get_source_location(&self, addr: u32) -> Option<SourceLocation> {
        let symbols = self.symbols.lock().unwrap();
        let provider = symbols.as_ref()?;
        let loc = provider.lookup(addr as u64)?;
        Some(SourceLocation {
            file: loc.file,
            line: loc.line.unwrap_or(0),
        })
    }

    /// Read memory for the debugger, side-effect-free.
    ///
    /// Every read the DAP performs is a read the *user did not ask the firmware
    /// to do* — hovering a variable, scrolling the memory view, resolving a
    /// symbol. Those must not fire bus read side effects, so this peeks rather
    /// than going through the real read path. Unmapped bytes are reported
    /// separately instead of being flattened into a convincing `0x00`.
    pub fn peek_memory(&self, addr: u64, len: usize) -> Result<(Vec<u8>, usize)> {
        use labwired_core::inspect::PeekByte;

        let machine_guard = self.machine.lock().unwrap();
        let Some(machine) = machine_guard.as_ref() else {
            return Err(anyhow!("Machine not initialized"));
        };

        let result = machine.peek(addr, len);
        let unreadable = result
            .bytes
            .iter()
            .filter(|b| matches!(b, PeekByte::Unmapped))
            .count();
        let bytes = result
            .bytes
            .iter()
            .map(|b| match b {
                PeekByte::Mapped(v) => *v,
                PeekByte::Unmapped => 0,
            })
            .collect();

        Ok((bytes, unreadable))
    }

    /// Convenience wrapper over [`Self::peek_memory`] for callers that only want
    /// the bytes (symbol resolution, variable decode).
    pub fn read_memory(&self, addr: u64, len: usize) -> Result<Vec<u8>> {
        self.peek_memory(addr, len).map(|(bytes, _)| bytes)
    }

    pub fn write_memory(&self, addr: u64, data: &[u8]) -> Result<()> {
        let mut machine_guard = self.machine.lock().unwrap();
        if let Some(machine) = machine_guard.as_mut() {
            self.record(JournalOp::WriteMemory(addr, data.to_vec()));
            machine
                .write_memory(addr as u32, data)
                .map_err(|e| anyhow!("Memory write failed: {:?}", e))
        } else {
            Err(anyhow!("Machine not initialized"))
        }
    }
}

impl LabwiredAdapter {
    /// Registers, PC, cycles and the machine's serialisable state, hashed.
    fn digest(machine: &dyn DebugControl) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        machine.get_cycle_count().hash(&mut h);
        machine.get_pc().hash(&mut h);
        for i in 0..machine.get_register_names().len() {
            machine.read_core_reg(i as u8).hash(&mut h);
        }
        serde_json::to_string(&machine.snapshot())
            .unwrap_or_default()
            .hash(&mut h);
        h.finish()
    }

    /// Save the current point. Returns its id and cycle count.
    pub fn snapshot_save(&self, label: Option<String>) -> Result<SnapshotInfo> {
        let guard = self.machine.lock().unwrap();
        let machine = guard
            .as_ref()
            .ok_or_else(|| anyhow!("Machine not initialized"))?;
        let (cycles, digest) = (machine.get_cycle_count(), Self::digest(machine.as_ref()));
        drop(guard);
        let mut journal = self.journal.lock().unwrap();
        if journal.launch.is_none() {
            return Err(anyhow!("no firmware loaded"));
        }
        journal.next_id += 1;
        let id = journal.next_id;
        let point = SavedPoint {
            id,
            label: label.unwrap_or_else(|| format!("state {id}")),
            ops: journal.ops.as_slice().into(),
            cycles,
            digest,
        };
        let info = SnapshotInfo {
            id,
            label: point.label.clone(),
            cycles,
        };
        journal.points.push(point);
        Ok(info)
    }

    /// Saved points, oldest first.
    pub fn snapshot_list(&self) -> Vec<SnapshotInfo> {
        self.journal
            .lock()
            .unwrap()
            .points
            .iter()
            .map(|p| SnapshotInfo {
                id: p.id,
                label: p.label.clone(),
                cycles: p.cycles,
            })
            .collect()
    }

    fn replay(&self, op: &JournalOp) {
        let _ = match op {
            JournalOp::Step => self.step().map(|_| ()),
            JournalOp::StepSource(kind, max) => self.step_source(*kind, *max).map(|_| ()),
            JournalOp::StepBack => self.step_back().map(|_| ()),
            JournalOp::Run(n) => self.continue_execution_chunk(*n).map(|_| ()),
            JournalOp::WriteMemory(a, d) => self.write_memory(*a, d),
            JournalOp::SetRegister(r, v) => self.set_register(*r, *v),
            JournalOp::SetPc(pc) => self.set_pc(*pc),
            JournalOp::Reset => self.reset(),
            JournalOp::ClearBreakpoints => {
                if let Some(m) = self.machine.lock().unwrap().as_mut() {
                    self.record(JournalOp::ClearBreakpoints);
                    m.clear_breakpoints();
                }
                Ok(())
            }
            JournalOp::AddBreakpoint(a) => self.add_breakpoint_addr(*a),
            JournalOp::RemoveBreakpoint(a) => self.remove_breakpoint_addr(*a),
        };
    }

    /// Return to saved point `id`: reload the firmware and replay every
    /// recorded call up to it, then check the machine matches what was saved.
    /// On a mismatch the previous machine is put back and this is an error.
    /// Reverse-step history starts empty after a restore.
    pub fn snapshot_restore(&self, id: u32) -> Result<SnapshotInfo> {
        let (launch, ops, point, points, next_id) = {
            let journal = self.journal.lock().unwrap();
            let point = journal
                .points
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or_else(|| anyhow!("no saved state {id}"))?;
            (
                journal
                    .launch
                    .clone()
                    .ok_or_else(|| anyhow!("no firmware loaded"))?,
                point.ops.clone(),
                point,
                journal.points.clone(),
                journal.next_id,
            )
        };
        // Keep what a failed restore must put back.
        let old_machine = self.machine.lock().unwrap().take();
        let old_ops = std::mem::take(&mut self.journal.lock().unwrap().ops);
        let old_cycles = self.cycle_count.load(Ordering::SeqCst);
        let old_trace = std::mem::replace(
            &mut *self.trace_buffer.lock().unwrap(),
            TraceBuffer::new(100_000),
        );
        let old_uart = std::mem::take(&mut *self.uart_sink.lock().unwrap());
        let old_rtt = std::mem::take(&mut *self.rtt_sink.lock().unwrap());
        // The reload builds a new machine with its own console capture.
        let old_console = self.console.lock().unwrap().take();
        let old_esp32_thread = self.esp32_thread.lock().unwrap().clone();

        let rebuilt = self.load_firmware(launch.0, launch.1).map(|()| {
            for op in ops.iter() {
                self.replay(op);
            }
        });
        let matches = rebuilt.is_ok()
            && self.machine.lock().unwrap().as_ref().is_some_and(|m| {
                m.get_cycle_count() == point.cycles && Self::digest(m.as_ref()) == point.digest
            });
        {
            let mut journal = self.journal.lock().unwrap();
            journal.points = points;
            journal.next_id = next_id;
        }
        if !matches {
            *self.machine.lock().unwrap() = old_machine;
            self.journal.lock().unwrap().ops = old_ops;
            self.cycle_count.store(old_cycles, Ordering::SeqCst);
            *self.trace_buffer.lock().unwrap() = old_trace;
            *self.uart_sink.lock().unwrap() = old_uart;
            *self.rtt_sink.lock().unwrap() = old_rtt;
            *self.console.lock().unwrap() = old_console;
            *self.esp32_thread.lock().unwrap() = old_esp32_thread;
            return Err(match rebuilt {
                Err(e) => anyhow!("restore failed reloading the firmware: {e}"),
                Ok(()) => anyhow!(
                    "restore refused: the replay did not reproduce saved state {id} at cycle {}; \
                     the previous state is unchanged",
                    point.cycles
                ),
            });
        }
        // Output up to the saved point was delivered before; do not repeat it.
        self.uart_sink.lock().unwrap().clear();
        self.rtt_sink.lock().unwrap().clear();
        if let Some(console) = self.console.lock().unwrap().as_ref() {
            console.lock().unwrap().clear();
        }
        self.forget_history();
        Ok(SnapshotInfo {
            id,
            label: point.label,
            cycles: point.cycles,
        })
    }
}

fn read_u32_le(machine: &dyn DebugControl, addr: u64) -> Option<u32> {
    let bytes = machine.read_memory(addr as u32, 4).ok()?;
    if bytes.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn board_io_kind_str(kind: labwired_config::BoardIoKind) -> &'static str {
    match kind {
        labwired_config::BoardIoKind::Led => "led",
        labwired_config::BoardIoKind::Button => "button",
        labwired_config::BoardIoKind::AdcInput => "adc_input",
        labwired_config::BoardIoKind::PwmOutput => "pwm_output",
        labwired_config::BoardIoKind::I2cDevice => "i2c_device",
        labwired_config::BoardIoKind::SpiDevice => "spi_device",
        labwired_config::BoardIoKind::UartDevice => "uart_device",
    }
}

fn board_io_signal_str(signal: labwired_config::BoardIoSignal) -> &'static str {
    match signal {
        labwired_config::BoardIoSignal::Output => "output",
        labwired_config::BoardIoSignal::Input => "input",
    }
}

fn profile_name(peripheral: &labwired_config::PeripheralConfig) -> Option<&str> {
    if let Some(value) = peripheral.config.get("profile") {
        if let Some(name) = value.as_str() {
            return Some(name);
        }
        tracing::warn!(
            "Peripheral '{}' has non-string profile; ignoring profile override",
            peripheral.id
        );
        return None;
    }

    if let Some(value) = peripheral.config.get("register_layout") {
        if let Some(name) = value.as_str() {
            return Some(name);
        }
        tracing::warn!(
            "Peripheral '{}' has non-string register_layout; ignoring layout override",
            peripheral.id
        );
    }
    None
}

fn gpio_offsets_for_peripheral(
    peripheral: &labwired_config::PeripheralConfig,
) -> Option<GpioOffsets> {
    if let Some(value) = peripheral.config.get("gpio_offsets") {
        if let (Some(input), Some(output)) = (
            value.get("input").and_then(|v| v.as_u64()),
            value.get("output").and_then(|v| v.as_u64()),
        ) {
            return Some(GpioOffsets {
                idr_offset: input,
                odr_offset: output,
                ra_output_packed: false,
            });
        }
        tracing::warn!(
            "GPIO peripheral '{}' has invalid gpio_offsets; expected numeric input and output offsets",
            peripheral.id
        );
    }

    if peripheral.r#type != "gpio" {
        return None;
    }

    let default_offsets = GpioOffsets {
        idr_offset: GPIO_F1_IDR_OFFSET,
        odr_offset: GPIO_F1_ODR_OFFSET,
        ra_output_packed: false,
    };

    let Some(layout_name) = profile_name(peripheral) else {
        return Some(default_offsets);
    };

    let layout = match labwired_core::peripherals::gpio::GpioRegisterLayout::from_str(layout_name) {
        Ok(layout) => layout,
        Err(err) => {
            tracing::warn!(
                "GPIO peripheral '{}' has invalid profile '{}': {}; defaulting to stm32f1 offsets",
                peripheral.id,
                layout_name,
                err
            );
            return Some(default_offsets);
        }
    };

    match layout {
        labwired_core::peripherals::gpio::GpioRegisterLayout::Stm32F1 => Some(default_offsets),
        labwired_core::peripherals::gpio::GpioRegisterLayout::Stm32V2 => Some(GpioOffsets {
            idr_offset: GPIO_V2_IDR_OFFSET,
            odr_offset: GPIO_V2_ODR_OFFSET,
            ra_output_packed: false,
        }),
        // NXP Kinetis: PDOR (output) at offset 0x0, PDIR (input) at 0x10.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Kinetis => Some(GpioOffsets {
            idr_offset: 0x10,
            odr_offset: 0x00,
            ra_output_packed: false,
        }),
        // Silicon Labs Series-2 EFR32 port struct: DOUT (output) at 0x10, DIN
        // (input) at 0x14 (efr32mg26_gpio_port.h, GPIO_PORT_TypeDef).
        labwired_core::peripherals::gpio::GpioRegisterLayout::Efr32s2 => Some(GpioOffsets {
            idr_offset: 0x14,
            odr_offset: 0x10,
            ra_output_packed: false,
        }),
        // Silicon Labs Series-0/1 EFM32 port struct: DOUT at 0x0C, DIN at 0x1C
        // (efm32gg_gpio_p.h / efm32pg1b_gpio_p.h, GPIO_P_TypeDef).
        labwired_core::peripherals::gpio::GpioRegisterLayout::Efm32s0
        | labwired_core::peripherals::gpio::GpioRegisterLayout::Efm32s1 => Some(GpioOffsets {
            idr_offset: 0x1C,
            odr_offset: 0x0C,
            ra_output_packed: false,
        }),
        // Renesas RA PORT: PCNTR1 @0x00 (PODR in [31:16]), PCNTR2 PIDR @0x04.
        labwired_core::peripherals::gpio::GpioRegisterLayout::RaPort => Some(GpioOffsets {
            idr_offset: 0x04,
            odr_offset: 0x00,
            ra_output_packed: true,
        }),
        // NXP i.MX RT GPIO: DR @0x00, PSR @0x08.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Imxrt => Some(GpioOffsets {
            idr_offset: 0x08,
            odr_offset: 0x00,
            ra_output_packed: false,
        }),
        // NXP LPC21xx/LPC22xx legacy GPIO: IOSET (reads the output latch)
        // @0x4, IOPIN @0x0 (lpc22xx.h).
        labwired_core::peripherals::gpio::GpioRegisterLayout::Lpc2xxx => Some(GpioOffsets {
            idr_offset: 0x00,
            odr_offset: 0x04,
            ra_output_packed: false,
        }),
        // QuickLogic EOS S3 MISC IO: IO_INPUT @0x0, IO_OUTPUT @0x4.
        labwired_core::peripherals::gpio::GpioRegisterLayout::EosS3 => Some(GpioOffsets {
            idr_offset: 0x00,
            odr_offset: 0x04,
            ra_output_packed: false,
        }),
        // MAX32650 GPIO: IN @0x24, OUT @0x18.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Max32650 => Some(GpioOffsets {
            idr_offset: 0x24,
            odr_offset: 0x18,
            ra_output_packed: false,
        }),
        // DA14 P0 and P1 data sit in two words of one block; a single
        // offset pair cannot address both ports, so skip the binding.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Da14 => None,
        // nRF52 GPIO register layout isn't mapped for DAP board-IO bindings;
        // skip it gracefully (callers use `?`, so None drops the binding).
        labwired_core::peripherals::gpio::GpioRegisterLayout::Nrf52 => None,
        // nRF54L family (nRF54L05/10/15, nRF54LM20A/B): OUT at 0x000, IN at
        // 0x00C, from the Nordic MDK SVD (GLOBAL_P2).
        //
        // Mapped rather than skipped like nRF52 above, because on this family
        // the arithmetic is well defined: the chip yaml declares each port at
        // the VENDOR's own base with the block starting at OUT, so
        // `base + offset` lands on the register. The nRF52 profiles back-offset
        // their base instead, which is why `base + 0x504` is not a safe thing
        // for this function to assume there.
        //
        // These are the same two numbers `GpioPort::odr_offset()` and
        // `idr_offset()` return for this layout; keep the three in step.
        // Microchip SAM (SAM D21 / D51 / E5x) PORT GROUP: OUT at 0x10, IN at
        // 0x20 (ATSAMD21G18A.svd, cluster GROUP). Mapped rather than skipped
        // for the same reason the nRF54L arm is: the chip yaml declares each
        // GROUP at its own true base (PA 0x41004400, PB 0x41004480), with the
        // register map starting at DIR, so `base + offset` lands on the
        // register with no back-offset to guess at.
        //
        // These are the same two numbers `GpioPort::odr_offset()` and
        // `idr_offset()` return for this layout; keep the three in step.
        labwired_core::peripherals::gpio::GpioRegisterLayout::SamPort => Some(GpioOffsets {
            idr_offset: 0x20,
            odr_offset: 0x10,
            ra_output_packed: false,
        }),
        labwired_core::peripherals::gpio::GpioRegisterLayout::Nrf54l => Some(GpioOffsets {
            idr_offset: 0x00C,
            odr_offset: 0x000,
            ra_output_packed: false,
        }),
        // WCH CH32V003: the data registers keep the STM32F1 offsets — INDR
        // @0x08, OUTDR @0x0C (ch32v00x.h GPIO_TypeDef). Only the config
        // register differs (one 8-pin CFGLR @0x00, no CFGHR), and that is a
        // `GpioPort` concern, not a DAP board-IO one. These are the same two
        // numbers `GpioPort::odr_offset()` / `idr_offset()` return for this
        // layout; keep the three in step.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Wch => Some(default_offsets),
        // Arm CMSDK AHB GPIO: DATA (pad input) @0x00, DATAOUT @0x04. These
        // are the same two numbers `GpioPort::odr_offset()` /
        // `idr_offset()` return for this layout; keep the three in step.
        labwired_core::peripherals::gpio::GpioRegisterLayout::Cmsdk => Some(GpioOffsets {
            idr_offset: 0x00,
            odr_offset: 0x04,
            ra_output_packed: false,
        }),
    }
}

fn resolve_board_io_bindings(
    chip: &labwired_config::ChipDescriptor,
    manifest: &labwired_config::SystemManifest,
) -> Vec<ResolvedBoardIoBinding> {
    let peripheral_gpio_windows: HashMap<String, (u64, GpioOffsets)> =
        labwired_core::bus::merged_peripheral_configs(chip, manifest)
            .iter()
            .filter_map(|p| {
                let offsets = gpio_offsets_for_peripheral(p)?;
                Some((p.id.to_ascii_lowercase(), (p.base_address, offsets)))
            })
            .collect();

    let mut resolved = Vec::new();
    for binding in &manifest.board_io {
        if binding.pin > 31 {
            tracing::warn!(
                "Skipping board_io binding '{}' with invalid pin {}",
                binding.id,
                binding.pin
            );
            continue;
        }

        let peripheral_key = binding.peripheral.to_ascii_lowercase();
        let Some((base_addr, gpio_offsets)) = peripheral_gpio_windows.get(&peripheral_key).copied()
        else {
            tracing::warn!(
                "Skipping board_io binding '{}' because GPIO peripheral '{}' was not found",
                binding.id,
                binding.peripheral
            );
            continue;
        };

        let register_offset = match binding.signal {
            labwired_config::BoardIoSignal::Input => gpio_offsets.idr_offset,
            labwired_config::BoardIoSignal::Output => gpio_offsets.odr_offset,
        };

        let pin_shift = if binding.signal == labwired_config::BoardIoSignal::Output
            && gpio_offsets.ra_output_packed
            && binding.pin < 16
        {
            binding.pin + 16
        } else {
            binding.pin
        };

        resolved.push(ResolvedBoardIoBinding {
            id: binding.id.clone(),
            kind: binding.kind,
            signal: binding.signal,
            active_high: binding.active_high,
            register_addr: base_addr + register_offset,
            pin_mask: 1u32 << pin_shift,
        });
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// Chip scaffold shared by the board_io resolution tests: name "test",
    /// one Cortex-M gpio peripheral at `base`, optional one-key register
    /// layout config, caller-chosen flash/ram windows.
    fn gpio_chip(
        id: &str,
        base: u64,
        config: Option<(&str, &str)>,
        flash: (u64, u64),
        ram: (u64, u64),
    ) -> labwired_config::ChipDescriptor {
        let mut config_map = HashMap::new();
        if let Some((key, value)) = config {
            config_map.insert(key.to_string(), value.into());
        }
        labwired_config::ChipDescriptor {
            schema_version: "1.0".to_string(),
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            name: "test".to_string(),
            cpu_hz: 0,
            arch: labwired_config::Arch::Arm,
            core: None,
            flash: labwired_config::MemoryRange {
                base: flash.0,
                size: flash.1,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: labwired_config::MemoryRange {
                base: ram.0,
                size: ram.1,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            peripherals: vec![labwired_config::PeripheralConfig {
                id: id.to_string(),
                r#type: "gpio".to_string(),
                base_address: base,
                size: None,
                irq: None,
                irq_controller: None,
                clock: None,
                config: config_map,
            }],
            pins: Default::default(),
            analog_pins: Default::default(),
            io_voltage_v: None,
            gpio_input_thresholds: None,
            reset_input: None,
            supply_monitor: None,
            include: None,
        }
    }

    /// Board-I/O manifest shared by the four tests: fixed system/chip names,
    /// caller-supplied bindings.
    fn board_io_manifest(
        bindings: Vec<labwired_config::BoardIoBinding>,
    ) -> labwired_config::SystemManifest {
        board_io_manifest_with_peripherals(bindings, Vec::new())
    }

    fn board_io_manifest_with_peripherals(
        bindings: Vec<labwired_config::BoardIoBinding>,
        peripherals: Vec<labwired_config::PeripheralConfig>,
    ) -> labwired_config::SystemManifest {
        labwired_config::SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system".to_string(),
            chip: "test-chip".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: bindings,
            debug_uart: None,
            wifi_ap: None,
            peripherals,
        }
    }

    fn gpio_peripheral(
        id: &str,
        base_address: u64,
        size: Option<&str>,
        irq: Option<u32>,
        config: HashMap<String, serde_yaml::Value>,
    ) -> labwired_config::PeripheralConfig {
        labwired_config::PeripheralConfig {
            id: id.to_string(),
            r#type: "gpio".to_string(),
            base_address,
            size: size.map(str::to_string),
            irq,
            irq_controller: None,
            clock: None,
            config,
        }
    }

    /// One active-high board_io contact.
    fn binding(
        id: &str,
        kind: labwired_config::BoardIoKind,
        peripheral: &str,
        pin: u8,
        signal: labwired_config::BoardIoSignal,
    ) -> labwired_config::BoardIoBinding {
        labwired_config::BoardIoBinding {
            id: id.to_string(),
            kind,
            peripheral: peripheral.to_string(),
            pin,
            signal,
            active_high: true,
            device_type: None,
            i2c_address: None,
            channel: None,
            emission: None,
        }
    }

    fn led(peripheral: &str, pin: u8) -> labwired_config::BoardIoBinding {
        binding(
            "led",
            labwired_config::BoardIoKind::Led,
            peripheral,
            pin,
            labwired_config::BoardIoSignal::Output,
        )
    }

    fn button(peripheral: &str, pin: u8) -> labwired_config::BoardIoBinding {
        binding(
            "button",
            labwired_config::BoardIoKind::Button,
            peripheral,
            pin,
            labwired_config::BoardIoSignal::Input,
        )
    }

    #[test]
    fn step_back_and_step_out_error_before_machine_attached() {
        // The server relies on these returning Err pre-init so it can reply with
        // a DAP error response instead of a false success.
        let adapter = LabwiredAdapter::new();
        assert!(
            adapter.step_back().is_err(),
            "step_back must error before a machine is attached"
        );
        assert!(
            adapter.step_out().is_err(),
            "step_out must error before a machine is attached"
        );
        assert!(
            adapter.step().is_err(),
            "step must error before a machine is attached"
        );
        assert!(
            adapter.set_pc(0x0800_0000).is_err(),
            "set_pc must error before a machine is attached"
        );
    }

    #[test]
    fn test_resolve_board_io_bindings_uses_default_gpio_offsets() {
        let chip = gpio_chip(
            "gpioa",
            0x4001_0800,
            None,
            (0x0800_0000, 125 * 1024),
            (0x2000_0000, 32000),
        );
        let manifest = board_io_manifest(vec![led("gpioa", 5)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x4001_0800 + GPIO_F1_ODR_OFFSET);
    }

    #[test]
    fn test_resolve_board_io_bindings_uses_stm32v2_gpio_offsets() {
        let chip = gpio_chip(
            "gpiob",
            0x4202_0400,
            Some(("profile", "stm32v2")),
            (0x0800_0000, 125 * 1024),
            (0x2000_0000, 32000),
        );
        let manifest = board_io_manifest(vec![led("gpiob", 0), button("gpiob", 13)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].register_addr, 0x4202_0400 + GPIO_V2_ODR_OFFSET);
        assert_eq!(resolved[1].register_addr, 0x4202_0400 + GPIO_V2_IDR_OFFSET);
    }

    #[test]
    fn test_resolve_board_io_bindings_uses_sam_port_gpio_offsets() {
        let chip = gpio_chip(
            "porta",
            0x4100_4400,
            Some(("profile", "sam_port")),
            (0x0, 256 * 1024),
            (0x2000_0000, 32 * 1024),
        );
        let manifest = board_io_manifest(vec![led("porta", 17), button("porta", 15)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].register_addr, 0x4100_4400 + 0x10); // OUT
        assert_eq!(resolved[1].register_addr, 0x4100_4400 + 0x20); // IN
    }

    #[test]
    fn test_resolve_board_io_bindings_accepts_custom_gpio_offsets() {
        let mut chip = gpio_chip(
            "gpioa",
            0x4000_0000,
            None,
            (0x0, 64 * 1024),
            (0x2000_0000, 4 * 1024),
        );
        let peripheral = &mut chip.peripherals[0];
        peripheral.r#type = "k32w041_gpio".to_string();
        peripheral.config.insert(
            "gpio_offsets".to_string(),
            serde_yaml::from_str("{ input: 0x2100, output: 0x2200 }")
                .expect("custom GPIO offsets parse"),
        );
        let manifest = board_io_manifest(vec![button("gpioa", 2), led("gpioa", 3)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].register_addr, 0x4000_0000 + 0x2100);
        assert_eq!(resolved[0].pin_mask, 1 << 2);
        assert_eq!(resolved[1].register_addr, 0x4000_0000 + 0x2200);
        assert_eq!(resolved[1].pin_mask, 1 << 3);
    }

    #[test]
    fn test_resolve_board_io_bindings_includes_manifest_only_gpio_peripheral() {
        let mut chip = gpio_chip(
            "unused",
            0x4000_0000,
            None,
            (0x0, 64 * 1024),
            (0x2000_0000, 4 * 1024),
        );
        chip.peripherals.clear();
        let mut config = HashMap::new();
        config.insert("profile".to_string(), "sam_port".into());
        let manifest = board_io_manifest_with_peripherals(
            vec![led("gpioa", 7)],
            vec![gpio_peripheral(
                "gpioa",
                0x4100_4400,
                Some("4KB"),
                Some(7),
                config,
            )],
        );

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x4100_4400 + 0x10);
        assert_eq!(resolved[0].pin_mask, 1 << 7);
    }

    #[test]
    fn test_resolve_board_io_bindings_applies_manifest_gpio_overrides() {
        let chip = gpio_chip(
            "gpioa",
            0x4000_0000,
            Some(("profile", "stm32v2")),
            (0x0, 64 * 1024),
            (0x2000_0000, 4 * 1024),
        );
        let mut config = HashMap::new();
        config.insert(
            "gpio_offsets".to_string(),
            serde_yaml::from_str("{ input: 0x2100, output: 0x2200 }")
                .expect("custom GPIO offsets parse"),
        );
        let manifest = board_io_manifest_with_peripherals(
            vec![led("gpioa", 5)],
            vec![gpio_peripheral(
                "gpioa",
                0x5000_0000,
                Some("8KB"),
                Some(9),
                config,
            )],
        );

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x5000_0000 + 0x2200);
        assert_eq!(resolved[0].pin_mask, 1 << 5);
    }

    #[test]
    fn test_resolve_board_io_bindings_custom_offsets_keep_normal_pin_numbering() {
        let mut chip = gpio_chip(
            "gpioa",
            0x4000_0000,
            None,
            (0x0, 64 * 1024),
            (0x2000_0000, 4 * 1024),
        );
        let peripheral = &mut chip.peripherals[0];
        peripheral.r#type = "k32w041_gpio".to_string();
        peripheral.config.insert(
            "gpio_offsets".to_string(),
            serde_yaml::from_str("{ input: 0x04, output: 0x00 }")
                .expect("custom GPIO offsets parse"),
        );
        let manifest = board_io_manifest(vec![led("gpioa", 5)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x4000_0000);
        assert_eq!(resolved[0].pin_mask, 1 << 5);
    }

    #[test]
    fn test_resolve_board_io_bindings_uses_ra_port_output_bit_numbering() {
        let chip = gpio_chip(
            "porta",
            0x4000_0000,
            Some(("profile", "ra_port")),
            (0x0, 64 * 1024),
            (0x2000_0000, 4 * 1024),
        );
        let manifest = board_io_manifest(vec![led("porta", 5)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x4000_0000);
        assert_eq!(resolved[0].pin_mask, 1 << 21);
    }

    #[test]
    fn test_resolve_board_io_bindings_register_layout_alias_still_supported() {
        let chip = gpio_chip(
            "gpiob",
            0x4202_0400,
            Some(("register_layout", "stm32v2")),
            (0x0800_0000, 125 * 1024),
            (0x2000_0000, 32000),
        );
        let manifest = board_io_manifest(vec![led("gpiob", 0)]);

        let resolved = resolve_board_io_bindings(&chip, &manifest);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].register_addr, 0x4202_0400 + GPIO_V2_ODR_OFFSET);
    }

    #[test]
    fn test_adapter_read_memory() {
        let elf_path =
            labwired_core::test_support::target_dir().join("thumbv7m-none-eabi/debug/firmware");
        if !elf_path.exists() {
            labwired_core::test_support::skip_or_fail_missing_firmware(
                "dap-firmware",
                &format!("DAP test firmware ({})", elf_path.display()),
                "cargo build -p firmware --target thumbv7m-none-eabi",
            );
            return;
        }

        let adapter = LabwiredAdapter::new();
        adapter
            .load_firmware(elf_path, None)
            .expect("Failed to load firmware");

        // Read first few bytes of Flash (Vector Table)
        let data = adapter.read_memory(0x0, 4).expect("Failed to read memory");
        assert_eq!(data.len(), 4);
    }

    #[test]
    fn test_adapter_uart_capture() {
        let elf_path = labwired_core::test_support::target_dir()
            .join("thumbv7m-none-eabi/debug/firmware-ci-fixture");
        if !elf_path.exists() {
            labwired_core::test_support::skip_or_fail_missing_firmware(
                "firmware-ci-fixture",
                &format!("firmware-ci-fixture ELF ({})", elf_path.display()),
                "cargo build -p firmware-ci-fixture --target thumbv7m-none-eabi",
            );
            return;
        }

        let adapter = LabwiredAdapter::new();
        adapter
            .load_firmware(elf_path, None)
            .expect("Failed to load firmware");

        // Step for a while to let it write "OK\n"
        // In firmware-ci-fixture, Reset calls main which writes 'O', 'K', '\n'
        for _ in 0..200 {
            let _ = adapter.step().unwrap();
        }

        let output = adapter.poll_uart();
        let text = String::from_utf8_lossy(&output);
        assert!(
            text.contains("OK"),
            "UART output should contain 'OK', got: '{}'",
            text
        );
    }

    #[test]
    fn test_step_back_registers_and_memory() {
        let adapter = LabwiredAdapter::new();
        // Setup a simple machine manually for testing
        let mut bus = labwired_core::bus::SystemBus::new();
        let (cpu, _) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
        bus.add_observer(adapter.mem_tracker.clone());

        let mut machine = labwired_core::Machine::new(cpu, bus);
        machine.set_pc(0x100);
        machine.write_core_reg(0, 42);

        *adapter.machine.lock().unwrap() = Some(Box::new(machine));

        // 1. Perform a step that changes state
        // We'll mock the trace recording since we can't easily run a "real" instruction here without firmware
        let trace = crate::trace::InstructionTrace {
            pc: 0x100,
            instruction: 0xBF00, // NOP
            cycle: 0,
            function: None,
            register_delta: {
                let mut map = std::collections::BTreeMap::new();
                map.insert(0, (42, 100)); // R0 changed from 42 to 100
                map
            },
            memory_writes: vec![crate::trace::MemoryWrite {
                address: 0x20000000,
                old_value: 0xAA,
                new_value: 0xBB,
            }],
            stack_depth: 0,
            mnemonic: None,
        };

        adapter.trace_buffer.lock().unwrap().record(trace);

        // Apply the "new" state to the machine to simulate forward progress
        {
            let mut guard = adapter.machine.lock().unwrap();
            let m = guard.as_mut().unwrap();
            m.write_core_reg(0, 100);
            m.write_memory(0x20000000, &[0xBB]).unwrap();
            m.set_pc(0x102);
            adapter.cycle_count.fetch_add(1, Ordering::SeqCst);
        }

        // 2. Perform step_back
        adapter.step_back().expect("Step back failed");

        // 3. Verify state is restored
        let m_guard = adapter.machine.lock().unwrap();
        let m = m_guard.as_ref().unwrap();
        assert_eq!(m.get_pc(), 0x100);
        assert_eq!(m.read_core_reg(0), 42);
        let mem = m.read_memory(0x20000000, 1).unwrap();
        assert_eq!(mem[0], 0xAA);
        assert_eq!(adapter.get_cycle_count(), 0);
    }

    #[test]
    fn test_get_peripherals_json() {
        let adapter = LabwiredAdapter::new();
        let mut bus = labwired_core::bus::SystemBus::new();
        let (cpu, _) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
        let machine = labwired_core::Machine::new(cpu, bus);
        *adapter.machine.lock().unwrap() = Some(Box::new(machine));

        let json = adapter.get_peripherals_json();
        let peripherals = json["peripherals"].as_array().unwrap();

        // SystemBus::new() adds several peripherals (uart1, afio, gpioa, etc.)
        assert!(peripherals.len() >= 5);

        let uart1 = peripherals.iter().find(|p| p["name"] == "uart1").unwrap();
        assert_eq!(uart1["base"], 0x4000_C000);

        // uart1 is a mock, it has no declarative registers by default
        // But the JSON structure should still be correct
        assert!(uart1["registers"].is_array());
    }

    #[test]
    fn test_get_rtos_state_json() {
        let adapter = LabwiredAdapter::new();
        let json = adapter.get_rtos_state_json();
        let tasks = json["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0]["name"], "Idle");
        assert_eq!(tasks[0]["state"], "Running");
    }

    #[test]
    fn test_reverse_step_stress_test() {
        let adapter = LabwiredAdapter::new();
        let mut bus = labwired_core::bus::SystemBus::new();
        let (cpu, _) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
        bus.add_observer(adapter.mem_tracker.clone());

        let mut machine = labwired_core::Machine::new(cpu, bus);
        machine.set_pc(0x100);
        *adapter.machine.lock().unwrap() = Some(Box::new(machine));

        // Let's capture the INITIAL state (snapshot)
        let initial_registers: Vec<u32> = (0..16)
            .map(|i| {
                let guard = adapter.machine.lock().unwrap();
                guard.as_ref().unwrap().read_core_reg(i as u8)
            })
            .collect();

        // Simulate 100 random state transitions (mocked for speed/simplicity)
        for i in 0u32..100 {
            let trace = crate::trace::InstructionTrace {
                pc: 0x100 + (i * 2),
                instruction: 0xBF00,
                cycle: i as u64,
                function: None,
                register_delta: {
                    let mut map = std::collections::BTreeMap::new();
                    map.insert(0, (i, i + 1));
                    map
                },
                memory_writes: vec![crate::trace::MemoryWrite {
                    address: (0x20000000 + (i * 4)) as u64,
                    old_value: 0,
                    new_value: 0xFF,
                }],
                stack_depth: 0,
                mnemonic: None,
            };
            adapter.trace_buffer.lock().unwrap().record(trace);

            // Advance machine
            let mut guard = adapter.machine.lock().unwrap();
            let m = guard.as_mut().unwrap();
            m.write_core_reg(0, i + 1);
            m.write_memory(0x20000000 + (i * 4), &[0xFF]).unwrap();
            m.set_pc(0x100 + (i * 2) + 2);
            adapter.cycle_count.fetch_add(1, Ordering::SeqCst);
        }

        // Now reverse all 100 steps
        for _ in 0..100 {
            adapter.step_back().unwrap();
        }

        // Verify state matches initial
        let guard = adapter.machine.lock().unwrap();
        let m = guard.as_ref().unwrap();
        assert_eq!(m.get_pc(), 0x100);
        for (i, expected) in initial_registers.iter().enumerate().take(16) {
            assert_eq!(m.read_core_reg(i as u8), *expected);
        }
        assert_eq!(adapter.get_cycle_count(), 0);
    }

    #[test]
    fn test_write_memory() {
        let adapter = LabwiredAdapter::new();
        {
            let mut bus = labwired_core::bus::SystemBus::new();
            let (cpu, _) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
            let machine = labwired_core::Machine::new(cpu, bus);
            *adapter.machine.lock().unwrap() = Some(Box::new(machine));
        }

        let addr = 0x2000_1000;
        let data = vec![0xDE, 0xAD, 0xBE, 0xEF];

        adapter.write_memory(addr, &data).unwrap();

        let read_data = adapter.read_memory(addr, 4).unwrap();
        assert_eq!(read_data, data);
    }

    #[test]
    fn test_resolve_arch_rejects_unknown() {
        let err = LabwiredAdapter::resolve_arch(labwired_core::Arch::Unknown)
            .expect_err("Unknown architecture should be rejected");
        assert!(err
            .to_string()
            .contains("Unsupported or unknown firmware architecture"));
    }

    /// Load the ESP32-C3 fixture with its system manifest.
    ///
    /// Deliberately a CHECKED-IN fixture rather than a build artifact: the older
    /// tests above bail with `if !elf_path.exists() { return; }`, which passes
    /// vacuously on any machine that has not built that firmware. This one always
    /// runs. The C3 is the right chip for these tests because its peripherals are
    /// declarative, so `inspect` genuinely decodes ~29 peripherals' registers —
    /// a chip with no register schema would exercise nothing.
    fn load_c3_fixture() -> LabwiredAdapter {
        let elf = PathBuf::from("../../tests/fixtures/esp32c3-demo.elf");
        let system = PathBuf::from("../../examples/esp32c3-blinky/system.yaml");
        assert!(elf.exists(), "checked-in fixture missing: {:?}", elf);
        assert!(system.exists(), "checked-in manifest missing: {:?}", system);

        let adapter = LabwiredAdapter::new();
        adapter
            .load_firmware(elf, Some(system))
            .expect("failed to load the ESP32-C3 fixture");
        adapter
    }

    /// Looking at a peripheral must not change it.
    ///
    /// This is the regression test for a real defect: `get_peripherals_json` used
    /// to read every register through `read_memory`, i.e. the live bus read path.
    /// Expanding the Peripherals tree in VS Code therefore fired read side
    /// effects, and a read-to-clear status register was cleared by the act of
    /// displaying it — the firmware under test then missed the event, and the bug
    /// only appeared when the debugger was open. Routing through `inspect`/`peek`
    /// makes the view passive.
    #[test]
    fn inspecting_peripherals_does_not_perturb_the_machine() {
        let adapter = load_c3_fixture();

        // Get into a live state first; a machine that has never run has little
        // state to disturb, which would make this pass for the wrong reason.
        for _ in 0..2_000 {
            if adapter.step().is_err() {
                break;
            }
        }

        let snapshot_of = |adapter: &LabwiredAdapter| -> String {
            let guard = adapter.machine.lock().unwrap();
            let machine = guard.as_ref().expect("machine attached");
            serde_json::to_string(&machine.snapshot()).expect("snapshot serializes")
        };

        let before = snapshot_of(&adapter);

        // Poll hard, the way a debugger does on every stop.
        for _ in 0..50 {
            let peripherals = adapter.get_peripherals_json();
            assert!(
                peripherals["peripherals"]
                    .as_array()
                    .is_some_and(|p| !p.is_empty()),
                "fixture should enumerate peripherals; got {peripherals}"
            );
        }

        let after = snapshot_of(&adapter);

        assert_eq!(
            before, after,
            "reading the peripheral view changed machine state — the debugger is perturbing the run it is meant to observe"
        );
    }

    /// The whole point of the schema work: peripherals decode NAMED registers.
    ///
    /// Guards the shape the VS Code Peripherals tree consumes (`name`/`offset`/
    /// `value`/`fields`), which is not covered by any Rust type — the DAP hands
    /// VS Code untyped JSON, so a renamed field would break the tree silently.
    #[test]
    fn peripheral_json_decodes_named_registers_with_fields() {
        let adapter = load_c3_fixture();
        let json = adapter.get_peripherals_json();
        let peripherals = json["peripherals"].as_array().expect("peripherals array");

        let decoding: Vec<_> = peripherals
            .iter()
            .filter(|p| p["registers"].as_array().is_some_and(|r| !r.is_empty()))
            .collect();

        assert!(
            !decoding.is_empty(),
            "no peripheral decoded any register — the Peripherals tree would read \
             'No register descriptors available' for all {} entries",
            peripherals.len()
        );

        let register = &decoding[0]["registers"][0];
        assert!(
            register["name"].as_str().is_some_and(|n| !n.is_empty()),
            "register needs a name, got {register}"
        );
        assert!(register["offset"].is_number(), "register needs an offset");
        assert!(
            register["fields"].is_array(),
            "register needs a fields array"
        );

        // `value` is deliberately number-OR-null: a register whose model
        // implements no `peek` has no answer, and reporting 0 there would be
        // indistinguishable from a real zero. `readable` must agree with it, so
        // the tree can render an em dash instead of inventing data.
        for peripheral in &decoding {
            for reg in peripheral["registers"].as_array().expect("registers array") {
                let has_value = reg["value"].is_number();
                assert!(
                    has_value || reg["value"].is_null(),
                    "register value must be a number or null, got {}",
                    reg["value"]
                );
                assert_eq!(
                    reg["readable"].as_bool(),
                    Some(has_value),
                    "`readable` disagrees with `value` on {} — the tree would either \
                     hide real data or render a null as though it were a reading",
                    reg["name"]
                );
            }
        }

        // ...and at least one register must actually carry a reading, or the
        // whole Peripherals tree is names with nothing behind them.
        let readable_total: usize = decoding
            .iter()
            .flat_map(|p| p["registers"].as_array().expect("registers array"))
            .filter(|r| r["value"].is_number())
            .count();
        assert!(
            readable_total > 0,
            "every decoded register is unreadable — the tree would show names and \
             no values at all"
        );

        // `kind` is passed through from inspect so the UI can say "native" rather
        // than implying a peripheral has no registers at all.
        assert!(
            decoding[0]["kind"].as_str().is_some(),
            "peripheral should carry its inspect kind"
        );
    }
}
