// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::{CycleClock, SimResult};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// The ARMv7-M fault-reporting register file, shared between the SCB (which
/// serves it over MMIO) and [`crate::cpu::CortexM`] (which writes the status
/// bits when it escalates a fault, and reads `SHCSR` to decide whether it may).
///
/// **One home.** These registers are read by firmware and written by the core,
/// so they cannot live in two places; the SCB owns the storage and the CPU holds
/// an `Arc` to the same cells, exactly as it already does for `VTOR`,
/// `ICSR.VECTACTIVE` and `SHPR1/2/3`.
///
/// **`enabled` gates the whole feature, register surface included.** With it
/// `false` the SCB does not serve these offsets at all: they fall through to the
/// pre-existing `_ => 0` / `_ => {}` arms, read 0 and swallow writes, exactly as
/// they did before ARM fault modelling existed. That is what makes "escalation
/// off changes nothing" true by construction rather than by measurement alone —
/// no firmware can observe a new read-back, not even the `SHCSR |= BUSFAULTENA`
/// round-trip that `cortex-m-rt` and Zephyr perform at boot.
#[derive(Debug)]
pub struct ScbFaultState {
    /// Master switch for ARMv7-M fault escalation (ARMv7-M ARM B1.5.14) and for
    /// the fault register surface below. Default **false**.
    pub enabled: AtomicBool,
    /// SHCSR (0xE000ED24) — System Handler Control and State. Only
    /// `MEMFAULTENA`/`BUSFAULTENA`/`USGFAULTENA` are acted on; the rest is
    /// stored so a read-modify-write round-trips.
    pub shcsr: AtomicU32,
    /// CFSR (0xE000ED28) — MMFSR:BFSR:UFSR. Write-1-to-clear.
    pub cfsr: AtomicU32,
    /// HFSR (0xE000ED2C) — HardFault Status. Write-1-to-clear.
    pub hfsr: AtomicU32,
    /// MMFAR (0xE000ED34) — MemManage Fault Address. Written by the core on a
    /// data access an enforcing Armv8-M MPU denies (`armv8m_mpu`).
    pub mmfar: AtomicU32,
    /// BFAR (0xE000ED38) — BusFault Address.
    pub bfar: AtomicU32,
    /// Mirror of `CCR.DIV_0_TRP` (0xE000ED14 bit 4). The SCB owns CCR; the CPU
    /// reads this bit on SDIV/UDIV with a zero divisor to decide whether to
    /// raise UsageFault(DIVBYZERO). Written on every CCR write.
    pub ccr_div_0_trp: AtomicBool,
    /// Mirror of `CCR.STKALIGN` (0xE000ED14 bit 9). The SCB owns CCR; the CPU
    /// reads this bit while stacking an exception frame. Reset enables the
    /// double-word alignment behavior.
    pub ccr_stkalign: AtomicBool,
    /// The core is ARMv6-M (Cortex-M0/M0+/M1). Its SCB has no CFSR, HFSR,
    /// MMFAR or BFAR (ARMv6-M ARM B3.2.2: 0xE000ED28..0xE000ED3C reserved),
    /// so firmware reads zero there and its writes are dropped, and SHCSR
    /// holds only SVCALLPENDED (C1.6.3), so no MemManage/BusFault/UsageFault
    /// enable can be set and every fault is a HardFault. The core still
    /// records the cause in the fields above for the fault report.
    pub armv6m: AtomicBool,
    /// AIRCR implements priority grouping. False on ARMv6-M and ARMv8-M
    /// Baseline, whose SCBs read PRIGROUP as zero.
    pub priority_group_supported: AtomicBool,
}

impl Default for ScbFaultState {
    fn default() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            shcsr: AtomicU32::new(0),
            cfsr: AtomicU32::new(0),
            hfsr: AtomicU32::new(0),
            mmfar: AtomicU32::new(0),
            bfar: AtomicU32::new(0),
            ccr_div_0_trp: AtomicBool::new(false),
            ccr_stkalign: AtomicBool::new(true),
            armv6m: AtomicBool::new(false),
            priority_group_supported: AtomicBool::new(true),
        }
    }
}

/// `SHCSR.MEMFAULTENA`, bit 16 (ARMv7-M ARM B3.2.13).
pub const SHCSR_MEMFAULTENA: u32 = 1 << 16;
/// `CFSR.MMFSR.IACCVIOL` — MMFSR bit 0 (B3.2.15): an instruction fetch the MPU
/// denied. MMFAR is not written.
pub const CFSR_MMFSR_IACCVIOL: u32 = 1 << 0;
/// `CFSR.MMFSR.DACCVIOL` — MMFSR bit 1 (B3.2.15): a data access the MPU denied.
pub const CFSR_MMFSR_DACCVIOL: u32 = 1 << 1;
/// `CFSR.MMFSR.MMARVALID` — MMFSR bit 7 (B3.2.15): MMFAR holds the address.
pub const CFSR_MMFSR_MMARVALID: u32 = 1 << 7;
/// `SHCSR.BUSFAULTENA`, bit 17 (ARMv7-M ARM B3.2.13).
pub const SHCSR_BUSFAULTENA: u32 = 1 << 17;
/// Instruction bus error. BFAR is unchanged for a failed fetch.
pub const CFSR_BFSR_IBUSERR: u32 = 1 << 8;
/// `CFSR.BFSR.PRECISERR` — BFSR bit 1, i.e. CFSR bit 9 (B3.2.15).
pub const CFSR_BFSR_PRECISERR: u32 = 1 << 9;
/// `CFSR.BFSR.BFARVALID` — BFSR bit 7, i.e. CFSR bit 15 (B3.2.15).
pub const CFSR_BFSR_BFARVALID: u32 = 1 << 15;
/// `SHCSR.USGFAULTENA`, bit 18 (ARMv7-M ARM B3.2.13).
pub const SHCSR_USGFAULTENA: u32 = 1 << 18;
/// `CFSR.UFSR.UNDEFINSTR` — UFSR bit 0, i.e. CFSR bit 16 (B3.2.15). Set when the
/// processor attempts to execute an undefined instruction.
pub const CFSR_UFSR_UNDEFINSTR: u32 = 1 << 16;
/// `CFSR.UFSR.DIVBYZERO` — UFSR bit 9, i.e. CFSR bit 25 (B3.2.15). Set when
/// SDIV/UDIV divides by zero and `CCR.DIV_0_TRP` is set.
pub const CFSR_UFSR_DIVBYZERO: u32 = 1 << 25;
/// `CCR.DIV_0_TRP`, bit 4 (B3.2.8): trap divide by zero.
pub const CCR_DIV_0_TRP: u32 = 1 << 4;
/// `CCR.STKALIGN`, bit 9: align exception stack frames to a double-word
/// boundary and record the optional padding word in stacked xPSR[9].
pub const CCR_STKALIGN: u32 = 1 << 9;
/// CPACR.CP10/CP11 fields. These grant access to the optional FP extension.
pub const CPACR_CP10_CP11_MASK: u32 = 0x00F0_0000;
/// CPACR offset in the System Control Space.
pub const CPACR_OFFSET: u64 = 0x88;
/// `CFSR.UFSR.NOCP` — UFSR bit 3, i.e. CFSR bit 19 (B3.2.15).
pub const CFSR_UFSR_NOCP: u32 = 1 << 19;
/// `HFSR.FORCED`, bit 30 (B3.2.16): set when a configurable-priority fault
/// escalates to HardFault.
pub const HFSR_FORCED: u32 = 1 << 30;

/// Bits defined in SHCSR on ARMv7-M (B3.2.13); everything above bit 18 is
/// reserved and reads as zero.
const SHCSR_VALID: u32 = 0x0007_FFFF;
/// The one SHCSR bit ARMv6-M defines: SVCALLPENDED, bit 15 (C1.6.3).
const SHCSR_VALID_V6M: u32 = 1 << 15;

impl ScbFaultState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            ..Default::default()
        }
    }

    /// True when ARM fault escalation and the fault register surface are live.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Serve a read of one of the fault registers, or `None` if this offset is
    /// not one of them (or the feature is off, in which case the SCB must fall
    /// through to its historical read-as-zero behaviour).
    fn read(&self, offset: u64) -> Option<u32> {
        if !self.is_enabled() {
            return None;
        }
        if self.armv6m.load(Ordering::Relaxed) && matches!(offset, 0x28 | 0x2C | 0x34 | 0x38) {
            return Some(0);
        }
        Some(match offset {
            0x24 => self.shcsr.load(Ordering::Relaxed),
            0x28 => self.cfsr.load(Ordering::Relaxed),
            0x2C => self.hfsr.load(Ordering::Relaxed),
            0x34 => self.mmfar.load(Ordering::Relaxed),
            0x38 => self.bfar.load(Ordering::Relaxed),
            _ => return None,
        })
    }

    /// Serve a write. Returns `true` if this offset was one of the fault
    /// registers and the write was applied.
    fn write(&self, offset: u64, value: u32) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let armv6m = self.armv6m.load(Ordering::Relaxed);
        if armv6m && matches!(offset, 0x28 | 0x2C | 0x34 | 0x38) {
            return true;
        }
        let shcsr_valid = if armv6m { SHCSR_VALID_V6M } else { SHCSR_VALID };
        match offset {
            0x24 => self.shcsr.store(value & shcsr_valid, Ordering::Relaxed),
            // CFSR and HFSR are write-1-to-clear (B3.2.15 / B3.2.16): a fault
            // handler acknowledges by writing back what it read. Storing the
            // value instead would make `SCB->CFSR = SCB->CFSR;` a no-op and the
            // fault would appear to still be live on the next entry.
            0x28 => {
                self.cfsr.fetch_and(!value, Ordering::Relaxed);
            }
            0x2C => {
                self.hfsr.fetch_and(!value, Ordering::Relaxed);
            }
            0x34 => self.mmfar.store(value, Ordering::Relaxed),
            0x38 => self.bfar.store(value, Ordering::Relaxed),
            _ => return false,
        }
        true
    }
}

/// Event token for the ICSR pend-drain chain (the SCB schedules exactly one
/// kind of event, so a constant token suffices — no arming sequence needed:
/// claims are idempotent and a duplicate chain dies on an empty latch set).
const SCB_PEND_DRAIN_TOKEN: u32 = 0;

/// Bundle of CortexM-shared SCB fields. Passed to `Scb::with_shared`
/// when the CPU and SCB are wired by `configure_cortex_m`.
pub struct SharedScbState {
    pub vtor: Arc<AtomicU32>,
    pub vectactive: Arc<AtomicU32>,
    pub shpr1: Arc<AtomicU32>,
    pub shpr2: Arc<AtomicU32>,
    pub shpr3: Arc<AtomicU32>,
    /// Live CPU-side SysTick pending state for ICSR.PENDSTSET readback.
    pub systick_pending_live: Arc<AtomicBool>,
    /// Live CPU-side PendSV pending state for ICSR.PENDSVSET readback.
    pub pendsv_pending_live: Arc<AtomicBool>,
    /// AIRCR.PRIGROUP, shared with Cortex-M exception arbitration.
    pub priority_group: Arc<AtomicU32>,
    /// Mirror of `pending_reset` the CPU can read without reaching the bus.
    /// See the field docs on [`Scb::sysreset_signal`].
    pub sysreset_signal: Arc<AtomicBool>,
    /// The ARMv7-M fault register file, shared with the CPU. See
    /// [`ScbFaultState`].
    pub faults: Arc<ScbFaultState>,
    /// CPACR shared with the core when the chip has an FP extension.
    pub cpacr: Option<Arc<AtomicU32>>,
}

/// System Control Block (SCB)
#[derive(Debug, serde::Serialize)]
pub struct Scb {
    pub cpuid: u32,
    pub icsr: u32,
    #[serde(skip)]
    pub vtor: Arc<AtomicU32>, // Shared with CPU
    #[serde(skip)]
    /// Shared with CPU: ICSR.VECTACTIVE (bits 0..8) and RETTOBASE (bit 11). Read-only mirror
    /// of the CPU's currently-active exception number. cortex-m-rt's
    /// DefaultHandler reads ICSR to identify which IRQ fired, so this
    /// must be live or the handler can't dispatch correctly.
    pub vectactive: Arc<AtomicU32>,
    pub aircr: u32,
    pub scr: u32,
    #[serde(skip)]
    pub event_state: Option<Arc<super::nvic::NvicState>>,
    pub ccr: u32,
    /// CPACR.CP10/CP11, present only when an FP extension is declared.
    #[serde(skip)]
    pub cpacr: Option<Arc<AtomicU32>>,
    #[serde(skip)]
    /// SHPR1 (offset 0x18) holds priorities for MemManage(4), BusFault(5),
    /// UsageFault(6). Shared with CortexM so its exception-dispatch path
    /// can compute ARM-priority-correct preemption decisions.
    pub shpr1: Arc<AtomicU32>,
    #[serde(skip)]
    /// SHPR2 (offset 0x1C) holds priority for SVCall(11) in byte 3.
    pub shpr2: Arc<AtomicU32>,
    #[serde(skip)]
    /// SHPR3 (offset 0x20) holds priorities for PendSV(14) in byte 2 and
    /// SysTick(15) in byte 3. FreeRTOS configures PendSV to lowest
    /// priority (0xFF) so the context-switch handler only runs when no
    /// other interrupt is active — that's the load-bearing semantics
    /// for `loopTask` to ever get CPU time.
    pub shpr3: Arc<AtomicU32>,
    #[serde(skip)]
    /// Live CPU pending state. The local latch below represents an ICSR write
    /// that has not yet been drained into the CPU bitmap.
    pub systick_pending_live: Arc<AtomicBool>,
    /// Shared with CortexM so ICSR.PENDSVSET stays visible after the local SCB
    /// latch is drained into the CPU's exception arbitration bitmap.
    #[serde(skip)]
    pub pendsv_pending_live: Arc<AtomicBool>,
    #[serde(skip)]
    /// AIRCR.PRIGROUP, shared with Cortex-M exception arbitration.
    pub priority_group: Arc<AtomicU32>,
    /// PendSV exception pend bit. Set by an ICSR.PENDSVSET write
    /// (bit 28); drained into the CPU's pending_exceptions via tick().
    pub pendsv_pending: bool,
    /// SysTick exception pend bit (ICSR.PENDSTSET=bit 26).
    pub systick_pending: bool,
    /// NMI pend bit (ICSR.NMIPENDSET=bit 31).
    pub nmi_pending: bool,
    /// Number of MPU regions reported in MPU_TYPE.DREGION (bits [15:8]).
    /// Confirmed by a live SWD read of the nRF52840 on 2026-06-23 (ST-LINK V2,
    /// FICR.INFO.PART=0x00052840): MPU_TYPE reads 0x0000_0800, i.e. DREGION = 8,
    /// matching the Cortex-M4F datasheet. CTRL/RNR/RBAR/RASR all read 0 at reset.
    /// 0 here means "no MPU". Region programming is accepted but not enforced yet.
    pub mpu_dregion: u32,
    /// MPU_CTRL (0xE000ED94): ENABLE/HFNMIENA/PRIVDEFENA. Stored, not enforced.
    pub mpu_ctrl: u32,
    /// MPU_RNR (0xE000ED98): selected region number.
    pub mpu_rnr: u32,
    /// MPU_RBAR (0xE000ED9C): region base address register.
    pub mpu_rbar: u32,
    /// MPU_RASR (0xE000EDA0): region attribute and size register.
    pub mpu_rasr: u32,
    /// MPU_MAIR0/MAIR1 (0xE000EDC0/0xC4): ARMv8-M memory attribute indirection
    /// registers. Present on Cortex-M33 parts (the M23/M33 MPU replaces the
    /// v7-M RASR attribute encoding with an 8-entry MAIR table). Zephyr's
    /// `z_arm_mpu_init` writes these on M33 targets; stored so the access
    /// round-trips, not enforced (attributes have no effect in the model).
    pub mpu_mair0: u32,
    pub mpu_mair1: u32,
    /// Cortex-M7 L1 cache geometry behind CLIDR/CTR/CCSIDR (0xED78..0xED80),
    /// set by `configure_cortex_m` when the chip declares a `cortex_m7_cache`.
    /// `None` (every other core): the identification registers read zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l1_cache: Option<crate::peripherals::cortex_m7_cache::L1CacheGeometry>,
    /// CSSELR (0xE000ED84): which cache CCSIDR describes (bit 0 InD, bits
    /// [3:1] level). Only stored when `l1_cache` is set.
    #[serde(default)]
    pub csselr: u32,
    /// Set when firmware writes AIRCR with the correct VECTKEY and SYSRESETREQ.
    /// Drained by the machine reset routing via drain_reset_request().
    #[serde(skip)]
    pending_reset: Cell<bool>,
    /// Lock-free mirror of `pending_reset`, shared with the CPU by
    /// `configure_cortex_m`. The machine drains the reset at a committed
    /// instruction boundary (`Machine::drain_scb_reset_request`), so the CPU
    /// must not retire further instructions once SYSRESETREQ latches. Reaching
    /// `pending_reset` from inside the batch loop would mean a bus scan and a
    /// downcast per instruction; this flag makes the check a relaxed atomic
    /// load, cheap enough for `CortexM::step_batch` to poll per instruction and
    /// break the batch on the same boundary interval-1 would have stopped at.
    ///
    /// That is what lets `plan_cpu_window` batch on Cortex-M at all: the plan
    /// used to pin the quantum to 1 for the entire life of any bus carrying an
    /// SCB — which `configure_cortex_m` installs unconditionally, so *every*
    /// ARM board paid it forever to keep a reset that almost never comes exact.
    #[serde(skip)]
    sysreset_signal: Arc<AtomicBool>,
    /// Walk-free plan batch B1: bus cycle clock, attached by the registration
    /// choke (`configure_cortex_m`). Used purely as the "machine-driven bus"
    /// marker that flips `uses_scheduler()` — the SCB has no time-derived
    /// state, so the clock's value is never read. `None` (hand-built test
    /// buses / feature off) keeps the legacy per-tick drain.
    #[serde(skip)]
    clock: Option<CycleClock>,
    /// True while an ICSR pend-drain event chain is in flight. Ensures exactly
    /// ONE chain exists no matter how many ICSR writes land before it drains,
    /// preserving the legacy walk's one-exception-per-cycle pacing (NMI, then
    /// SysTick, then PendSV on consecutive cycles).
    #[serde(skip)]
    drain_chain_armed: bool,
    /// ARMv7-M fault register file (SHCSR/CFSR/HFSR/MMFAR/BFAR), shared with
    /// the CPU. Inert — and not even served over MMIO — unless
    /// [`ScbFaultState::enabled`]. See that type's docs.
    #[serde(skip)]
    faults: Arc<ScbFaultState>,
}

impl Scb {
    pub fn new(vtor: Arc<AtomicU32>) -> Self {
        Self::with_shared(SharedScbState {
            vtor,
            vectactive: Arc::new(AtomicU32::new(0)),
            shpr1: Arc::new(AtomicU32::new(0)),
            shpr2: Arc::new(AtomicU32::new(0)),
            shpr3: Arc::new(AtomicU32::new(0)),
            systick_pending_live: Arc::new(AtomicBool::new(false)),
            pendsv_pending_live: Arc::new(AtomicBool::new(false)),
            priority_group: Arc::new(AtomicU32::new(0)),
            sysreset_signal: Arc::new(AtomicBool::new(false)),
            faults: Arc::new(ScbFaultState::default()),
            cpacr: None,
        })
    }

    pub fn with_vectactive(vtor: Arc<AtomicU32>, vectactive: Arc<AtomicU32>) -> Self {
        Self::with_shared(SharedScbState {
            vtor,
            vectactive,
            shpr1: Arc::new(AtomicU32::new(0)),
            shpr2: Arc::new(AtomicU32::new(0)),
            shpr3: Arc::new(AtomicU32::new(0)),
            systick_pending_live: Arc::new(AtomicBool::new(false)),
            pendsv_pending_live: Arc::new(AtomicBool::new(false)),
            priority_group: Arc::new(AtomicU32::new(0)),
            sysreset_signal: Arc::new(AtomicBool::new(false)),
            faults: Arc::new(ScbFaultState::default()),
            cpacr: None,
        })
    }

    pub fn with_shared(s: SharedScbState) -> Self {
        Self {
            cpuid: 0x410F_C241,
            icsr: 0,
            vtor: s.vtor,
            vectactive: s.vectactive,
            aircr: 0,
            scr: 0,
            event_state: None,
            ccr: CCR_STKALIGN,
            cpacr: s.cpacr,
            shpr1: s.shpr1,
            shpr2: s.shpr2,
            shpr3: s.shpr3,
            systick_pending_live: s.systick_pending_live,
            pendsv_pending_live: s.pendsv_pending_live,
            priority_group: s.priority_group,
            pendsv_pending: false,
            systick_pending: false,
            nmi_pending: false,
            // 8-region MPU. Silicon-confirmed on the nRF52840 (2026-06-23 SWD
            // read: MPU_TYPE=0x0000_0800, DREGION=8). See the field doc above.
            mpu_dregion: 8,
            mpu_ctrl: 0,
            mpu_rnr: 0,
            mpu_rbar: 0,
            mpu_rasr: 0,
            mpu_mair0: 0,
            mpu_mair1: 0,
            l1_cache: None,
            csselr: 0,
            pending_reset: Cell::new(false),
            sysreset_signal: s.sysreset_signal,
            clock: None,
            drain_chain_armed: false,
            faults: s.faults,
        }
    }

    crate::cycle_clock::scheduler_mode!();

    /// Test/differential knob: detach the cycle clock, pinning the model to
    /// the legacy walk path (`uses_scheduler() == false`). Lets the
    /// walk-on-vs-scheduler differential gates build the reference lane from
    /// the same bus assembly.
    pub fn force_legacy_walk(&mut self) {
        self.clock = None;
        self.drain_chain_armed = false;
    }

    /// True while any ICSR-latched system exception awaits delivery.
    #[inline]
    fn any_pend_latched(&self) -> bool {
        self.nmi_pending || self.systick_pending || self.pendsv_pending
    }

    /// Drain ONE latched pend in architectural priority order (NMI > SysTick >
    /// PendSV — the ARMv7-M priority table), returning its exception number.
    /// Shared by the legacy `tick()` and the scheduler `on_event` so both
    /// drive modes deliver identical sequences.
    fn drain_one_pend(&mut self) -> Option<u32> {
        if self.nmi_pending {
            self.nmi_pending = false;
            Some(2)
        } else if self.systick_pending {
            self.systick_pending = false;
            Some(15)
        } else if self.pendsv_pending {
            self.pendsv_pending = false;
            Some(14)
        } else {
            None
        }
    }

    /// Returns true once if a SYSRESETREQ was latched, then clears the latch.
    /// Clears the CPU-visible mirror with it, so the batch loop stops breaking
    /// once the machine has applied the reset.
    pub fn drain_reset_request(&self) -> bool {
        if !self.pending_reset.replace(false) {
            return false;
        }
        self.sysreset_signal.store(false, Ordering::Relaxed);
        true
    }

    /// The CPU-visible SYSRESETREQ mirror, for `configure_cortex_m` to hand to
    /// the core. See the field docs on `sysreset_signal`.
    pub fn sysreset_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.sysreset_signal)
    }

    /// The shared ARMv7-M fault register file. The SCB serves it over MMIO; the
    /// CPU writes the status bits when it escalates. One storage, two views.
    pub fn fault_state(&self) -> Arc<ScbFaultState> {
        Arc::clone(&self.faults)
    }

    /// The CPACR storage shared with the core, when this chip declares an FPU.
    pub fn cpacr_state(&self) -> Option<Arc<AtomicU32>> {
        self.cpacr.as_ref().map(Arc::clone)
    }

    /// Write a 32-bit value to an SCB register at the given word-aligned offset.
    /// Only compiled in test builds; production MMIO goes through `Peripheral::write`.
    #[cfg(test)]
    pub fn write_register(&mut self, offset: u64, value: u32) {
        self.write_reg(offset, value);
    }

    /// Read a 32-bit SCB/SCS register at the given word-aligned offset.
    /// Test-only; production MMIO goes through `Peripheral::read`.
    #[cfg(test)]
    pub fn read_register(&self, offset: u64) -> u32 {
        self.read_reg(offset)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        // ARMv7-M fault registers (SHCSR/CFSR/HFSR/MMFAR/BFAR) are served only
        // while fault modelling is enabled; otherwise they fall through to the
        // `_ => 0` arm below, exactly as before the feature existed.
        if let Some(v) = self.faults.read(offset) {
            return v;
        }
        match offset {
            0x00 => self.cpuid,
            0x04 => {
                // ICSR. VECTACTIVE [8:0] and RETTOBASE [11] are live; ARMv6-M and
                // ARMv8-M Baseline reserve RETTOBASE. The pend bits PENDSV [28],
                // PENDSTSET [26] and NMIPENDSET [31] read back live pending
                // state. The write-only SET/CLR action bits never read back
                // (ARMv7-M ARM B3.2.4) — they are masked out of the stored
                // value on write, so PENDSVCLR/PENDSTCLR always read 0.
                let live = if self.faults.priority_group_supported.load(Ordering::Relaxed) {
                    0x9FF
                } else {
                    0x1FF
                };
                let mut v = (self.icsr & !0x9FF) | (self.vectactive.load(Ordering::Relaxed) & live);
                if self.pendsv_pending {
                    v |= 1 << 28;
                }
                if self.pendsv_pending_live.load(Ordering::Relaxed) {
                    v |= 1 << 28;
                }
                if self.systick_pending || self.systick_pending_live.load(Ordering::Relaxed) {
                    v |= 1 << 26;
                }
                if self.nmi_pending {
                    v |= 1 << 31;
                }
                v
            }
            0x08 => self.vtor.load(Ordering::Relaxed),
            0x0C => self.aircr,
            0x10 => self.scr,
            0x14 => self.ccr,
            0x18 => self.shpr1.load(Ordering::Relaxed),
            0x1C => self.shpr2.load(Ordering::Relaxed),
            0x20 => self.shpr3.load(Ordering::Relaxed),
            CPACR_OFFSET if self.cpacr.is_some() => self
                .cpacr
                .as_ref()
                .map_or(0, |v| v.load(Ordering::Relaxed) & CPACR_CP10_CP11_MASK),
            // MPU (ARMv7-M, 0xE000ED90..0xE000EDA0). TYPE is read-only:
            // SEPARATE=0 (unified), DREGION=[15:8], IREGION=0.
            0x90 => (self.mpu_dregion & 0xFF) << 8,
            0x94 => self.mpu_ctrl,
            0x98 => self.mpu_rnr,
            0x9C => self.mpu_rbar,
            0xA0 => self.mpu_rasr,
            // ARMv8-M MPU memory attribute indirection registers (Cortex-M33).
            0xC0 => self.mpu_mair0,
            0xC4 => self.mpu_mair1,
            // Cortex-M7 cache identification (see `cortex_m7_cache`).
            0x78 if self.l1_cache.is_some() => self.l1_cache.map_or(0, |g| g.clidr()),
            0x7C if self.l1_cache.is_some() => self.l1_cache.map_or(0, |g| g.ctr()),
            0x80 if self.l1_cache.is_some() => self.l1_cache.map_or(0, |g| g.ccsidr(self.csselr)),
            0x84 if self.l1_cache.is_some() => self.csselr,
            _ => {
                crate::census_reg!("scb:Scb", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        // See `read_reg`: with fault modelling off this returns false and the
        // write falls through to the historical `_ => {}` arm (dropped).
        if self.faults.write(offset, value) {
            return;
        }
        match offset {
            0x04 => {
                // ICSR side effects (ARMv7-M ARM B3.2.4):
                //   bit 31 NMIPENDSET — pend NMI (2)
                //   bit 28 PENDSVSET  — pend PendSV (14); needed for
                //                       FreeRTOS context switches.
                //   bit 27 PENDSVCLR  — clear PendSV pending
                //   bit 26 PENDSTSET  — pend SysTick (15)
                //   bit 25 PENDSTCLR  — clear SysTick pending
                // tick() drains these into the CPU's pending_exceptions
                // via the standard system_exception result field.
                if value & (1 << 31) != 0 {
                    self.nmi_pending = true;
                }
                if value & (1 << 28) != 0 {
                    self.pendsv_pending = true;
                    self.pendsv_pending_live.store(true, Ordering::Relaxed);
                }
                if value & (1 << 27) != 0 {
                    self.pendsv_pending = false;
                    self.pendsv_pending_live.store(false, Ordering::Relaxed);
                }
                if value & (1 << 26) != 0 {
                    self.systick_pending = true;
                    self.systick_pending_live.store(true, Ordering::Relaxed);
                }
                if value & (1 << 25) != 0 {
                    self.systick_pending = false;
                    self.systick_pending_live.store(false, Ordering::Relaxed);
                }
                // The SET/CLR action bits are write-only / self-clearing: never
                // persist them. Zephyr's arch_swap re-pends with a read-modify-
                // write (`ldr ICSR; orr #PENDSVSET; str ICSR`); storing the bits
                // would read back a stale PENDSVCLR, and its side effect above
                // would then cancel the fresh PENDSVSET — leaving PendSV unpended,
                // so a self-aborting thread's context switch never fires.
                const ICSR_ACTION_BITS: u32 =
                    (1 << 31) | (1 << 28) | (1 << 27) | (1 << 26) | (1 << 25);
                self.icsr = value & !ICSR_ACTION_BITS;
            }
            0x08 => self.vtor.store(value, Ordering::Relaxed),
            0x0C => {
                // AIRCR ignores writes with a bad VECTKEY. VECTKEYSTAT reads
                // as zero; the PRIGROUP field is also shared with the CPU so
                // exception preemption sees the same value firmware reads.
                if value >> 16 == 0x05FA {
                    if value & (1 << 2) != 0 {
                        self.pending_reset.set(true);
                        // Cut the CPU batch at this instruction so the machine
                        // drains the reset on the very next boundary.
                        self.sysreset_signal.store(true, Ordering::Relaxed);
                    }
                    let priority_group =
                        if !self.faults.priority_group_supported.load(Ordering::Relaxed) {
                            // AIRCR.PRIGROUP is reserved on ARMv6-M and ARMv8-M
                            // Baseline.
                            0
                        } else {
                            (value >> 8) & 0x7
                        };
                    self.priority_group.store(priority_group, Ordering::Relaxed);
                    // Store masked: VECTKEY reads as 0 (matches silicon).
                    self.aircr = (value & 0x0000_FFFF & !0x700) | (priority_group << 8);
                }
            }
            0x10 => {
                self.scr = value;
                if let Some(state) = &self.event_state {
                    state
                        .sev_on_pend
                        .store(value & (1 << 4) != 0, Ordering::Relaxed);
                }
            }
            0x14 => {
                let value = if self.faults.armv6m.load(Ordering::Relaxed) {
                    // ARMv6-M implements STKALIGN as read-as-one; software
                    // cannot disable the automatic exception-frame alignment.
                    value | CCR_STKALIGN
                } else {
                    value
                };
                self.ccr = value;
                self.faults
                    .ccr_div_0_trp
                    .store(value & CCR_DIV_0_TRP != 0, Ordering::Relaxed);
                self.faults
                    .ccr_stkalign
                    .store(value & CCR_STKALIGN != 0, Ordering::Relaxed);
            }
            0x18 => self.shpr1.store(value, Ordering::Relaxed),
            0x1C => self.shpr2.store(value, Ordering::Relaxed),
            0x20 => self.shpr3.store(value, Ordering::Relaxed),
            CPACR_OFFSET => {
                if let Some(cpacr) = &self.cpacr {
                    cpacr.store(value & CPACR_CP10_CP11_MASK, Ordering::Relaxed);
                }
            }
            // MPU region programming. Stored so reads round-trip and
            // z_arm_mpu_init completes; access enforcement is not modeled yet.
            // 0x90 (TYPE) is read-only — writes are ignored.
            0x94 => self.mpu_ctrl = value,
            0x98 => self.mpu_rnr = value,
            0x9C => self.mpu_rbar = value,
            0xA0 => self.mpu_rasr = value,
            // ARMv8-M MPU MAIR0/MAIR1 (Cortex-M33). Stored for round-trip; the
            // attribute encodings have no effect since access is not enforced.
            0xC0 => self.mpu_mair0 = value,
            0xC4 => self.mpu_mair1 = value,
            0x84 if self.l1_cache.is_some() => self.csselr = value & 0xF,
            _ => {
                crate::census_reg!("scb:Scb", offset, "write");
            }
        }
    }
}

impl crate::Peripheral for Scb {
    fn read(&self, offset: u64) -> SimResult<u8> {
        let reg_offset = offset & !3;
        let byte_offset = (offset % 4) as u32;
        let reg_val = self.read_reg(reg_offset);
        Ok(((reg_val >> (byte_offset * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let reg_offset = offset & !3;
        let byte_offset = (offset % 4) as u32;
        let mut reg_val = self.read_reg(reg_offset);

        let mask = 0xFF << (byte_offset * 8);
        reg_val &= !mask;
        reg_val |= (value as u32) << (byte_offset * 8);

        self.write_reg(reg_offset, reg_val);
        Ok(())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        // Firmware writes SCB registers with a full-word store (the CPU's
        // STR lands on the bus's word path, which calls this). AIRCR is an
        // action-on-write register whose VECTKEY (bits 31:16) reads back as
        // 0 — so the default byte-by-byte decomposition would never see the
        // VECTKEY and SYSRESETREQ together. Dispatch the coherent 32-bit
        // value straight to `write_reg` so the reset latch (and the ICSR
        // pend bits) react to the value the firmware actually wrote.
        self.write_reg(offset & !3, value);
        Ok(())
    }

    fn tick(&mut self) -> crate::PeripheralTickResult {
        // Never runs in scheduler mode (the walk skips `uses_scheduler()`
        // peripherals; the guard keeps a stray direct call from racing the
        // event chain). Legacy mode: drain ONE pending system-exception bit
        // set by ICSR writes per tick, NMI > SysTick > PendSV.
        //
        // B1 tick-cost normalization: the drain used to charge `cycles: 1`
        // into the tick-cost channel, inflating `total_cycles` by one per
        // drained pend — a sim artifact (pending a system exception consumes
        // no core cycles on silicon) incompatible with byte-identity between
        // the walk and the scheduler path. Both modes now charge zero.
        if self.scheduler_mode() {
            return crate::PeripheralTickResult::default();
        }
        match self.drain_one_pend() {
            Some(exc) => crate::PeripheralTickResult {
                system_exception: Some(exc),
                ..Default::default()
            },
            None => crate::PeripheralTickResult::default(),
        }
    }

    fn uses_scheduler(&self) -> bool {
        // True once the bus attached its cycle clock (event-scheduler builds):
        // ICSR pends are delivered by write-armed delay-0 events, so the
        // per-cycle walk has nothing left to do here. Without a clock
        // (feature off / hand-built buses) stay on the legacy walk.
        self.scheduler_mode()
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        // Called by the bus after every MMIO write to this peripheral: if the
        // write latched a pend (ICSR SET bits) and no drain chain is in
        // flight, arm one at delay 0 — `collect_scheduled_events` converts it
        // to `current_cycle + 1`, the exact cycle the legacy walk would have
        // drained the first pend at (interval 1, run path).
        if !self.scheduler_mode() || !self.any_pend_latched() || self.drain_chain_armed {
            return Vec::new();
        }
        self.drain_chain_armed = true;
        vec![(0, SCB_PEND_DRAIN_TOKEN)]
    }

    fn on_event(
        &mut self,
        _event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if !self.scheduler_mode() {
            return crate::sched::EventResult::default();
        }
        // Drain ONE pend per event, rescheduling one cycle later while more
        // remain — replicating the legacy walk's one-exception-per-cycle
        // pacing (NMI, then SysTick, then PendSV on consecutive cycles).
        let exc = self.drain_one_pend();
        self.drain_chain_armed = self.any_pend_latched();
        crate::sched::EventResult {
            system_exception: exc,
            reschedule_delay: if self.drain_chain_armed {
                Some(1)
            } else {
                None
            },
            ..Default::default()
        }
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn snapshot(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        // Inject VTOR value manually since we skip the Arc
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "vtor".to_string(),
                serde_json::Value::Number(self.vtor.load(Ordering::Relaxed).into()),
            );
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Peripheral;

    #[test]
    fn ccr_stkalign_tracks_the_cpu_visible_shared_state() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        let state = scb.fault_state();
        assert_eq!(scb.read_register(0x14), CCR_STKALIGN);
        assert!(state.ccr_stkalign.load(Ordering::Relaxed));

        scb.write_register(0x14, 0);
        assert_eq!(scb.read_register(0x14), 0);
        assert!(!state.ccr_stkalign.load(Ordering::Relaxed));

        scb.write_register(0x14, CCR_STKALIGN | CCR_DIV_0_TRP);
        assert!(state.ccr_stkalign.load(Ordering::Relaxed));
        assert!(state.ccr_div_0_trp.load(Ordering::Relaxed));

        state.armv6m.store(true, Ordering::Relaxed);
        scb.write_register(0x14, 0);
        assert_eq!(scb.read_register(0x14) & CCR_STKALIGN, CCR_STKALIGN);
        assert!(state.ccr_stkalign.load(Ordering::Relaxed));
    }

    #[test]
    fn cache_id_registers_follow_the_declared_m7_geometry() {
        use crate::peripherals::cortex_m7_cache::L1CacheGeometry;
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        // No cache declared: the identification registers read zero and
        // CSSELR does not store.
        scb.write_register(0x84, 1);
        assert_eq!(scb.read_register(0x78), 0);
        assert_eq!(scb.read_register(0x80), 0);
        assert_eq!(scb.read_register(0x84), 0);

        scb.l1_cache = Some(L1CacheGeometry::new(16, 16).unwrap());
        assert_eq!(scb.read_register(0x78), 0x0900_0003, "CLIDR");
        assert_eq!(scb.read_register(0x7C), 0x8303_C003, "CTR");
        scb.write_register(0x84, 0); // D-cache
        assert_eq!(scb.read_register(0x80), 0xF00F_E019);
        scb.write_register(0x84, 1); // I-cache
        assert_eq!(scb.read_register(0x84), 1);
        assert_eq!(scb.read_register(0x80), 0xF01F_E009);
    }

    #[test]
    fn cpacr_round_trips_only_when_an_fpu_is_present() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        let cpacr = Arc::new(AtomicU32::new(0));
        scb.cpacr = Some(cpacr.clone());
        assert_eq!(scb.read_register(CPACR_OFFSET), 0);
        scb.write_register(CPACR_OFFSET, 0xFFFF_FFFF);
        assert_eq!(scb.read_register(CPACR_OFFSET), CPACR_CP10_CP11_MASK);

        let without_fpu = Scb::new(Arc::new(AtomicU32::new(0)));
        assert_eq!(without_fpu.read_register(CPACR_OFFSET), 0);
    }

    #[test]
    fn aircr_sysresetreq_with_vectkey_latches_reset() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x0C, (0x05FA << 16) | (1 << 2)); // VECTKEY + SYSRESETREQ
        assert!(scb.drain_reset_request());
        assert!(!scb.drain_reset_request()); // latch cleared
    }

    #[test]
    fn aircr_without_vectkey_does_not_reset() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x0C, 1 << 2); // SYSRESETREQ but no key
        assert!(!scb.drain_reset_request());
    }

    #[test]
    fn aircr_prigroup_is_keyed_shared_and_zero_when_unsupported() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        let priority_group = Arc::clone(&scb.priority_group);

        scb.write_register(0x0C, (0x05FA << 16) | (5 << 8));
        assert_eq!(scb.read_register(0x0C) & 0x700, 5 << 8);
        assert_eq!(priority_group.load(Ordering::Relaxed), 5);

        // A bad VECTKEY leaves both the visible register and CPU mirror as-is.
        scb.write_register(0x0C, 3 << 8);
        assert_eq!(scb.read_register(0x0C) & 0x700, 5 << 8);
        assert_eq!(priority_group.load(Ordering::Relaxed), 5);

        // ARMv6-M reserves PRIGROUP and reads it as zero.
        scb.fault_state().armv6m.store(true, Ordering::Relaxed);
        scb.fault_state()
            .priority_group_supported
            .store(false, Ordering::Relaxed);
        scb.write_register(0x0C, (0x05FA << 16) | (3 << 8));
        assert_eq!(scb.read_register(0x0C) & 0x700, 0);
        assert_eq!(priority_group.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn mpu_type_reports_eight_regions() {
        // nRF52840 is a Cortex-M4F with an 8-region MPU. z_arm_mpu_init reads
        // MPU_TYPE.DREGION (bits [15:8]) at offset 0x90 and asserts if it is
        // smaller than the configured region count; an unmodeled MPU read 0 and
        // hung the boot. TYPE = DREGION << 8; SEPARATE/IREGION are 0 on ARMv7-M.
        //
        // This expectation is silicon-locked: a 2026-06-23 SWD read of the real
        // nRF52840 (FICR.INFO.PART=0x00052840) returned MPU_TYPE=0x0000_0800.
        // Changing the model away from DREGION=8 must fail here — the value is
        // measured silicon, not a guess.
        let scb = Scb::new(Arc::new(AtomicU32::new(0)));
        let mpu_type = scb.read_register(0x90);
        assert_eq!((mpu_type >> 8) & 0xFF, 8, "DREGION");
        assert_eq!(mpu_type & 0x1, 0, "SEPARATE (unified)");
        assert_eq!((mpu_type >> 16) & 0xFF, 0, "IREGION");
    }

    #[test]
    fn mpu_ctrl_rnr_rbar_rasr_are_read_write() {
        // The region-programming registers must round-trip so z_arm_mpu_init can
        // configure regions and enable the MPU. Enforcement is not modeled yet.
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x94, 0x5); // CTRL: ENABLE | PRIVDEFENA
        scb.write_register(0x98, 0x3); // RNR: region 3
        scb.write_register(0x9C, 0x2000_0013); // RBAR
        scb.write_register(0xA0, 0x0300_0027); // RASR
        assert_eq!(scb.read_register(0x94), 0x5, "CTRL");
        assert_eq!(scb.read_register(0x98), 0x3, "RNR");
        assert_eq!(scb.read_register(0x9C), 0x2000_0013, "RBAR");
        assert_eq!(scb.read_register(0xA0), 0x0300_0027, "RASR");
    }

    #[test]
    fn mpu_mair_round_trips_on_armv8m() {
        // Cortex-M33 (ARMv8-M) z_arm_mpu_init writes the attribute table to
        // MAIR0/MAIR1 at SCS offset 0xC0/0xC4 — just past the v7-M MPU block.
        // The SCS window now covers them (system::cortex_m sizes the SCB region
        // to 0xC8); an unmapped store here previously faulted the bus on every
        // M33 boot (observed bringing up Zephyr on the nRF5340 application core).
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        // Reset value is 0 (no attributes programmed).
        assert_eq!(scb.read_register(0xC0), 0, "MAIR0 reset");
        assert_eq!(scb.read_register(0xC4), 0, "MAIR1 reset");
        scb.write_register(0xC0, 0x0000_00AA);
        scb.write_register(0xC4, 0x0444_0000);
        assert_eq!(scb.read_register(0xC0), 0x0000_00AA, "MAIR0");
        assert_eq!(scb.read_register(0xC4), 0x0444_0000, "MAIR1");
    }

    #[test]
    fn icsr_pendsvclr_is_write_only() {
        // PENDSVCLR [27] is a write-only action bit (ARMv7-M ARM B3.2.4); it
        // must always read back 0, never the last written value.
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x04, 1 << 27); // PENDSVCLR
        assert_eq!(scb.read_register(0x04) & (1 << 27), 0, "PENDSVCLR reads 0");
    }

    #[test]
    fn icsr_pendsvset_reads_live_pending() {
        // PENDSV [28] reads back the live pending state: set after PENDSVSET,
        // remains set when the SCB hands it to the CPU, then clears when the
        // CPU enters the exception — not the written action bit.
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        let cpu_pending = scb.pendsv_pending_live.clone();
        scb.write_register(0x04, 1 << 28); // PENDSVSET
        assert_eq!(scb.read_register(0x04) & (1 << 28), 1 << 28, "pending");
        let _ = scb.tick(); // service PendSV
        assert_eq!(scb.read_register(0x04) & (1 << 28), 1 << 28, "CPU pending");
        cpu_pending.store(false, Ordering::Relaxed); // exception entry
        assert_eq!(scb.read_register(0x04) & (1 << 28), 0, "entered reads 0");
    }

    #[test]
    fn icsr_stale_pendsvclr_does_not_poison_later_pend() {
        // Regression for the Zephyr sched.c:493 abort. arch_swap re-pends with
        // `ldr ICSR; orr #PENDSVSET; str ICSR`. If a PENDSVCLR written earlier
        // read back stale, the OR-and-store would carry it along and the
        // PENDSVCLR side effect would cancel the fresh PENDSVSET — no context
        // switch, and z_swap returns into the dying thread.
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x04, 1 << 28); // start swap: pend PendSV
        let _ = scb.tick(); // serviced
        scb.write_register(0x04, 1 << 27); // kernel clears: PENDSVCLR
        let v = scb.read_register(0x04); // RMW read
        scb.write_register(0x04, v | (1 << 28)); // orr PENDSVSET; str
        assert!(
            scb.pendsv_pending,
            "PendSV pending; stale CLR must not survive"
        );
    }

    #[test]
    fn icsr_nmi_systick_pend_read_live_clr_reads_zero() {
        let mut scb = Scb::new(Arc::new(AtomicU32::new(0)));
        scb.write_register(0x04, 1 << 31); // NMIPENDSET
        assert_eq!(scb.read_register(0x04) & (1 << 31), 1 << 31, "NMI pending");
        scb.write_register(0x04, 1 << 26); // PENDSTSET
        assert_eq!(
            scb.read_register(0x04) & (1 << 26),
            1 << 26,
            "SysTick pending"
        );
        scb.write_register(0x04, 1 << 25); // PENDSTCLR
        assert_eq!(scb.read_register(0x04) & (1 << 25), 0, "PENDSTCLR reads 0");
        assert_eq!(scb.read_register(0x04) & (1 << 26), 0, "SysTick cleared");
    }
}
