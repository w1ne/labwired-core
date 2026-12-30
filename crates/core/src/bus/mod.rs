// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::memory::LinearMemory;
use crate::peripherals::nvic::NvicState;
use crate::peripherals::uart::Uart;
use crate::{Peripheral, SimResult};
use labwired_config::{parse_size, ChipDescriptor, PeripheralConfig, SystemManifest};
use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;

mod accessors;
mod analog_mux;
mod trait_def;

pub use trait_def::{Bus, FetchPermission};
mod attach;
mod attached_devices;
pub mod bus_trace;
mod can_bridge_service;
mod can_devices;
mod construct;
mod debug_watch;
pub(crate) mod declarative_device;
mod declarative_onewire_attach;
mod device_hooks;
pub(crate) mod embedded_descriptors;
pub(crate) mod external_devices;
mod faults;
mod from_config;
pub use from_config::merged_peripheral_configs;
mod ina219_circuit;
pub mod interrupt_fabric;
pub mod known_stubs;
mod memory_policy;
mod mmio_activity;
mod mmio_words;
mod motors;
pub(crate) use motors::classify_logic_rail;
mod observed_device;
pub mod open_drain;
pub(crate) mod part_pack;
mod pms;
mod policy;
mod profiles;
mod resident_device;
mod routing;
mod samd51_storage;
pub mod sim_inputs;
mod spi_cs;
pub(crate) mod tick;
mod timed_can;
mod timer_kernel_clock;

pub use can_devices::*;
pub use observed_device::ObservedDevice;
pub use resident_device::{
    BusResidentDevice, DeviceOutputObserverBinding, DevicePinPad, DevicePins,
};

pub use bus_trace::{new_log, BusPayload, BusTraceEvent, BusTraceLog, I2cSym};
pub(crate) use ina219_circuit::CircuitIna219Lookup;
pub use interrupt_fabric::{
    Esp32c3Fabric, Esp32c3IntcCache, Esp32s3Fabric, Esp32s3IrqAudit, Esp32s3IrqDivergence,
    InterruptFabric, MatrixCtrlOffsets,
};
pub use memory_policy::{CpuWritePolicy, MemoryPolicyReport, RegionPolicyStats, RegionViolation};
pub(crate) use motors::CircuitMotorLookup;
pub use motors::{
    ExternalMechanicalFrame, ExternalMechanicalInput, ExternalMechanicalInterval,
    ExternalShaftObservation, ExternalShaftState, MotorCoupling, MotorSnapshot,
    STEPPER_SNAPSHOT_KIND,
};

impl SystemBus {
    /// Exception entry consumed the pend of NVIC line `irq`: re-arm every
    /// chain parked on it for the next cycle, where its per-cycle re-pend
    /// would have landed.
    fn unpark_level_events(&mut self, irq: u32) {
        if self.parked_level_events.is_empty() {
            return;
        }
        let mut woken = Vec::new();
        self.parked_level_events.retain(|&(idx, token, line)| {
            if line == irq {
                woken.push((idx, token));
                false
            } else {
                true
            }
        });
        for (idx, token) in woken {
            self.parked_level_events.retain(|&(p, _, _)| p != idx);
            let deadline = self.current_cycle + 1;
            self.pending_schedule.push((idx, deadline, token));
        }
    }

    /// Cycles until the earliest event an MMIO write armed in the running CPU
    /// batch (still in `pending_schedule`, not yet on the scheduler heap), or
    /// `None` when nothing is pending. A batch loop ends at `Some(0)` and
    /// clamps multi-instruction chunks to the rest, so the post-batch drain
    /// delivers the event on its own cycle. Without `event-scheduler` nothing
    /// is ever pending, so this is inert there.
    #[inline(always)]
    pub(crate) fn pending_wake_left(&self) -> Option<u64> {
        if self.pending_schedule.is_empty() {
            return None;
        }
        self.pending_schedule
            .iter()
            .map(|&(_, deadline, _)| deadline.saturating_sub(self.current_cycle))
            .min()
    }

    /// Describe the currently active legacy per-step entries.
    ///
    /// This is intentionally a diagnostic view of the assembled bus, not a
    /// second execution path.  Consumers use it to tie profile entries back
    /// to the concrete device window before attempting a scheduler migration.
    pub fn legacy_tick_entry_descriptors(&self) -> Vec<(String, u64, u64)> {
        self.legacy_tick_indices
            .iter()
            .filter_map(|&idx| {
                self.peripherals
                    .get(idx)
                    .map(|p| (p.name.clone(), p.base, p.size))
            })
            .collect()
    }

    #[inline]
    fn legacy_tick_index_eligible(p: &PeripheralEntry) -> bool {
        let uses_scheduler = p.dev.uses_scheduler();
        if cfg!(feature = "event-scheduler") {
            !uses_scheduler && p.dev.needs_legacy_walk()
        } else {
            // Scheduler-capable peripherals still use their legacy tick
            // fallback here (for example, RP2040 USB host polling).
            uses_scheduler || p.dev.needs_legacy_walk()
        }
    }

    #[inline]
    fn legacy_tick_index_active(p: &PeripheralEntry) -> bool {
        Self::legacy_tick_index_eligible(p) && p.dev.legacy_tick_active()
    }

    /// True when CPU idle fast-forward can skip the legacy peripheral walk for
    /// the skipped window without dropping observable work. Scheduler-driven
    /// peripherals are safe because the machine clamps to their next deadline;
    /// inert or currently-inactive legacy peripherals have no tick output to
    /// lose. Active non-scheduler legacy work blocks fast-forward until the
    /// normal tick path drains it.
    pub(crate) fn idle_fast_forward_legacy_safe(&self) -> bool {
        // Scheduler-backed devices can also have outstanding tick_with_bus
        // work (e.g. DMA). Only explicit bounded pollers may defer it.
        if self
            .bus_tick_indices
            .iter()
            .any(|&i| !self.peripherals[i].dev.idle_poll_bus_tick())
        {
            return false;
        }
        self.legacy_walk_disabled
            || self
                .peripherals
                .iter()
                .all(|p| p.dev.uses_scheduler() || !p.dev.legacy_tick_active())
    }

    /// Arm the ESP32-S3 walk-free interrupt differential audit on this bus.
    ///
    /// From here every walk-free bus boundary computes the routed S3 state both
    /// the CACHED way (what the write choke and the event path left behind) and
    /// the POLLED way (a fresh poll of every scheduler-driven peripheral), and
    /// records disagreements. Test harness only — see [`Esp32s3IrqAudit`] for
    /// what the audit is for and why it does not repair what it finds.
    #[doc(hidden)]
    pub fn install_esp32s3_irq_audit(&mut self) {
        self.esp32s3_irq_audit = Some(Box::default());
    }

    /// Read the audit's findings so far, leaving it armed. `None` if
    /// [`Self::install_esp32s3_irq_audit`] was never called — which a gate must
    /// distinguish from "armed and clean", because an audit that never ran
    /// reads exactly like one that found nothing.
    #[doc(hidden)]
    pub fn esp32s3_irq_audit(&self) -> Option<&Esp32s3IrqAudit> {
        self.esp32s3_irq_audit.as_deref()
    }
}

/// A pin port whose pulls a pad-control block keeps (see
/// [`crate::pins::PadControl`]): both bus indices and the encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PadControlLink {
    /// Bus index of the pad-control block (PORTx, PFS, IOMUXC).
    pub(crate) block: usize,
    /// Bus index of the pin port.
    pub(crate) port: usize,
    pub(crate) control: crate::pins::PadControl,
}

/// An RTC_IO block and the GPIO port that follows its pad mux: both bus
/// indices (see `SystemBus::rtc_io_link`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RtcIoLink {
    /// Bus index of the RTC_IO block.
    pub(crate) rtc: usize,
    /// Bus index of the GPIO port.
    pub(crate) gpio: usize,
}

/// Peripherals that name the pads they drive (nRF `PSEL`) and the pin ports
/// that read those claims, resolved when a world `gpio_net` first joins a pad
/// (`join_net_pads`). A write to an owner can move a pad between its GPIO
/// latch and a peripheral line, so it is bracketed like an RP2040 IO_BANK0
/// write: the ports report what moved, re-register their line taps and hand
/// the net's levels to newly routed lines. Empty on every bus without a net.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PadClaimLinks {
    pub(crate) owners: Vec<usize>,
    pub(crate) ports: Vec<usize>,
}

/// One clock-enable bit a peripheral's clock depends on, resolved to a concrete
/// controller index + register offset at bus-build time (the symbolic `reg`
/// name from the yaml is mapped via [`Peripheral::clock_gate_reg_offset`]).
#[derive(Debug, Clone, Copy)]
pub struct RccClockBit {
    /// Index of the clock-controller peripheral (RCC / PM / MCLK / CMU) on the bus.
    pub controller_idx: usize,
    /// Byte offset of the enable register within the controller peripheral.
    pub reg_offset: u64,
    /// Bit position within that register whose polarity selects clocked state.
    pub bit: u8,
    /// Whether a cleared bit means enabled (RA module-stop semantics).
    pub active_low: bool,
}

/// A peripheral's clock-gate: every bit in [`Self::requires`] must indicate an
/// enabled clock in the *live* controller register map for a CPU access to the
/// owning peripheral to take effect — modelling silicon clock-gating. Optional
/// `gclk_id` additionally requires the SAM GCLK channel to be enabled.
///
/// This is the ONE place the engine expresses "this model may only answer while
/// the clock controller says it is clocked", and [`SystemBus::is_peripheral_clocked`]
/// is the ONE place it is evaluated. A peripheral model must never grow its own
/// clock check: a bus-enable bit and a kernel-clock-source ready bit are both
/// just entries in this list, so a new gating reason is a config line, not a
/// second mechanism scattered into `peripherals/`.
#[derive(Debug, Clone, Default)]
pub struct ResolvedClockGate {
    /// The bits that must ALL be set. Never empty when the gate is `Some`.
    pub requires: Vec<RccClockBit>,
    /// Optional SAM GCLK channel ID; when set, that channel must also be enabled.
    pub gclk_id: Option<u8>,
    /// Bus index of the GCLK peripheral, resolved at config-build when
    /// [`Self::gclk_id`] is `Some`. `None` when no GCLK channel is required.
    pub gclk_idx: Option<usize>,
    /// Last observed reset hold from the controller
    /// ([`crate::Peripheral::clock_gate_reset_asserted`]), so an assertion
    /// is applied once, on its edge.
    pub reset_asserted: bool,
}

/// The `peripheral_tick_interval` recommended for a fully scheduler-driven
/// (walk-deleted) bus — see [`SystemBus::max_safe_tick_interval`]. Native
/// C3 OLED throughput keeps climbing through a few hundred (host drain tax
/// falls as `avg_batch` tracks the interval) and plateaus near 512–1k.
/// SSD1306 framebuffer stays byte-identical to interval 1 at this value (see
/// `oled_lab_framebuffer_is_byte_identical_at_recommended_interval`). Event
/// delivery is still exact via the scheduler deadline clamp; this interval
/// only reduces how often the host runs the empty walk-deleted tick.
pub const RECOMMENDED_TICK_INTERVAL: u32 = 1024;

pub struct PeripheralEntry {
    pub name: String,
    pub base: u64,
    pub size: u64,
    pub irq: Option<u32>,
    pub dev: Box<dyn Peripheral>,
    pub ticks_remaining: u64,
    /// Optional clock-gate (silicon clock-gating model). `None` (the common
    /// case) → the peripheral is never gated and accesses always pass through.
    /// `Some` → accesses are dropped (writes ignored, reads return 0) while ANY
    /// required bit is clear on the named controller (or the SAM GCLK channel
    /// is off), exactly like an unclocked peripheral on real silicon. Resolved
    /// from `PeripheralConfig::clock` in `from_config`.
    pub clock_gate: Option<ResolvedClockGate>,
}

/// Atomic register-alias operation (see [`SystemBus::atomic_alias_redirect`]).
/// Which alias index means which op is a per-family fact and lives with the
/// descriptor, in [`labwired_config::AtomicAliasFlavour`] — re-exported here
/// because the bus is where it is applied.
pub use labwired_config::{AtomicAliasFlavour, AtomicAliasOp};

// True while SystemBus::write_u32 is applying an RP2040 CLR-alias (+0x3000)
// as an absolute final value. Write-clear status registers (USB SIE_STATUS /
// BUFF_STATUS) use this to distinguish CLR-alias (pico-sdk hw_clear) from
// direct W1C (ArduinoCore-mbed USBPhyHw).
thread_local! {
    static CLR_ALIAS_WRITE: Cell<bool> = const { Cell::new(false) };
}

/// See [`CLR_ALIAS_WRITE`].
#[inline]
pub fn is_clr_alias_write() -> bool {
    CLR_ALIAS_WRITE.with(|c| c.get())
}

// True while `SystemBus::write_u32` is applying ANY atomic alias (SET / CLR /
// TGL) — the value reaching the peripheral is the computed FINAL image, not the
// mask firmware wrote. A peripheral whose register is not plain
// read-write needs this to tell "firmware stored V" from "an alias computed V".
//
// ⚠️ Deliberately NOT the same flag as `CLR_ALIAS_WRITE` above, which means
// specifically the RP2040 CLR alias and is what the RP2040 USB model keys off.
// Widening that one to cover SET would change how an RP2040 SET-alias write to
// a W1C status register is interpreted, which nothing has measured.
thread_local! {
    static ALIAS_ABSOLUTE_WRITE: Cell<bool> = const { Cell::new(false) };
}

/// See [`ALIAS_ABSOLUTE_WRITE`].
#[inline]
pub fn is_alias_absolute_write() -> bool {
    ALIAS_ABSOLUTE_WRITE.with(|c| c.get())
}

#[inline]
pub(crate) fn with_alias_absolute_write<R>(f: impl FnOnce() -> R) -> R {
    ALIAS_ABSOLUTE_WRITE.with(|c| {
        let prev = c.replace(true);
        let r = f();
        c.set(prev);
        r
    })
}

#[inline]
pub(crate) fn with_clr_alias_write<R>(f: impl FnOnce() -> R) -> R {
    CLR_ALIAS_WRITE.with(|c| {
        let prev = c.replace(true);
        let r = f();
        c.set(prev);
        r
    })
}

/// Ends a CPU batch on the instruction that could change another core: any
/// access to a device (not plain memory), or a store into a watched byte
/// range. Armed by the machine around a primary batch beside a deferred
/// secondary core ([`crate::Machine::secondary_defer`]); inert
/// otherwise. While armed, the store-spin coalescers refuse, so the batch
/// stops on the exact store.
#[derive(Default)]
pub struct BatchStop {
    armed: std::cell::Cell<bool>,
    hit: std::cell::Cell<bool>,
    watch: std::cell::RefCell<Vec<(u64, u64)>>,
}

impl BatchStop {
    pub(crate) fn arm(&self, watch: &[(u64, u64)]) {
        let mut w = self.watch.borrow_mut();
        w.clear();
        w.extend_from_slice(watch);
        self.hit.set(false);
        self.armed.set(true);
    }

    /// Disarm; true when the batch was stopped.
    pub(crate) fn disarm(&self) -> bool {
        self.armed.set(false);
        self.hit.replace(false)
    }

    #[inline]
    pub(crate) fn armed(&self) -> bool {
        self.armed.get()
    }

    #[inline]
    pub(crate) fn hit(&self) -> bool {
        self.hit.get()
    }

    #[inline]
    pub(crate) fn note_device_access(&self) {
        if self.armed.get() {
            self.hit.set(true);
        }
    }

    #[inline]
    /// Would a store of `len` bytes at `addr` hit the armed watch?
    pub(crate) fn would_hit(&self, addr: u64, len: u64) -> bool {
        self.armed.get()
            && self
                .watch
                .borrow()
                .iter()
                .any(|&(lo, hi)| addr < hi && addr + len > lo)
    }

    pub(crate) fn note_store(&self, addr: u64, len: u64) {
        if self.armed.get()
            && self
                .watch
                .borrow()
                .iter()
                .any(|&(lo, hi)| addr < hi && addr + len > lo)
        {
            self.hit.set(true);
        }
    }
}

/// One mirror window `[start, end)` whose bytes are the bytes at `target..`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemAlias {
    pub start: u64,
    pub end: u64,
    pub target: u64,
}

pub struct SystemBus {
    /// External supply routing is used at wiring and co-simulation boundaries,
    /// not by the CPU step path. Keep its growable maps outside the hot bus
    /// object so adding another cold routing map does not enlarge that object.
    pub(crate) supply_domains: Box<crate::peripherals::components::supply_domain::SupplyDomains>,
    pub flash: LinearMemory,
    /// Violation record + counts + mirrored PC/cycle for the policy gate.
    pub(crate) memory_policy: crate::bus::memory_policy::MemoryPolicyState,
    /// Scoped bypass for the CPU-write policy gate. Set by the generic DMA
    /// request path (`execute_dma_request`) and by device engines/host RTT
    /// transfers through [`crate::with_device_write_bypass`], which are
    /// hardware, not CPU. Loader writes bypass by construction (direct
    /// `LinearMemory`); debugger/session writes through the bus ARE gated.
    /// JIT lanes refuse to run while the RAM policy is non-default
    /// (`jit_gate_allows`), so they cannot bypass the gate.
    /// See [`SystemBus::with_memory_policy_bypass`].
    pub(crate) memory_policy_bypass: bool,
    /// Software debug watch ranges (GDB watchpoints) checked by the memory
    /// accessors. Empty on every bus with no debugger — one `is_empty` branch.
    pub(crate) debug_watches: Vec<crate::bus::debug_watch::DebugWatch>,
    /// Address of the first watched access since the last
    /// [`SystemBus::take_debug_watch_hit`]. `Cell` because loads run on `&self`.
    pub(crate) debug_watch_hit: Cell<Option<u64>>,
    /// While true the accessors skip watch tracking: the watches are DWT-style
    /// comparators for CPU accesses, so host, debugger and DMA transfers must
    /// not fire them. `Cell` because debugger memory reads run on `&self`.
    pub(crate) debug_watch_host_bypass: Cell<bool>,
    pub ram: LinearMemory,
    /// Extra CPU-visible RAM/ROM windows beyond `flash`/`ram` (e.g. ESP32 IRAM
    /// `0x4037C000` and flash-DROM `0x3C000000`), from the chip's
    /// `memory_regions`. Checked after `ram`/`flash`, before peripherals.
    pub extra_mem: Vec<LinearMemory>,
    pub peripherals: Vec<PeripheralEntry>,
    /// The lab's shared nRF air, also visible from members without a radio.
    pub(crate) lab_nrf_air: Option<crate::peripherals::nrf52::radio::VirtualAirBus>,
    /// Debugger-only register schemas for NATIVE peripherals, keyed by
    /// peripheral name. Populated from a chip YAML's optional
    /// `config.debug_schema` path.
    ///
    /// Native peripherals model behaviour in hand-written Rust and advertise no
    /// `describe_registers()`, so they inspect as `registers: []` — which reads
    /// in a debugger as "this peripheral has no registers" when the truth is
    /// "nobody told the debugger their names". On nRF52840 that was all 52.
    ///
    /// This is a side map rather than a `PeripheralEntry` field on purpose: it
    /// is debugger metadata, not part of a peripheral's identity on the bus, and
    /// keeping it out of the entry keeps it structurally impossible for it to
    /// influence dispatch.
    ///
    /// It confers NO fidelity. Nothing here changes what the bus does, and the
    /// `register_coverage` gate measures live bus behaviour, not schema.
    /// See [`crate::inspect::inspect_with_schema`].
    /// Keys iterate in lexical String order. Duplicate input names retain the
    /// existing last-inserted value. This concrete ordered map type replaces
    /// HashMap; explicit downstream HashMap assignments must migrate.
    pub debug_schemas: std::collections::BTreeMap<String, Vec<crate::inspect::RegisterSchema>>,
    pub nvic: Option<Arc<NvicState>>,
    pub observers: Vec<Arc<dyn crate::SimulationObserver>>,
    pub config: crate::SimulationConfig,
    /// The clock this system's core runs at, in Hz: the manifest's `cpu_hz:`
    /// when it declares one, otherwise the chip descriptor's.
    ///
    /// Every device that times its own waveform reads it from here. Before
    /// this field the number was a literal at each attach site — `80_000_000`
    /// in the declarative-device arms, `160_000_000` in the WS2812 kit — and a
    /// board's declared clock reached none of them.
    ///
    /// `0` when neither the manifest nor the chip declares one; each attach
    /// site keeps its former literal as the fallback for that case, so a chip
    /// YAML predating [`labwired_config::ChipDescriptor::cpu_hz`] behaves
    /// exactly as it did.
    pub cpu_hz: u64,
    /// RISC-V core profile this bus's chip runs, resolved once at config-build
    /// from the chip descriptor (name + `core:`, see
    /// [`crate::cpu::RiscVCoreProfile::for_chip`]) and read by
    /// [`crate::system::riscv::configure_riscv`]. Every RISC-V caller — CLI,
    /// browser, debugger, tests — therefore gets the chip's own profile
    /// instead of a hardcoded one.
    pub riscv_profile: crate::cpu::RiscVCoreProfile,
    /// Memory-mapped CLINT of the chip's RV32 core complex, resolved at
    /// config-build ([`crate::cpu::riscv::Rv32Clint::for_chip`]) and attached
    /// by [`crate::system::riscv::configure_riscv`]. `None` keeps the core's
    /// internal, unmapped timer.
    pub riscv_clint: Option<crate::cpu::riscv::Rv32Clint>,
    /// PLIC geometry of an RV32 chip whose core complex carries one.
    pub riscv_plic: Option<crate::cpu::riscv64_plic::PlicParams>,
    /// True when the chip's RV32 core complex carries a WCH QingKe V2 PFIC
    /// ([`crate::cpu::qingke_pfic::QingKePfic::for_chip`]).
    pub riscv_pfic: bool,
    /// Stable allocation-unique identity for native instruction translators
    /// that execute directly against this bus without an ARMv7 fabric.
    pub(crate) native_code_identity: u64,
    /// Enable Cortex-M peripheral/SRAM bit-band alias translation.
    /// False for architectures (e.g. RISC-V) whose memory maps collide with
    /// the bit-band alias ranges 0x42000000–0x44000000 / 0x22000000–0x24000000.
    pub bit_band_enabled: bool,
    /// The chip's core is ARMv6-M (Cortex-M0/M0+/M1): the SCB has no
    /// CFSR/HFSR/MMFAR/BFAR and SHCSR holds only SVCALLPENDED, so every fault
    /// is a HardFault. `configure_cortex_m` hands this to the SCB fault state.
    pub armv6m: bool,
    /// The chip's core is ARMv8-M Baseline (Cortex-M23), where AIRCR.PRIGROUP
    /// is reserved and all implemented priority bits are group priority.
    pub armv8m_baseline: bool,
    /// Offset (bytes) from the flash base to the application vector table when
    /// a second-stage bootloader precedes it (RP2040 boot2 = `0x100`). `0`
    /// means the vector table sits at the flash base. Carried from the chip
    /// descriptor so `Machine::load_firmware` can relocate the reset vector
    /// past the stage-2 blob. See `ChipDescriptor::reset_vector_offset`.
    pub reset_vector_offset: u64,
    /// Physical SPI NOR capacity for C6 fast boot, independent of the ELF window.
    pub(crate) c6_flash_size: Option<u32>,
    /// Whether address `0x0` mirrors the flash image (the STM32-style boot
    /// alias). `true` for every chip that does not say otherwise. A chip whose
    /// low addresses are their own memory (i.MX RT: ITCM at `0x0`) sets
    /// `flash_boot_alias: false` in its descriptor; with the alias on, stores
    /// into that memory would land in flash instead. See
    /// `ChipDescriptor::flash_boot_alias`.
    pub flash_boot_alias: bool,
    /// RP2350 double-precision coprocessor state (p4/p5), present only when
    /// the chip descriptor lists `coprocessors: [rp2350_dcp]`. Held here, not
    /// in `CortexM`, so a core without one carries nothing extra on its step
    /// path; the core reaches it through `Bus::rp2350_dcp_mut` only from the
    /// cold coprocessor-instruction path.
    pub rp2350_dcp: Option<Box<crate::cpu::cortex_m::rp2350_dcp::Rp2350Dcp>>,
    /// The chip lists `coprocessors: [rp2350_gpioc]`: p0 instructions run as
    /// SIO GPIO accesses (see `cpu::cortex_m::rp2350_gpioc`).
    pub rp2350_gpioc: bool,
    /// Which family's atomic register aliases this chip implements (see
    /// `ChipDescriptor::atomic_register_aliases`). When enabled, word accesses
    /// in the peripheral window whose address has bits [13:12] set decode as a
    /// read-modify-write on the aligned base register; the flavour decides
    /// which of the three aliases is SET, which CLR and which XOR/TGL.
    pub atomic_register_aliases: AtomicAliasFlavour,
    /// Non-secure peripheral alias offset from `ChipDescriptor::ns_alias_offset`
    /// (`None` on every chip that does not opt in). When `Some`, an MMIO access
    /// that [`Self::find_peripheral_index`] would miss is retried at
    /// `addr + offset`; the translated address is what both the range lookup
    /// and the `addr - base` offset math use. See [`Self::resolve_ns_alias`].
    pub ns_alias_offset: Option<u64>,
    /// Same-backing address mirrors from `NamedMemoryRange::alias_of` (empty on
    /// every chip that declares none). Every accessor first rewrites an
    /// address inside a mirror onto its target. See [`Self::resolve_mem_alias`].
    pub mem_aliases: Vec<MemAlias>,
    /// Plan 3: per-core bitmask of pending cpu IRQ slots (32 bits each;
    /// index 0 = PRO_CPU, 1 = APP_CPU). Aggregated by
    /// `tick_peripherals_with_costs` from peripheral `explicit_irqs` source
    /// IDs routed through the registered interrupt matrix's per-core map
    /// tables. Cleared per slot via `clear_cpu_irq_pending`.
    pub pending_cpu_irqs: [u32; 2],
    /// Bus-level thunk table for addresses outside any `RomThunkBank`.
    /// Used to intercept calls to firmware functions resident in flash
    /// (e.g. ESP-IDF's `multi_heap_register` at 0x40194954) so we can
    /// substitute a sim-side Rust implementation. To install: write
    /// BREAK 1,14 bytes (`ROM_THUNK_BREAK_BYTES`) at `pc` in flash AND
    /// `bus.flash_thunks.insert(pc, thunk)`. The CPU's BREAK 1,14
    /// dispatcher (xtensa_lx7.rs) calls `bus.get_rom_thunk(pc)` which
    /// checks both this table and any `RomThunkBank` peripherals.
    pub flash_thunks: std::collections::HashMap<
        u32,
        crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkFn,
    >,
    peripheral_ranges: Vec<PeripheralRange>,
    legacy_tick_indices: Vec<usize>,
    bus_tick_indices: Vec<usize>,
    /// Indices of peripherals with `uses_scheduler() == true`. Filled in
    /// `rebuild_peripheral_ranges` so IRQ-level re-derivation on MMIO write
    /// can poll only those models (not the full bus).
    scheduler_driver_indices: Vec<usize>,
    /// Indices of interrupt concentrators that consume peripheral IRQ levels.
    /// Filled in `rebuild_peripheral_ranges` so ordinary IRQ delivery does not
    /// scan every peripheral on the execution path.
    irq_input_receiver_indices: Vec<usize>,
    /// Indices of peripherals that drive internal EXTI lines
    /// ([`crate::Peripheral::drives_exti_lines`]). Empty on most chips, which
    /// keeps the per-write delivery check to one length test.
    exti_line_driver_indices: Vec<usize>,
    /// Retained scratch for `poll_scheduler_matrix_sources`: each scheduler-driven
    /// peripheral fills this buffer via `Peripheral::matrix_irq_sources_into`
    /// instead of returning a freshly-allocated `Vec` per poll. Cleared before
    /// each peripheral, reused across the whole poll and across batches — the
    /// per-batch IRQ-level re-derivation no longer allocates.
    matrix_source_scratch: Vec<u32>,
    peripheral_hint: Cell<Option<usize>>,
    /// Last **winning** peripheral window from [`find_peripheral_index`]:
    /// `(range_ord, start, end, peri_index)` where `range_ord` is the index
    /// into `peripheral_ranges`. Same-window sequential accesses are O(1) when
    /// the next sorted range starts past `addr` (no narrower window can win).
    /// Cleared on range rebuild. Fidelity: greatest-start-wins, history-independent
    /// (see `overlapping_windows_route_history_independently`).
    last_route: Cell<Option<(usize, u64, u64, usize)>>,
    /// The route `last_route` displaced: a second-chance entry, so two
    /// alternating peripherals do not evict each other on every access.
    /// Validated exactly like `last_route` and cleared with it.
    prev_route: Cell<Option<(usize, u64, u64, usize)>>,
    /// Negative route cache: a `[start, end)` address gap proven to contain
    /// NO peripheral window. Instruction fetch (XIP/flash) and plain RAM
    /// traffic miss the peripheral map on every access; without this they
    /// re-scan `peripheral_ranges` each time and cache nothing (the miss path
    /// clears `last_route`). Same staleness contract as `last_route`: cleared
    /// on range rebuild.
    last_gap: Cell<Option<(u64, u64)>>,
    /// Negative cache for the linear `extra_mem` probe: a `[start, end)`
    /// address gap proven to contain NO `extra_mem` window, paired with the
    /// `extra_mem.len()` it was derived from.
    ///
    /// Every accessor walks `extra_mem` in registration order and takes the
    /// first window covering the access. A chip with several CPU-visible
    /// windows — the ESP32-C3 declares five (iram, drom, rtc_fast, rom,
    /// rom_data) — pays a bounds test per window on every access that lands
    /// somewhere else, and instruction fetch out of `flash` (0x4200_0000)
    /// lands somewhere else on EVERY instruction: ~85 Ir per instruction of
    /// inlined bounds maths and slice iteration inside `read_u32`
    /// (docs/performance/2026-09-17-bus-scheduler-pass.md).
    ///
    /// The gap is derived exactly as `last_gap` is: after a probe misses, the
    /// floor is the greatest END among windows starting at or below the
    /// address, the ceiling the least BASE among those starting above it, so
    /// no window covers any byte in between — an access wholly inside the gap
    /// MUST miss. That is what makes the skip byte-identical rather than a
    /// heuristic. The stored length invalidates the cache if a window is added
    /// afterwards (`boot::esp32c3_rom` pushes two before the run starts).
    extra_mem_gap: Cell<Option<(u64, u64, usize)>>,
    /// Cached index of the classic-ESP32 DPORT peripheral, if one is
    /// registered (`None` otherwise — the common case, incl. every ESP32-S3
    /// bus). Recomputed in `rebuild_peripheral_ranges` on each peripheral
    /// add/refresh, same staleness contract as `peripheral_ranges`. Lets
    /// `dport_cross_core_pending` — called on the per-step interrupt path —
    /// skip an O(peripherals) scan that would otherwise return 0 every step
    /// on buses with no DPORT.
    dport_idx: Option<usize>,
    /// Cached indices for the two pad-bracket hooks that run at the MMIO
    /// write choke: the C3 IO_MUX / GPIO pair and the RP2040 IO_BANK0 / SIO
    /// pair. Same staleness contract as [`Self::dport_idx`] — recomputed in
    /// `rebuild_peripheral_ranges`.
    ///
    /// `begin_esp32c3_io_mux_write` and `begin_rp2040_io_bank0_write` are
    /// called on EVERY peripheral write, and each began by downcasting the
    /// written peripheral to ask "are you the one I bracket?". On a classic
    /// ESP32 profile at 10M steps the two answered "no" every time, for 88M of
    /// 4.12G Ir. The question is now a `usize` compare, and the partner lookup
    /// (`gpio_idx` / `sio_idx`) that followed a hit stops being an
    /// O(peripherals) downcast scan per write on the boards that DO have one.
    esp32c3_io_mux_idx: Option<usize>,
    esp32c3_gpio_idx: Option<usize>,
    rp2040_io_bank0_idx: Option<usize>,
    rp2040_sio_idx: Option<usize>,
    /// Pin ports whose pulls live in another block (Kinetis PORTx, RA PFS,
    /// i.MX RT IOMUXC; [`crate::pins::PadControl`]), resolved by name in
    /// `rebuild_peripheral_ranges`. A write to a linked block is bracketed
    /// like the C3 IO_MUX one, and the port takes the decoded pulls. Empty
    /// on every other bus.
    pad_control_links: Vec<PadControlLink>,
    /// The ESP32 / ESP32-S3 RTC_IO block and the GPIO port that took its
    /// pads ([`Peripheral::attach_rtc_io_pads`](crate::Peripheral::attach_rtc_io_pads)),
    /// resolved in `rebuild_peripheral_ranges`. A write to the block is
    /// bracketed with the port's push capture. `None` on every other bus.
    pub(crate) rtc_io_link: Option<RtcIoLink>,
    /// See [`PadClaimLinks`].
    pub(crate) pad_claim_links: PadClaimLinks,
    /// Per bus index: the [`PortId`](crate::pins::PortId) of a pin port,
    /// assigned when the port is attached (`rebuild_peripheral_ranges`). Edge
    /// sinks are addressed by it; `None` for everything else.
    pub(crate) pin_port_ids: Vec<Option<crate::pins::PortId>>,
    /// The claims of every externally-driven part on a pad, for the pads where
    /// more than one part can drive. See [`crate::pins::SharedPads`].
    pub(crate) shared_pads: crate::pins::SharedPads,
    /// Cached index of the "rcc" peripheral, if one is registered. Recomputed in
    /// `rebuild_peripheral_ranges` (same staleness contract as `dport_idx`). Lets
    /// the clock-gate check on the hot read/write path resolve the RCC peripheral
    /// in O(1) instead of scanning by name. `None` on buses with no RCC (e.g.
    /// most non-STM32 chips), in which case no peripheral is ever gated.
    rcc_idx: Option<usize>,
    /// Measurement-only escape hatch: when `true`, [`is_peripheral_clocked`]
    /// short-circuits to `true` so RCC clock-gating never suppresses an access.
    /// Off by default (the runtime always gates); only diagnostic tooling such
    /// as the SVD register-coverage probe flips it on via
    /// [`set_clock_gating_bypass`].
    clock_gating_bypass: bool,
    /// `missing_clock` fault injection: peripheral indices forced unclocked,
    /// mapped to a count of accesses suppressed because of the fault (the
    /// runtime fired-observation). Empty in the common case.
    fault_unclocked: std::collections::HashMap<usize, std::sync::atomic::AtomicU64>,
    /// Last-known IN value of GPIO ports 0 and 1, used by the per-tick
    /// edge-detection pass that drives GPIOTE EVENTS_IN.
    ///
    /// `None` until the first edge-detection pass, which ADOPTS the live IN
    /// registers as the baseline and reports no changes. An edge is a
    /// transition, and before the first observation there is nothing to have
    /// transitioned from: a level the outside world already holds — a
    /// `board_io` button settling its released level at attach, a sensor
    /// driving a status line before the first cycle — was never a press. A
    /// `[0; 2]` seed made every such pin present itself as a rising edge on the
    /// very first tick, which both latched a GPIOTE EVENTS_IN nothing caused
    /// and, through the per-edge scheduler harvest, perturbed unrelated
    /// scheduler-driven models. `Option` rather than a companion flag so a
    /// construction site cannot silently spell "not yet sampled" as "sampled
    /// zero".
    last_gpio_in: Option<[u32; 4]>,
    /// Cached bus indices of GPIO ports 0..3, resolved on the first
    /// edge-detection pass and never again.
    ///
    /// That pass runs on every boundary tick and used to resolve them by name
    /// each time: eight `find_peripheral_index_by_name` calls, each a linear
    /// scan of the whole peripheral list with a string compare per entry, to
    /// arrive at the same four answers. On nrf52840 (49 peripherals) that is up
    /// to 392 string compares per tick, and it was measurable on every chip
    /// including the ones that have no port under any of those names.
    ///
    /// Same fixed-set assumption the `Machine` index caches make (`scb_index`,
    /// `nvmc_index`): nothing removes or reorders `peripherals` after the bus is
    /// assembled, and appends never move an existing index. Resolved lazily
    /// rather than at construction because the assembly path clears and refills
    /// `peripherals`; the first tick is strictly after that.
    gpio_port_idx: Option<[Option<usize>; 4]>,
    /// Phase 2B.2 (issue #192): the current CPU cycle count, mirrored from
    /// `Machine::total_cycles` once per step. Read by the MMIO write path to
    /// lazily sync scheduler-driven peripherals (`uses_scheduler() == true`)
    /// to "now" before a register write observes their state. Only consulted
    /// under the `event-scheduler` feature; harmlessly 0 otherwise.
    ///
    /// Prefer [`Self::set_current_cycle`] over assigning this field directly:
    /// the setter also publishes the value into [`Self::cycle_clock`], the
    /// shared clock `&self` peripheral reads sync against.
    pub current_cycle: u64,
    /// Walk-free plan Part 1: the shared cycle clock (`Arc<AtomicU64>`)
    /// published in lock-step with `current_cycle` (via
    /// [`Self::set_current_cycle`]) and handed to every peripheral at
    /// [`Self::add_peripheral`] time via `Peripheral::attach_cycle_clock`.
    /// Lets a `&self` MMIO read lazily sync `Cell`-held counter state to the
    /// batch-start cycle — the read-side complement of the write-path
    /// `sync_to`, with the identical "< one tick interval" freshness bound.
    pub cycle_clock: crate::CycleClock,
    /// Phase 2B.3a (issue #192): write-context schedule requests buffered
    /// during MMIO writes. A scheduler-driven peripheral can't reach the
    /// scheduler from `write`, so after the write the bus collects its
    /// `take_scheduled_events()` here as `(peripheral_idx, deadline_cycle,
    /// token)` — an ABSOLUTE CPU-cycle deadline, converted from the
    /// peripheral's relative delay at collect time (see
    /// `collect_scheduled_events`); `Machine::drain_scheduler_events` enqueues
    /// (clamped to its `now`) and clears them. Only populated under the
    /// `event-scheduler` feature.
    pub pending_schedule: Vec<(usize, u64, u32)>,
    /// Batch-local count of [`MmioAccessClass::FreerunningTimerPoll`] accesses.
    /// Classification is **peripheral-owned** (CPU-agnostic bus); see
    /// [`Peripheral::mmio_access_class`].
    freerunning_timer_poll_mmio: std::cell::Cell<u32>,
    /// Consecutive timer-only MMIO count across hosted Cortex-M windows.
    /// A same-batch pair still coalesces immediately; split reads wait until
    /// four timer-only accesses (more than one `time_us_64`) so a one-shot
    /// timestamp cannot skip. See [`Self::take_timer_poll_coalesce_eligible`].
    timer_poll_carry: std::cell::Cell<u32>,
    /// Sites (opaque CPU positions, most recent last) at which a split
    /// timer-only access was seen since the last side-effecting MMIO. A
    /// polling loop comes back to a site; straight-line code does not. See
    /// [`Self::take_timer_poll_coalesce_eligible`].
    timer_poll_sites: std::cell::Cell<[Option<u64>; 8]>,
    /// Batch-local count of [`MmioAccessClass::SideEffecting`] accesses.
    /// Any non-zero value disqualifies timer-poll coalesce for that batch.
    side_effecting_mmio: std::cell::Cell<u32>,
    /// See [`BatchStop`].
    pub(crate) batch_stop: BatchStop,
    /// Run-lifetime successful RAM / flash / extra_mem reads (any width).
    /// Always-on, cheap; not MMIO (see [`Self::peripheral_accesses`]).
    memory_reads: std::cell::Cell<u64>,
    /// Run-lifetime successful RAM / flash / extra_mem writes (any width).
    memory_writes: std::cell::Cell<u64>,
    /// Run-lifetime peripheral MMIO accesses (read or write), counted at
    /// [`Self::note_mmio_activity`]. Never double-counts memory.
    peripheral_accesses: std::cell::Cell<u64>,
    /// The run of back-to-back MMIO accesses to ONE peripheral register that
    /// the firmware is in now: `(peripheral index, offset, accesses, cycle of
    /// the latest)`. Free-running timer polls do not break or extend it, so a
    /// status-flag wait with a tick-based timeout still reads as one streak.
    /// See [`Self::mmio_poll_streak`].
    poll_streak: std::cell::Cell<(u32, u32, u64, u64)>,
    /// Phase 2B.3c (issue #192): when true, `tick_peripherals_phase1` skips the
    /// entire per-cycle peripheral walk — the actual ~2.4x win. Set ONLY for a
    /// config whose every peripheral is migrated (`uses_scheduler`) or inert
    /// (no real `tick()` work), e.g. ESP32-classic via `configure_xtensa_esp32`.
    /// Read only under the `event-scheduler` feature; flag-off the walk always
    /// runs, so the shipped build is unchanged.
    pub legacy_walk_disabled: bool,
    /// `walk_deleted: false` from the system manifest is a hard opt-out from
    /// automatic walk deletion, retained across dynamic activity changes.
    pub(crate) legacy_walk_pinned_on: bool,
    /// Optional system-manifest fidelity bound, enforced by Machine::advance.
    pub(crate) max_peripheral_tick_interval: Option<std::num::NonZeroU32>,
    /// Peripherals eligible for the legacy index at range rebuild, including
    /// scheduler fallbacks when the feature is off. Indexed by slot to reject
    /// unrelated MMIO writes before calling activity predicates.
    legacy_tick_candidate_mask: Vec<bool>,
    /// Dynamic legacy-tick observers whose activity can change after a write
    /// to a different peripheral's MMIO window.
    legacy_tick_peer_write_indices: Vec<usize>,
    /// Differential audit of the walk-free ESP32-S3 interrupt path, installed
    /// only by [`Self::install_esp32s3_irq_audit`]. `None` in every production
    /// build and every other test, where the cost is one null check per
    /// walk-free boundary. See [`Esp32s3IrqAudit`].
    #[doc(hidden)]
    pub esp32s3_irq_audit: Option<Box<Esp32s3IrqAudit>>,
    /// Saved configured waveform grid during coalesced tick accounting.
    pub(crate) resident_tick_interval_override: Option<u64>,
    /// Tick-driven GPIO-stimulus devices that live directly on the bus and
    /// drive input-register pins the MCU samples — the DHT22 one-wire sensor,
    /// the incremental rotary encoder, and the 4×4 matrix keypad. Each is a
    /// [`BusResidentDevice`]; a single per-tick pass ([`service_gpio_devices`])
    /// drives them all in registration order, touching the bus only on a
    /// transition. Finite waveforms use the same list and independent deadline
    /// service. Empty by default → zero cost.
    ///
    /// [`service_gpio_devices`]: Self::service_gpio_devices
    pub gpio_devices: Vec<Box<dyn BusResidentDevice>>,
    /// True while a bus pass holds `gpio_devices` via `std::mem::take`, so
    /// nested physical-pad updates defer until the Vec is restored.
    pub(crate) gpio_devices_borrowed: bool,
    /// Set when a physical pad changed while `gpio_devices` was borrowed.
    pub(crate) physical_pad_watchers_dirty: bool,
    /// **Tier-2 device output pins**: `outputs:` roles of declarative I²C / SPI
    /// parts, resolved to `(input-register address, bit)` at attach.
    ///
    /// An I²C slave lives inside its CONTROLLER and can reach no GPIO, so it
    /// cannot drive its own INT line. It queues `(role, level)` instead
    /// ([`I2cDevice::take_pin_drives`](crate::peripherals::i2c::I2cDevice::take_pin_drives)),
    /// the per-tick pass [`service_device_pin_drives`] collects the queues
    /// through the controllers, and this map says which pad each role is. No
    /// engine type crosses into a device model and the narrow
    /// [`DevicePins`] port is untouched — `tests/bus_resident_device_port.rs`
    /// is what keeps that true.
    ///
    /// Empty by default → the pass early-outs and costs nothing.
    ///
    /// [`service_device_pin_drives`]: Self::service_device_pin_drives
    pub(crate) device_pin_pads: Vec<DevicePinPad>,
    /// Direct external-device output links. These are used when one off-chip
    /// part drives another without traversing an MCU pad (for example PCF8574
    /// P0 -> TB6612 AIN1). Empty by default; serviced by the same queued-output
    /// pass as [`device_pin_pads`](Self::device_pin_pads).
    pub(crate) device_output_observers: Vec<DeviceOutputObserverBinding>,
    /// Explicitly opted-in pulled-up device-output nets.
    pub(crate) device_open_drain_nets: open_drain::OpenDrainNets,
    /// Off-chip models the bus holds ONLY so something can read them back — the
    /// WS2812 strip, the hobby servo, the STEP/DIR and unipolar steppers, the
    /// H-bridge channel, the parallel ILI9341 panel. Each is driven by a GPIO
    /// (or LEDC duty) observer holding its own `Arc` clone; the bus never ticks,
    /// routes or reads one. Six typed `Vec<Arc<Concrete>>` fields used to sit
    /// here, one per part, and the bus therefore had to be edited to add a part
    /// that it does nothing with. See [`ObservedDevice`]. Empty by default →
    /// zero cost.
    pub observed: Vec<std::sync::Arc<dyn ObservedDevice>>,
    /// Deterministic typed motor plants, resolved from the system manifest.
    motors: Vec<motors::MotorRuntime>,
    /// Live native numeric observations. Allocated only when a producer exists;
    /// separate from both historical motor series and the co-sim trace cursor.
    live_numeric: Option<Box<crate::live_numeric::LiveNumericCapture>>,
    /// Last simulator-cycle boundary applied to `motors`.
    motor_cycle_anchor: u64,
    /// Cycle of the next controller-driven servo sample; `u64::MAX` = none.
    servo_sample_due: u64,
    /// Last accepted complete external shaft/input frame, or unprimed.
    external_mechanical_frontier: Option<u64>,
    external_mechanical_inputs: Vec<(String, String)>,
    /// Circuit-coupled INA219 breakouts: shunt current / bus voltage samples
    /// from the analog island, averaged over the conversion window before
    /// latching into SimInput. Empty when no `board.ina219.*` route binds.
    ina219_senses: Vec<ina219_circuit::Ina219CircuitSense>,
    /// Analog stimulus sources (potentiometer, NTC thermistor). Unlike a bus
    /// slave these do not sit on I2C/SPI/UART - they drive one ADC channel's
    /// injected millivolt level. They are held here so the generic stimulus
    /// walk ([`Self::for_each_sim_input`]) can reach them: previously the kit
    /// computed a level at attach and dropped the model, which made these
    /// parts un-drivable at runtime. Empty by default -> zero cost.
    pub analog_inputs: Vec<sim_inputs::AnalogInputSource>,
    /// Analog multiplexers (the `analog_mux` primitive, e.g. 74HC4051) between analog sources and an ADC
    /// channel. Re-routed inside the MMIO write path of the GPIO peripherals
    /// that host their select pads (see `bus/analog_mux.rs`). Empty by
    /// default -> zero cost.
    pub analog_muxes: Vec<crate::peripherals::components::declarative_analog_mux::AnalogMux>,
    /// STM32 SPI controllers whose devices name a GPIO `cs_pin`. A write to a
    /// port owning one of those pins delivers the CS edges (see
    /// `bus/spi_cs.rs`). Empty by default -> zero cost.
    pub(crate) spi_cs_watches: Vec<spi_cs::SpiCsWatch>,
    /// Reusable CAN diagnostic clients declared as external devices. They
    /// inject configured CAN frames into a named FDCAN peripheral once it is
    /// running, so ECU examples can be driven by a virtual off-board tester
    /// instead of self-loopback firmware.
    pub can_diagnostic_testers: Vec<CanDiagnosticTester>,
    /// Stateful ISO-TP/UDS testers declared as external devices. Each is a real
    /// second CAN node driving a multi-frame SecurityAccess exchange against a
    /// named CAN peripheral (bxCAN or FDCAN) running in normal mode. Empty by
    /// default → zero per-tick cost.
    pub can_uds_testers: Vec<CanUdsTester>,
    /// Deterministic CAN log replay nodes (candump-sourced). Each delivers
    /// pre-parsed frames into a named bxCAN/FDCAN peripheral at scheduled
    /// tick offsets. Empty by default → zero per-tick cost.
    pub can_log_players: Vec<CanLogPlayer>,
    /// CAN bridges: the boundary between a CAN controller and traffic from
    /// outside the simulation, with explicit pause behaviour, record/replay
    /// and CAN-path faults. See [`crate::network::can_bridge`]. Empty by
    /// default → zero per-tick cost.
    pub can_bridges: Vec<crate::network::can_bridge::CanBridge>,
    /// Chip-specific interrupt-fabric state (ESP32-C3 RISC-V matrix, ESP32-S3
    /// Xtensa matrix), behind ONE field instead of the eleven loose ones this
    /// shared bus used to carry — three of them `pub`, two named for a chip.
    ///
    /// The fabrics keep their chip names and their separate state: a C3 routes
    /// into a RISC-V line mask, an S3 into a per-core CPU-slot bitmap plus an
    /// INTR_STATUS mirror, and that difference is silicon, not an abstraction
    /// leak. What moved is WHERE it lives. See [`interrupt_fabric`].
    pub irq_fabric: InterruptFabric,
    /// Index of the ESP32-C3 `SENSITIVE` peripheral (0x600C_1000), which owns
    /// the permission-control (PMS) register file. `None` on every other bus.
    esp32c3_sensitive_idx: Option<usize>,
    /// ESP32-C3 permission-control unit. A *derived cache* of the `SENSITIVE`
    /// register file (rebuilt by `sync_esp32c3_pms_write` on every write into
    /// the PMS register span) plus the latched violation status. `None` unless
    /// the bus carries a C3 `SENSITIVE` block.
    esp32c3_pms: Option<Box<crate::peripherals::esp32c3::pms::Esp32C3Pms>>,
    /// Measurement hook (never set by the runtime): while true, the C3 PMS
    /// accepts every register write, including ones a lock bit or a
    /// hardware-owned status register would otherwise reject. See
    /// [`SystemBus::set_pms_write_bypass`].
    pms_write_bypass: bool,
    /// Hot-path gate: `true` only while the PMS could actually block something
    /// (some area narrowed AND its monitor enabled). Every store and every
    /// instruction-fetch window refill reads this one bool, so firmware that
    /// never enables memory protection pays a single predictable branch and
    /// behaves byte-identically to before the PMS model existed.
    esp32c3_pms_armed: bool,
    /// True when a FLASH peripheral on this bus models hardware operations.
    /// Cached so Cortex-M batches install their per-instruction pending-op watch
    /// only on H5/H7 buses; all other boards pay one predictable false branch.
    flash_models_ops: bool,
    /// Cached in `rebuild_peripheral_ranges`: true when a Nordic `gpio0`/`gpio1`
    /// port is present, so the per-cycle tick runs the GPIO-edge/GPIOTE service
    /// pass. Lets `tick_peripherals_fully` decide in O(1) whether the walk-free
    /// per-cycle tick has any work at all (see `per_cycle_tick_is_trivial`)
    /// instead of scanning peripherals by name every cycle.
    gpio_edge_observers: bool,
    /// Set by `wire_stm32_timer_capture_pads` when at least one GPIO pad can
    /// feed a timer input, so the post-write hook drains timer-input edges
    /// only on buses that have any. One predictable false branch elsewhere.
    pub(crate) timer_capture_wired: bool,
    /// Set when a world `gpio_net` puts a pad on a net (`join_net_pads`):
    /// from then on the post-write and external-input hooks hand outside pad
    /// levels to the peripheral lines they are routed to. False elsewhere.
    pub(crate) wire_inputs_live: bool,
    /// Set while the logic analyzer watches at least one pad
    /// ([`crate::Machine::logic_watch`]). A pad-claim write must then be
    /// bracketed even without a `gpio_net`, or a port never re-registers a
    /// watched pad with the peripheral line that just claimed it.
    pub(crate) pad_watch_live: bool,
    /// Test/diagnostic override: force conservative resident execution
    /// even under the `event-scheduler` feature. Deadline semantics remain
    /// identical; only CPU batching changes for differential tests.
    pub resident_scheduling_disabled: bool,
    /// Index of the FLASH register peripheral whose opt-in H5 program-error
    /// fidelity gate is enabled, if any. Cached in `rebuild_peripheral_ranges`
    /// (same staleness contract as `rcc_idx`). `None` on every bus where the
    /// gate is off — the common case — so the flash-region write path stays
    /// byte-identical to prior behaviour. When `Some(idx)`, a program (a write
    /// into the flash region) is validated against H5 silicon programming rules
    /// before committing, and `peripherals[idx]` (the `Flash`) records the
    /// resulting NSSR error flags.
    flash_error_flags_idx: Option<usize>,
    /// Index of the FLASH register peripheral whose opt-in U5 program gate is
    /// enabled, if any. Cached in `rebuild_peripheral_ranges` (same staleness
    /// contract as `flash_error_flags_idx`). Separate from the H5 index because
    /// the two machines differ (word-granular quad-word vs byte write buffer)
    /// and neither chip can host both. `None` ⇒ the flash-region store path is
    /// unchanged for every non-U5 bus.
    u5_program_gate_idx: Option<usize>,
    /// Index of an nRF52 NVMC peripheral, if this chip has one. Cached in
    /// `rebuild_peripheral_ranges` (same contract as `flash_error_flags_idx`).
    /// When `Some(idx)`, the flash-region write path consults it on every
    /// store: dropped unless CONFIG.Wen is set, committed as `existing & new`
    /// (bits only flip 1→0) when it is. `None` on every non-nRF52 bus, so
    /// that path is unchanged everywhere else.
    nrf52_nvmc_idx: Option<usize>,
    /// Index of the peripheral that owns CPU stores into the flash region
    /// ([`crate::Peripheral::owns_flash_stores`]), if any. Cached in
    /// `rebuild_peripheral_ranges`. `None` on every bus without such a
    /// controller, so the flash-region store path costs one test.
    flash_store_owner_idx: Option<usize>,
    /// Index of the opt-in SAMD51 manual-storage controller, if any. Cached in
    /// `rebuild_peripheral_ranges` and used by the instruction-boundary commit
    /// and the pending-op watch. `None` on every default board.
    samd51_nvmctrl_idx: Option<usize>,
    /// Universal bus-transaction trace (logic analyzer): a shared, ring-
    /// buffered log that `I2c`/`Spi` peripherals record into once wrapped via
    /// `set_bus_trace` + `attach` (see `crate::bus::bus_trace`). Always
    /// present (never `None`) — empty until at least one peripheral is wired
    /// to it in `from_config`.
    pub bus_trace: bus_trace::BusTraceLog,
    /// Push-mode logic-capture tap (see [`crate::logic_capture`]): the shared
    /// handle instrumented peripherals report pad writes into, and whose
    /// provisional cycle clock the CPU batch loops advance per retired
    /// instruction while push capture is armed. Always present (cheap when
    /// disarmed); wired to peripherals by `Machine::logic_watch`.
    pub logic_tap: crate::logic_capture::LogicTap,
    /// Authoritative pin → (gpio peripheral, bit) map, built from the chip
    /// config's `pins:`. Empty when the chip declares none (→ label parse).
    pub(crate) pin_map: std::collections::HashMap<String, (String, u8)>,
    /// Pad label (uppercased) → `(ADC peripheral id, input channel)`, from the
    /// chip descriptor's `analog_pins:`. Empty when the chip names no analog
    /// pads — which callers must treat as "unknown", never as channel 0.
    pub(crate) analog_pin_map: std::collections::HashMap<String, (String, u8)>,
    /// The chip descriptor's `io_voltage_v`: the supply its GPIO pads run from.
    /// `None` when the descriptor does not transcribe one.
    pub(crate) io_voltage_v: Option<f64>,
    /// The chip descriptor's `gpio_input_thresholds` (ratios of
    /// [`Self::io_voltage_v`]). `None` when the descriptor does not transcribe
    /// them, which co-simulation must refuse rather than guess at.
    pub(crate) gpio_input_thresholds: Option<labwired_config::GpioInputThresholds>,
    /// The chip's supply supervisor (see [`crate::power`]): idle, with the
    /// ideal rail assumed, until a circuit is routed to `board.power.vdd_volts`.
    pub(crate) supply: crate::power::SupplySupervisor,
    pub(crate) reset_input: crate::reset_input::ResetInputState,
    /// What the system manifest DECLARED under `external_devices:`, verbatim.
    ///
    /// Purely identity metadata for [`crate::Machine::inspect`], which joins it
    /// onto the live models it finds by walking controllers. Nothing on the
    /// simulation path reads it and nothing here can influence dispatch — it is
    /// the same "side map, not part of a peripheral's identity" arrangement as
    /// [`Self::debug_schemas`], for the same reason.
    ///
    /// It is a record of what was WRITTEN, not of what was built. A declaration
    /// that no live model matches is therefore never reported as a device —
    /// see [`crate::inspect::DeviceInspect::declared`].
    pub external_device_decls: Vec<ExternalDeviceDecl>,
    /// Semihosting byte stream. Not UART, RTT, or ITM: `bkpt #0xAB` is the only writer.
    semihost: SemihostState,
    /// Level-hold event chains parked while their NVIC pend stands:
    /// `(peripheral, event token, NVIC line)`. See
    /// [`Self::park_level_event`].
    pub(crate) parked_level_events: Vec<(usize, u32, u32)>,
}

/// One `write_semihosting_input` is capped so a stuck UI cannot grow the
/// queue without bound. `SYS_WRITE0`'s 4096-byte scan is the guest-side pair.
const SEMIHOST_INPUT_CAP: usize = 64 * 1024;

/// Host-side semihosting sink. Interior mutability so wasm can drain through
/// `&SystemBus`. The bus is `!Sync`; counters are `Cell`s like the rest of it.
#[derive(Debug)]
pub(crate) struct SemihostState {
    output: Mutex<Vec<u8>>,
    input: Mutex<VecDeque<u8>>,
    attached: Cell<bool>,
    bytes_appended: Cell<u64>,
}

impl SemihostState {
    pub(crate) fn new() -> Self {
        Self {
            output: Mutex::new(Vec::new()),
            input: Mutex::new(VecDeque::new()),
            attached: Cell::new(false),
            bytes_appended: Cell::new(0),
        }
    }

    fn lock_output(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.output.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.bytes_appended
            .set(self.bytes_appended.get().wrapping_add(bytes.len() as u64));
        self.lock_output().extend_from_slice(bytes);
    }

    fn captured(&self) -> Vec<u8> {
        self.lock_output().clone()
    }

    fn drain(&self) -> Vec<u8> {
        std::mem::take(&mut *self.lock_output())
    }

    fn push_input(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut q = self.input.lock().unwrap_or_else(|e| e.into_inner());
        let room = SEMIHOST_INPUT_CAP.saturating_sub(q.len());
        let take = data.len().min(SEMIHOST_INPUT_CAP).min(room);
        q.extend(data.iter().copied().take(take));
    }

    fn pop_input(&self, dst: &mut [u8]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        let mut q = self.input.lock().unwrap_or_else(|e| e.into_inner());
        let n = dst.len().min(q.len());
        for (slot, byte) in dst.iter_mut().zip(q.drain(..n)) {
            *slot = byte;
        }
        n
    }

    fn note_attached(&self) {
        self.attached.set(true);
    }

    fn is_attached(&self) -> bool {
        self.attached.get()
    }

    fn bytes_appended(&self) -> u64 {
        self.bytes_appended.get()
    }
}

/// One `external_devices:` entry, reduced to the fields inspect joins on.
///
/// Kept as its own type rather than holding
/// [`labwired_config::ExternalDevice`] so the bus does not carry the whole
/// on-disk config shape (route maps, free-form YAML config) around for the sake
/// of four fields.
#[derive(Debug, Clone)]
pub struct ExternalDeviceDecl {
    pub id: String,
    pub device_type: String,
    /// A controller peripheral id (`"i2c0"`), or another declaration's `id`
    /// when this device sits behind an I²C bus switch.
    pub connection: String,
    /// Bus-switch channel, when `connection` names a switch.
    pub channel: Option<u8>,
    /// `config.i2c_address`, when declared.
    pub address: Option<u8>,
    /// `config.cs_pin`, when declared.
    pub cs_pin: Option<String>,
    /// `(source device id, output role)` for every `device-output://` link
    /// this device's config names. The SOURCE device reads these when it
    /// attaches, so a role wired only to another device is still delivered.
    pub device_output_links: Vec<(String, String)>,
}

impl ExternalDeviceDecl {
    /// Reduce a manifest entry. `i2c_address` is read as an integer; a manifest
    /// that omits it (leaving the device model's own default to stand) yields
    /// `None`, and the inspect join falls back to positional matching.
    pub fn from_manifest(ext: &labwired_config::ExternalDevice) -> Self {
        let addr = ext
            .config
            .get("i2c_address")
            .and_then(|v| v.as_u64())
            .and_then(|v| u8::try_from(v).ok());
        let cs = ext
            .config
            .get("cs_pin")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Self {
            id: ext.id.clone(),
            device_type: ext.r#type.clone(),
            connection: ext.connection.clone(),
            channel: ext.channel,
            address: addr,
            cs_pin: cs,
            device_output_links: ext
                .config
                .values()
                .filter_map(|v| v.as_str())
                .filter_map(
                    crate::peripherals::components::declarative_h_bridge::parse_device_output_ref,
                )
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeripheralRange {
    start: u64,
    end: u64,
    index: usize,
}

pub struct PeripheralTickCost {
    pub index: usize,
    pub cycles: u32,
}

impl Default for SystemBus {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "tests_main.rs"]
mod tests;

#[cfg(test)]
#[path = "pin_map_tests.rs"]
mod pin_map_tests;
