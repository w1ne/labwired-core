// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::bus::SystemBus;
use crate::decoder::arm::{decode_thumb_16, decode_thumb_32, Instruction};
use crate::fault_verdict::{FaultCapture, FaultEntry, FaultRegs, LockupEntry, StackedFrame};
use crate::peripherals::armv8m_mpu::{CTRL_HFNMIENA, PERM_EXEC, PERM_READ, PERM_WRITE};
use crate::peripherals::scb::{
    ScbFaultState, CFSR_BFSR_BFARVALID, CFSR_BFSR_IBUSERR, CFSR_BFSR_PRECISERR,
    CFSR_MMFSR_DACCVIOL, CFSR_MMFSR_IACCVIOL, CFSR_MMFSR_MMARVALID, CFSR_UFSR_DIVBYZERO,
    CFSR_UFSR_NOCP, CFSR_UFSR_UNDEFINSTR, HFSR_FORCED, SHCSR_BUSFAULTENA, SHCSR_MEMFAULTENA,
    SHCSR_USGFAULTENA,
};
use crate::{Bus, Cpu, SimResult, SimulationConfig, SimulationError, SimulationObserver};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const XPSR_STACK_ALIGN: u32 = 1 << 9;
use std::sync::Arc;

/// `step_execute`'s instruction match arm bodies, one method per arm, grouped
/// by instruction class. The single dispatch `match instruction` stays in
/// `step_execute`; each arm calls one `exec_*` method. `#[path]` keeps the
/// submodules inside this file's directory without moving the crate path.
#[path = "cortex_m/exec/mod.rs"]
mod exec;

#[path = "cortex_m/semihost.rs"]
pub mod semihost;

#[path = "cortex_m/poll_loop.rs"]
mod poll_loop;

#[path = "cortex_m/rp2040_rom_hle.rs"]
mod rp2040_rom_hle;
#[path = "cortex_m/rp2350_dcp.rs"]
pub mod rp2350_dcp;
#[path = "cortex_m/rp2350_gpioc.rs"]
pub mod rp2350_gpioc;

/// How an executed arm advances PC relative to the decoded default. Returned
/// by every `exec_*` method instead of mutating a `&mut` out-parameter: the
/// hot `Keep` case costs nothing once the method is inlined.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(in crate::cpu::cortex_m) enum PcAdvance {
    /// Leave `pc_increment` at its decoded value (the common 16-bit case).
    Keep,
    /// The arm set `self.pc` itself; add nothing.
    Zero,
    /// Advance past a 32-bit instruction.
    Add4,
}

impl PcAdvance {
    #[inline(always)]
    fn apply(self, current: u32) -> u32 {
        match self {
            PcAdvance::Keep => current,
            PcAdvance::Zero => 0,
            PcAdvance::Add4 => 4,
        }
    }
}

/// `LABWIRED_TRACE_INSN` / `LABWIRED_TRACE_EXC` are developer trace gates read
/// once per process. They used to be `std::env::var` calls evaluated on EVERY
/// retired instruction, which cost ~830 host instructions per simulated one
/// (environ walk + strncmp). Hoisted into `OnceLock` so the hot path pays a
/// single atomic load.
fn trace_insn_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LABWIRED_TRACE_INSN").is_ok())
}

fn trace_exc_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LABWIRED_TRACE_EXC").is_ok())
}

#[derive(Debug, Clone, Copy)]
pub struct DecodeCacheEntry {
    pub tag: u32,
    pub instruction: Instruction,
    pub opcode: u32,
    pub pc_increment: u8,
    pub cycles: u32,
}

/// Field of each register number `read_reg`/`write_reg` accept (R0-R12,
/// SP, LR, PC, then xPSR as 16). Indexing beats the 17-way branch the
/// match compiled to: these run several times per interpreted instruction
/// with an operand-dependent register number.
const REG_FIELD_OFFSETS: [usize; 17] = [
    std::mem::offset_of!(CortexM, r0),
    std::mem::offset_of!(CortexM, r1),
    std::mem::offset_of!(CortexM, r2),
    std::mem::offset_of!(CortexM, r3),
    std::mem::offset_of!(CortexM, r4),
    std::mem::offset_of!(CortexM, r5),
    std::mem::offset_of!(CortexM, r6),
    std::mem::offset_of!(CortexM, r7),
    std::mem::offset_of!(CortexM, r8),
    std::mem::offset_of!(CortexM, r9),
    std::mem::offset_of!(CortexM, r10),
    std::mem::offset_of!(CortexM, r11),
    std::mem::offset_of!(CortexM, r12),
    std::mem::offset_of!(CortexM, sp),
    std::mem::offset_of!(CortexM, lr),
    std::mem::offset_of!(CortexM, pc),
    std::mem::offset_of!(CortexM, xpsr),
];

const T16_FAST_BLOCK_MAX: usize = 16;
/// Decode-cache slots on either side of a PC whose contents can change that
/// PC's block discovery: the backward search starts at most
/// `T16_FAST_BLOCK_MAX - 1` halfwords behind it and each candidate scans at
/// most that many halfwords forward.
const T16_DISCOVERY_REACH: usize = T16_FAST_BLOCK_MAX - 1;

#[derive(Debug, Clone, Copy)]
struct T16FastBlock {
    start: u32,
    end: u32,
    len: u8,
    ops: [Instruction; T16_FAST_BLOCK_MAX],
}

#[derive(Debug)]
pub struct CortexM {
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r4: u32,
    pub r5: u32,
    pub r6: u32,
    pub r7: u32,
    pub r8: u32,
    pub r9: u32,
    pub r10: u32,
    pub r11: u32,
    pub r12: u32,
    pub sp: u32, // R13 — the *active* stack pointer (live R13).
    /// Banked Main / Process stack pointers (ARMv7-M). `sp` is always the
    /// live copy of whichever bank is currently selected; the OTHER bank is
    /// held here. Handler mode always uses MSP; Thread mode uses MSP or PSP
    /// per `CONTROL.SPSEL`. The active bank's stored field is treated as
    /// stale — `sp` is authoritative for it until the next stack switch.
    pub msp: u32,
    pub psp: u32,
    /// CONTROL register. SPSEL (bit 1), nPRIV (bit 0), and FPCA (bit 2) are
    /// modelled when their corresponding core features are present.
    pub control: u32,
    pub lr: u32, // R14
    pub pc: u32, // R15
    pub xpsr: u32,
    /// Pending-exception bitmask, 8x64 = exceptions 0..511. This covers the
    /// ARMv8-M maximum of 496 external interrupts (exception numbers 16..511).
    pub pending_exceptions: [u64; 8],
    pub primask: bool, // Interrupt mask (true = disabled)
    /// FAULTMASK: when set, masks every exception except NMI (it raises the
    /// effective priority to -1). Set by `CPSID f` / `MSR FAULTMASK`, cleared by
    /// `CPSIE f` and automatically on exception return (except return from NMI).
    /// Zephyr's fault path toggles it; an unmodelled `CPS f` decoded as Unknown.
    pub faultmask: bool,
    /// BASEPRI: when non-zero, masks any exception whose priority value is
    /// numerically >= basepri (i.e. equal or lower priority). Zephyr's Cortex-M
    /// critical sections raise BASEPRI to block the scheduler/timer IRQs; an
    /// unmodelled BASEPRI let those fire mid-critical-section and corrupt kernel
    /// state. NMI/HardFault (negative priority) are never masked by it.
    pub basepri: u8,
    pub vtor: Arc<AtomicU32>, // Shared Vector Table Offset Register
    pub it_state: u8,         // Thumb IT block state
    /// Currently active exception number (0 = thread mode). Used to prevent re-entry
    /// of the same or lower-priority exception while one is already being serviced.
    pub active_exception: u32,
    /// Exceptions active now, the preempted ones included. ICSR.RETTOBASE reads
    /// 1 while this is 1.
    active_depth: u32,
    /// Shared with SCB peripheral: live mirror of `active_exception` so
    /// firmware reading ICSR.VECTACTIVE sees the currently-handling
    /// exception. cortex-m-rt's DefaultHandler depends on this to
    /// route to the right IRQ branch.
    pub vectactive: Arc<AtomicU32>,
    /// Shared with SCB: SHPR1 (MemManage/BusFault/UsageFault priority).
    /// Used by `exception_priority` so dispatch honours real ARM priority
    /// rules rather than picking by exception number.
    pub shpr1: Arc<AtomicU32>,
    /// Shared with SCB: SHPR2 (SVCall priority byte 3).
    pub shpr2: Arc<AtomicU32>,
    /// Shared with SCB: SHPR3 (PendSV byte 2, SysTick byte 3). FreeRTOS
    /// sets PendSV to 0xFF (lowest), which lets the SysTick handler set
    /// PENDSVSET and only have it dispatch on return-to-thread — the
    /// load-bearing semantics for context switching.
    pub shpr3: Arc<AtomicU32>,
    /// Live ICSR.PENDSTSET mirror shared with the SCB. The timer's exception
    /// pending state lives in this CPU, while ICSR is served by the SCB.
    pub systick_pending_live: Arc<AtomicBool>,
    /// Live ICSR.PENDSVSET mirror shared with the SCB. Once the SCB hands
    /// PendSV to the CPU's arbitration bitmap, ICSR must continue to report it
    /// pending until exception entry or an explicit clear.
    pub pendsv_pending_live: Arc<AtomicBool>,
    /// Shared AIRCR.PRIGROUP. Priority-group bits gate preemption while
    /// subpriority bits only order simultaneous pending exceptions. Baseline
    /// cores report PRIGROUP as reserved and use all priority bits for groups.
    pub priority_group: Arc<AtomicU32>,
    /// Shared NVIC state for IRQ priority lookups via IPR.
    pub nvic_state: Option<Arc<crate::peripherals::nvic::NvicState>>,
    /// Shared with SCB: AIRCR.SYSRESETREQ latched by firmware. `step_batch`
    /// polls it after each retired instruction and ends the batch, so the
    /// machine drains the reset (`Machine::drain_scb_reset_request`) at the
    /// same committed boundary a one-instruction quantum would have stopped
    /// at — without pinning the quantum to 1 for the life of the bus.
    /// `None` on hand-built buses that never went through `configure_cortex_m`;
    /// those keep the legacy behaviour of their caller.
    pub sysreset_signal: Option<Arc<AtomicBool>>,
    pub debug_halt: Option<Arc<crate::peripherals::scs_debug::DebugHaltState>>,
    /// Shared with the SCB: the ARMv7-M fault register file (SHCSR/CFSR/HFSR/
    /// BFAR) plus the master `enabled` switch for fault escalation.
    ///
    /// `None` on hand-built cores that never went through `configure_cortex_m`
    /// — no SCB means no fault registers to report through, so those keep the
    /// #880 abort contract unconditionally. See [`ScbFaultState`].
    pub faults: Option<Arc<ScbFaultState>>,
    /// Shared with a `cortex_m_fpu` block: FPCCR/FPCAR/FPDSCR. `Some` makes
    /// the core track CONTROL.FPCA and stack extended (FP) exception frames;
    /// `None` (cores without the FP extension, hand-built buses) keeps the
    /// basic 8-word frame and a CONTROL with only nPRIV/SPSEL.
    /// See [`crate::peripherals::cortex_m_fpu`].
    pub fp_ctx: Option<Arc<crate::peripherals::cortex_m_fpu::FpContextState>>,
    /// Shared SCB.CPACR state when the chip declares an FP extension.
    pub cpacr: Option<Arc<AtomicU32>>,
    /// Shared with an `armv8m_mpu` block: the PMSAv8 region file TT reports
    /// from. `None`: TT reports no MPU region.
    pub mpu_v8: Option<Arc<crate::peripherals::armv8m_mpu::MpuV8State>>,
    /// Only actual instruction or data transfers latch BusFault. Stacking,
    /// vector-table and speculative reads have separate contracts.
    pending_bus_fault: Option<AccessCause>,
    /// Set when the Armv8-M MPU denied an access (`mpu_allows`), so
    /// `step_internal` raises MemManage instead of BusFault. Only ever
    /// written on the error path.
    pending_mem_manage: Option<AccessCause>,
    /// Two data spans (e.g. flash constants and SRAM) and one fetch span, reused while
    /// the address stays in its span and the MPU generation and privilege are
    /// unchanged. Derived state: never snapshotted.
    mpu_data_span: MpuSpanCache,
    mpu_previous_data: MpuSpanCache,
    mpu_fetch_span: MpuSpanCache,
    /// Set when decode reached an instruction this model does not implement, so
    /// `step_internal` can raise UsageFault instead of returning the bare
    /// `DecodeError`.
    ///
    /// Separate from `pending_bus_fault` because the two escalate differently:
    /// a data fault names an address and targets BusFault, an undefined
    /// instruction names none and targets UsageFault. Only ever written on the
    /// error path.
    pending_undef_instruction: bool,
    /// Set by SDIV/UDIV when the divisor is zero and `CCR.DIV_0_TRP` is set,
    /// so `step_internal` raises UsageFault(DIVBYZERO). Only ever written on
    /// the error path.
    pending_div0: bool,
    /// Set when an FP instruction is denied by CPACR (or the core has no FPU).
    pending_nocp: bool,
    /// The first fault-handler entry (HardFault/MemManage/BusFault/UsageFault)
    /// since reset: the stacked frame and EXC_RETURN, for the fault verdict.
    /// Written once, on the exception-entry path, only for exceptions 3..=6.
    fault_entry: Option<FaultEntry>,
    /// The SCB fault status registers as they were at `fault_entry`. A
    /// handler that acknowledges the fault clears CFSR/HFSR; the verdict must
    /// still name the cause.
    fault_entry_regs: FaultRegs,
    /// Set when a fault could not be taken at all (LOCKUP, B1.5.15).
    lockup: Option<LockupEntry>,
    /// Set by `exception_return`: ITSTATE was just reloaded from the stacked
    /// xPSR, so the instruction that performed the return (itself possibly
    /// the last instruction of an IT block, e.g. `it cc; ldmcc sp!, {..pc}`)
    /// must not advance it. Advancing would skip one THEN/ELSE slot of the
    /// interrupted block. Cleared at the start of each IT-block instruction
    /// (the only ones that read it), not on every step: the single-step
    /// loop pays for every store here.
    it_state_restored: bool,
    decode_cache: Box<[Option<DecodeCacheEntry>; 4096]>,
    decode_generation: u64,
    /// Loop-head detection and the last proven fixed-point poll loop
    /// (`poll_loop.rs`).
    poll: poll_loop::PollDetector,
    /// `(head, device accesses)` the last time the batch loop met a poll-loop
    /// anchor at `head`, for the four most recent heads (a loop with calls
    /// in it has several). See [`Self::anchor_may_skip`].
    anchor_device_marks: [(u32, u64); 4],
    // Shape-only rejection memo, one slot per decode-cache slot. Each half
    // holds `pc | 1` of a PC whose decoded neighbourhood was rejected:
    // `.0` by generic block discovery, `.1` by every fixed-pattern runner
    // (self-branch, countdown, store-spin, RAM loop). Both read only the
    // decode-cache slots within `T16_DISCOVERY_REACH` of the PC's slot, so an
    // insert clears exactly the memo slots that reach it (see
    // `insert_decoded_entry`); unrelated decodes leave a rejection valid.
    // Register-dependent execution failures MUST NOT be recorded here.
    t16_discovery_misses: Box<[(u32, u32); 4096]>,
    /// Set by a fixed-pattern runner whose shape check admitted the current
    /// PC; its refusal after that point may depend on registers or the bus,
    /// so the PC is not memoized as a shape rejection.
    t16_pattern_admitted: bool,
    /// Last observer-free Thumb-1 RAM loop admitted by the generic block
    /// executor. This is derived execution state, never part of a snapshot.
    t16_fast_block: Option<T16FastBlock>,
    /// FPU single-precision register file (VFPv4 single — S0..S31).
    /// Each S register is the IEEE-754 binary32 bit pattern; reads via
    /// `f32::from_bits` and writes via `f32::to_bits`. Double-precision
    /// (D0..D15 = pairs of S regs) is NOT modelled; firmware compiled for
    /// `-mfpu=fpv4-sp-d16` only emits single-precision ops anyway.
    pub fpu_s: [u32; 32],
    /// FPSCR, the VFP status/control register. Only the two mode bits that
    /// change arithmetic results are modeled: FZ (bit 24) and DN (bit 25).
    /// Everything else — exception-enable bits, cumulative flags, rounding
    /// mode — is stored as written by VMSR but not updated by VFP ops. NZCV
    /// (bits 31:28) is set by VCMP/VCMPE and read by VMRS. Reset value 0, so
    /// a core that never touches FPSCR keeps the plain IEEE-754 results.
    pub fpscr: u32,
    /// True while the core is suspended in WFI sleep. Set by the `Wfi`
    /// executor when no wake-up event is pending, cleared at the top of every
    /// `step_internal`. Gates idle fast-forward; transient (not snapshotted),
    /// mirroring the RISC-V `waiting_for_interrupt` flag.
    sleeping: bool,
    waiting_for_event: bool,
    event_register: bool,
    /// Local exclusive monitor (all widths): address, width and value
    /// observed by any load-exclusive (LDREX{,B,H} / LDAEX{,B,H}). Comparing
    /// the value at STREX{,B,H} / STLEX{,B,H}
    /// conservatively detects conflicting bus writes without requiring every
    /// bus implementation to expose epochs; an external write of the same
    /// value is therefore indistinguishable. A store whose width differs from
    /// the reservation's fails (the architecture leaves that case
    /// IMPLEMENTATION DEFINED; failing is always safe for a retry loop).
    exclusive_subword: Option<(u32, AccessWidth, u32)>,
    /// Latched by semihosting `SYS_EXIT`. Taken once by `take_firmware_exit`.
    /// Not snapshotted: the advance loop drains it at the next instruction boundary.
    firmware_exit: Option<u32>,
    /// Cached `LABWIRED_TRACE_INSN` verdict, read once at construction rather
    /// than through `trace_insn_enabled()`'s `OnceLock::get_or_init` on every
    /// retired instruction. The `OnceLock` was already a fix for a prior
    /// `std::env::var`-per-step regression, but its own already-initialized
    /// fast path (an `Acquire` load through the lock's state machine plus the
    /// `Option`/branch around it) still cost ~9 Ir/instruction on the batched
    /// loop — this field is a plain `bool` already resident in the `CortexM`
    /// struct callers have just touched, so the check is a single load with
    /// no atomic and no OnceLock machinery in the hot path.
    trace_insn: bool,
    /// Opt-in Thumb-2 wasm-JIT fast path. Synced from
    /// [`crate::SimulationConfig::cortex_m_jit_enabled`] on each `step_batch`
    /// entry. Off by default — the interpreter is the behavioral oracle.
    #[cfg(feature = "jit")]
    jit_enabled: bool,
    /// Lazily-created JIT engine. `None` until the first JIT-enabled batch.
    #[cfg(feature = "jit")]
    jit_engine: Option<crate::cpu::jit_framework::cortex_m::CortexMJitEngine>,
}

impl Default for CortexM {
    fn default() -> Self {
        Self {
            r0: 0,
            r1: 0,
            r2: 0,
            r3: 0,
            r4: 0,
            r5: 0,
            r6: 0,
            r7: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            sp: 0,
            msp: 0,
            psp: 0,
            control: 0,
            lr: 0,
            pc: 0,
            xpsr: 0x01000000, // Typical reset state (Thumb bit set)
            pending_exceptions: [0; 8],
            primask: false,
            faultmask: false,
            basepri: 0,
            vtor: Arc::new(AtomicU32::new(0)),
            it_state: 0,
            active_exception: 0,
            active_depth: 0,
            vectactive: Arc::new(AtomicU32::new(0)),
            shpr1: Arc::new(AtomicU32::new(0)),
            shpr2: Arc::new(AtomicU32::new(0)),
            shpr3: Arc::new(AtomicU32::new(0)),
            systick_pending_live: Arc::new(AtomicBool::new(false)),
            pendsv_pending_live: Arc::new(AtomicBool::new(false)),
            priority_group: Arc::new(AtomicU32::new(0)),
            nvic_state: None,
            sysreset_signal: None,
            debug_halt: None,
            faults: None,
            fp_ctx: None,
            cpacr: None,
            mpu_v8: None,
            pending_bus_fault: None,
            pending_mem_manage: None,
            mpu_data_span: MpuSpanCache::default(),
            mpu_previous_data: MpuSpanCache::default(),
            mpu_fetch_span: MpuSpanCache::default(),
            pending_undef_instruction: false,
            pending_div0: false,
            pending_nocp: false,
            fault_entry: None,
            fault_entry_regs: FaultRegs {
                hfsr: 0,
                cfsr: 0,
                mmfar: 0,
                bfar: 0,
            },
            lockup: None,
            it_state_restored: false,
            decode_cache: Box::new([None; 4096]),
            decode_generation: 1,
            poll: poll_loop::PollDetector::default(),
            anchor_device_marks: [(u32::MAX, 0); 4],
            t16_discovery_misses: Box::new([(0, 0); 4096]),
            t16_pattern_admitted: false,
            t16_fast_block: None,
            fpu_s: [0u32; 32],
            fpscr: 0,
            sleeping: false,
            waiting_for_event: false,
            event_register: false,
            exclusive_subword: None,
            firmware_exit: None,
            trace_insn: trace_insn_enabled(),
            #[cfg(feature = "jit")]
            jit_enabled: false,
            #[cfg(feature = "jit")]
            jit_engine: None,
        }
    }
}

/// FPSCR bit 24 — Flush-to-Zero. Denormal inputs are replaced by a zero of
/// the same sign before the operation and denormal results after it, matching
/// ARMv7-M VFPv4.
pub const FPSCR_FZ: u32 = 1 << 24;
/// FPSCR bit 25 — Default NaN. Every NaN result becomes [`VFP_DEFAULT_NAN`],
/// discarding whatever payload the host FPU produced.
pub const FPSCR_DN: u32 = 1 << 25;

/// FPSCR bits an ARMv7-M VMSR can write (ARMv7-M ARM, "Floating-point
/// Status and Control Register, FPSCR"): N Z C V [31:28],
/// AHP [26], DN [25], FZ [24], RMode [23:22], IDC [7], IXC/UFC/OFC/DZC/IOC
/// [4:0]. Everything else is RES0. Only NZCV, DN and FZ change behaviour
/// in this core; the rest is stored so a VMRS reads back what was written.
pub const FPSCR_WRITABLE_MASK: u32 = 0xF7C0_009F;
/// FPSCR condition flags N Z C V, bits [31:28].
pub const FPSCR_NZCV_MASK: u32 = 0xF000_0000;

/// FPSCR.NZCV produced by VCMP/VCMPE.F32 (ARMv7-M ARM pseudocode FPCompare):
/// equal `0110`, less than `1000`, greater than `0010`, unordered (either
/// operand NaN) `0011`. Returned already shifted into bits [31:28].
///
/// With FPSCR.FZ set, denormal operands compare as a zero of the same sign
/// (so +denormal == -0.0). The cumulative exception flags (IOC for VCMPE on
/// any NaN, VCMP on a signalling NaN) are not raised: this core models none
/// of the cumulative flags.
pub fn vfp_compare_nzcv(a_bits: u32, b_bits: u32, fpscr: u32) -> u32 {
    let (a_bits, b_bits) = if fpscr & FPSCR_FZ != 0 {
        (vfp_flush_to_zero(a_bits), vfp_flush_to_zero(b_bits))
    } else {
        (a_bits, b_bits)
    };
    let nzcv: u32 = if vfp_is_nan(a_bits) || vfp_is_nan(b_bits) {
        0b0011
    } else {
        let (a, b) = (f32::from_bits(a_bits), f32::from_bits(b_bits));
        if a == b {
            0b0110
        } else if a < b {
            0b1000
        } else {
            0b0010
        }
    };
    nzcv << 28
}

/// The ARM default NaN: quiet, sign clear, zero payload.
pub const VFP_DEFAULT_NAN: u32 = 0x7FC0_0000;

/// Quiet bit of a binary32 NaN.
const F32_QUIET_BIT: u32 = 0x0040_0000;
/// Exponent field of a binary32.
const F32_EXP_MASK: u32 = 0x7F80_0000;
/// Mantissa field of a binary32.
const F32_MANT_MASK: u32 = 0x007F_FFFF;
/// Sign bit of a binary32.
const F32_SIGN_BIT: u32 = 0x8000_0000;

/// True for a binary32 NaN (exponent all ones, non-zero mantissa).
#[inline]
pub fn vfp_is_nan(bits: u32) -> bool {
    (bits & F32_EXP_MASK) == F32_EXP_MASK && (bits & F32_MANT_MASK) != 0
}

/// True for a binary32 denormal (exponent zero, non-zero mantissa).
#[inline]
pub fn vfp_is_denormal(bits: u32) -> bool {
    (bits & F32_EXP_MASK) == 0 && (bits & F32_MANT_MASK) != 0
}

/// Flush-to-Zero one operand or result: a denormal becomes a zero carrying
/// the original sign, everything else passes through untouched (NaNs included
/// — an all-ones exponent is never denormal).
#[inline]
pub fn vfp_flush_to_zero(bits: u32) -> u32 {
    if vfp_is_denormal(bits) {
        bits & F32_SIGN_BIT
    } else {
        bits
    }
}

/// Deterministic NaN rule applied to a raw arithmetic result.
///
/// The arithmetic itself only decides *whether* the result is NaN — which
/// payload a native FPU invents (x86 SSE returns a quieted input, wasm f32
/// payloads are not specified) is discarded here:
///
/// * FPSCR.DN set → the ARM default NaN, payload ignored.
/// * otherwise the first NaN operand (a, then b) quieted by setting its
///   quiet bit; sign and payload are preserved.
/// * otherwise — an invalid operation with no NaN input, e.g. `0 * inf` or
///   `inf - inf` — the default quiet NaN.
///
/// This is what makes JIT and interpreter byte-identical for NaN results:
/// both lanes call this same integer rule.
#[inline]
pub fn vfp_canonical_nan(result: u32, a: u32, b: u32, fpscr: u32) -> u32 {
    if !vfp_is_nan(result) {
        return result;
    }
    if fpscr & FPSCR_DN != 0 {
        return VFP_DEFAULT_NAN;
    }
    let first = if vfp_is_nan(a) {
        a
    } else if vfp_is_nan(b) {
        b
    } else {
        return VFP_DEFAULT_NAN;
    };
    first | F32_QUIET_BIT
}

/// Which single-precision operation [`vfp_binop`] evaluates. The numeric
/// discriminants are the wire codes of the `vfp.binop` host import; keep them
/// in sync with `emit`'s `VFP_OP_*` constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfpBinOp {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
}

impl VfpBinOp {
    /// Decode a host-import wire code (only the compiled lane needs this).
    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Add),
            1 => Some(Self::Sub),
            2 => Some(Self::Mul),
            3 => Some(Self::Div),
            _ => None,
        }
    }

    #[inline]
    fn eval(self, a: f32, b: f32) -> f32 {
        match self {
            Self::Add => a + b,
            Self::Sub => a - b,
            Self::Mul => a * b,
            Self::Div => a / b,
        }
    }
}

/// VSQRT.F32 under FPSCR.FZ/DN (ARMv7-M ARM pseudocode FPSqrt): a NaN
/// operand propagates quieted (or as the default NaN under DN), a negative
/// non-zero operand gives the default NaN, `sqrt(-0.0) = -0.0`. The square
/// root itself is IEEE-754 correctly rounded on every host, as on silicon.
pub fn vfp_sqrt(a_bits: u32, fpscr: u32) -> u32 {
    let fz = fpscr & FPSCR_FZ != 0;
    let a = if fz {
        vfp_flush_to_zero(a_bits)
    } else {
        a_bits
    };
    let result = f32::from_bits(a).sqrt().to_bits();
    let result = vfp_canonical_nan(result, a, a, fpscr);
    if fz {
        vfp_flush_to_zero(result)
    } else {
        result
    }
}

/// Evaluate one VFP single-precision binop under FPSCR.FZ/DN.
///
/// The arithmetic is the plain Rust `f32` op — identical bits to the wasm
/// `f32` op for every finite result — and the FPSCR modes are applied as
/// integer post-processing so the result no longer depends on host NaN
/// behavior. This is the single source of truth for both the interpreter and
/// the compiled lane's `vfp.binop` host import.
pub fn vfp_binop(op: VfpBinOp, a_bits: u32, b_bits: u32, fpscr: u32) -> u32 {
    let fz = fpscr & FPSCR_FZ != 0;
    let a = if fz {
        vfp_flush_to_zero(a_bits)
    } else {
        a_bits
    };
    let b = if fz {
        vfp_flush_to_zero(b_bits)
    } else {
        b_bits
    };
    let result = op.eval(f32::from_bits(a), f32::from_bits(b)).to_bits();
    let result = vfp_canonical_nan(result, a, b, fpscr);
    if fz {
        vfp_flush_to_zero(result)
    } else {
        result
    }
}

/// Evaluate one VFP fused multiply-add form under FPSCR.FZ/DN, preserving the
/// interpreter's existing expression shapes:
/// `a.mul_add(b, c)`, `(-a).mul_add(b, c)`, `a.mul_add(b, -c)`,
/// `(-a).mul_add(b, -c)` selected by `neg_a` / `neg_c`.
///
/// The operand scan for NaN propagation stays `(a, b, c)` in source order;
/// the addend is never first. FMA forms are interpreter-only today (the JIT
/// does not compile them), so this is fidelity, not a differential fix.
pub fn vfp_fma(a_bits: u32, b_bits: u32, c_bits: u32, neg_a: bool, neg_c: bool, fpscr: u32) -> u32 {
    let fz = fpscr & FPSCR_FZ != 0;
    let a = if fz {
        vfp_flush_to_zero(a_bits)
    } else {
        a_bits
    };
    let b = if fz {
        vfp_flush_to_zero(b_bits)
    } else {
        b_bits
    };
    let c = if fz {
        vfp_flush_to_zero(c_bits)
    } else {
        c_bits
    };
    let fa = f32::from_bits(a);
    let fb = f32::from_bits(b);
    let fc = f32::from_bits(c);
    let result = if neg_a {
        (-fa).mul_add(fb, if neg_c { -fc } else { fc })
    } else {
        fa.mul_add(fb, if neg_c { -fc } else { fc })
    }
    .to_bits();
    let result = vfp_canonical_nan(result, a, if vfp_is_nan(b) { b } else { c }, fpscr);
    if fz {
        vfp_flush_to_zero(result)
    } else {
        result
    }
}

/// Access type shared by MemManage and BusFault (ARMv7-M ARM B3.2.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccessCause {
    /// A data fault also records its address.
    Data(u32),
    /// An instruction fetch leaves the address register unchanged.
    Fetch,
}

/// Bit n set: the default memory map's 512 MiB block n is execute-never
/// (ARMv8-M B3.1: Peripheral 0x4000_0000, Device 0xA000_0000-0xDFFF_FFFF and
/// System 0xE000_0000+). The MPU-off fetch check in
/// [`CortexM::mpu_allows`]; `armv8m_mpu::default_perms` is the same table.
const DEFAULT_MAP_XN_BLOCKS: u32 = 0b1110_0100;

/// One cached [`crate::peripherals::armv8m_mpu::MpuSpan`]; `generation` 0
/// is "empty" (the MPU's counter starts at 1).
#[derive(Debug, Clone, Copy, Default)]
struct MpuSpanCache {
    generation: u32,
    privileged: bool,
    lo: u32,
    hi: u32,
    perms: u8,
}

impl MpuSpanCache {
    #[inline(always)]
    fn matches(&self, addr: u32, generation: u32, privileged: bool) -> bool {
        self.generation == generation
            && self.privileged == privileged
            && addr >= self.lo
            && addr <= self.hi
    }
}

impl CortexM {
    #[inline(always)]
    fn cached_t16(&self, pc: u32) -> Option<u16> {
        let entry = self.decode_cache[((pc >> 1) & 0x0fff) as usize].as_ref()?;
        (entry.tag == pc && entry.pc_increment == 2).then_some(entry.opcode as u16)
    }

    /// Select only fast paths whose existing entry opcode admits this PC.
    /// This is a read-only dispatch filter, not loop admission: each selected
    /// executor still validates its complete shape and current addresses.
    /// Cold/collided/wide entries simply use the ordinary interpreter. The
    /// caller retains the observer/debug/IRQ/IT and scheduler-budget guards.
    #[inline(always)]
    fn run_t16_cached_fast_paths(&mut self, bus: &mut SystemBus, max_count: u32) -> u32 {
        let Some(op) = self.cached_t16(self.pc) else {
            return 0;
        };
        // The fixed-pattern runners below refuse most PCs on their decoded
        // shape alone (four or more tagged cache reads each for every LDR,
        // STR and ADDS). Once all of them have refused a PC's neighbourhood,
        // only the generic block runner can still take it.
        if self.t16_patterns_rejected(self.pc) {
            let fast = self.run_t16_fast_block(bus, max_count);
            #[cfg(target_arch = "wasm32")]
            if fast == 0 {
                return self.run_t16_cached_run(bus, max_count);
            }
            return fast;
        }
        self.t16_pattern_admitted = false;
        let mut fast = 0;
        if op & 0xf800 == 0xe000 {
            fast = self.run_t16_self_branch(max_count);
        }
        if fast == 0 && op & 0xf8ff == 0x3801 {
            fast = self.run_t16_countdown(max_count);
        }
        if fast == 0
            && (op & 0xf800 == 0x9000
                || op & 0xff78 == 0x4668
                || op & 0xfe00 == 0x1c00
                || op & 0xf800 == 0xe000)
        {
            fast = self.run_t16_store_spin(bus, max_count);
        }
        if fast == 0 && matches!(op & 0xf800, 0x3000 | 0x6000 | 0x6800 | 0xe000) {
            fast = self.run_t16_ram_fast(bus, max_count, true);
        }
        // A zero budget makes every runner refuse before its shape check.
        if fast == 0 && !self.t16_pattern_admitted && max_count > 0 {
            let slot = ((self.pc >> 1) & 0x0fff) as usize;
            self.t16_discovery_misses[slot].1 = self.pc | 1;
        }
        if fast == 0 {
            fast = self.run_t16_fast_block(bus, max_count);
        }
        // A straight-line cached instruction need not form a backward loop.
        // WASM can reuse the same checked executor for a bounded run instead
        // of entering the large interpreter. Native dispatch stays unchanged.
        #[cfg(target_arch = "wasm32")]
        if fast == 0 {
            fast = self.run_t16_cached_run(bus, max_count);
        }
        fast
    }

    /// Caller retains observer/debug/IRQ/IT/trace/tap and scheduler guards.
    /// Execute at most 16 tagged T16 instructions using the existing block
    /// executor. RAM addresses remain live; MMIO/unmapped/unsupported accesses
    /// stop before retirement and take the ordinary interpreter path. Recheck
    /// each live PC/tag/width, including after branches; never exceed the
    /// caller's scheduler-bounded budget. No MMIO occurs within the run, so the
    /// caller's existing aggregate cycle update precedes the next MMIO access.
    /// Compile the same primitive in host unit tests for reference comparison.
    #[cfg(any(target_arch = "wasm32", test))]
    #[inline(never)]
    fn run_t16_cached_run(&mut self, bus: &mut SystemBus, max_count: u32) -> u32 {
        if max_count == 0 || self.sleeping || self.waiting_for_event {
            return 0;
        }
        let mut retired = 0;
        while retired < max_count.min(16) {
            let Some(entry) = self.decode_cache[((self.pc >> 1) & 0x0fff) as usize].as_ref() else {
                break;
            };
            if entry.tag != self.pc || entry.pc_increment != 2 {
                break;
            }
            let instruction = entry.instruction;
            if !self.execute_t16_fast_op(bus, instruction) {
                break;
            }
            retired += 1;
        }
        retired
    }

    /// Retire an unconditional Thumb branch to itself in one scheduler-bounded
    /// chunk. Idle firmware commonly ends in `b .`; executing that instruction
    /// through the full decoder for every guest cycle needlessly makes an idle
    /// MCU slower than real time. The caller already bounds `max_count` at the
    /// next scheduler/peripheral observation point and excludes pending
    /// exceptions, debug halt, IT state, observers, and logic taps.
    #[inline(always)]
    fn run_t16_self_branch(&mut self, max_count: u32) -> u32 {
        if max_count == 0 {
            return 0;
        }
        let Some(op) = self.cached_t16(self.pc) else {
            return 0;
        };
        if op & 0xf800 != 0xe000 {
            return 0;
        }
        // B <label>: target = PC + 4 + SignExtend(imm11:'0').
        let offset = (((i32::from(op & 0x07ff)) << 21) >> 20) as u32;
        let target = self.pc.wrapping_add(4).wrapping_add(offset);
        if target == self.pc {
            self.t16_pattern_admitted = true;
            max_count
        } else {
            0
        }
    }

    /// Exact scheduler-bounded retirement of SUBS Rd,#1; BNE back to SUBS.
    /// Only a SUBS entry is admitted. The caller supplies the same observer,
    /// debug, IRQ, IT-state and scheduler guards as the other T16 fast paths.
    #[inline(always)]
    fn run_t16_countdown(&mut self, max_count: u32) -> u32 {
        if max_count == 0 {
            return 0;
        }
        let start = self.pc;
        let Some(sub) = self.cached_t16(start) else {
            return 0;
        };
        if sub & 0xf8ff != 0x3801 || self.cached_t16(start.wrapping_add(2)) != Some(0xd1fd) {
            return 0;
        }
        self.t16_pattern_admitted = true;
        let rd = ((sub >> 8) & 7) as u8;
        let initial = self.read_reg(rd);
        // Zero is NOT a zero-trip loop: SUBS wraps to u32::MAX and would
        // reach zero only after 2^32 pairs, beyond any u32 retirement budget.
        let pairs_to_exit = if initial == 0 {
            1u64 << 32
        } else {
            u64::from(initial)
        };
        let pairs = u64::from(max_count / 2).min(pairs_to_exit) as u32;
        let mut retired = pairs * 2;
        let mut value = initial.wrapping_sub(pairs);
        if pairs != 0 {
            let (result, carry, overflow) = sub_with_flags(value.wrapping_add(1), 1);
            self.write_reg(rd, result);
            self.update_nzcv(result, carry, overflow);
            if value == 0 {
                self.pc = start.wrapping_add(4); // Last BNE was not taken.
                return retired;
            }
        }
        if retired < max_count {
            let (result, carry, overflow) = sub_with_flags(value, 1);
            value = result;
            self.write_reg(rd, value);
            self.update_nzcv(value, carry, overflow);
            self.pc = start.wrapping_add(2); // Odd budget: BNE not retired yet.
            retired += 1;
        }
        retired
    }

    #[inline(always)]
    fn fetch_t16_fast(
        &mut self,
        bus: &mut SystemBus,
        pc: u32,
        decode_cache_enabled: bool,
    ) -> Option<u16> {
        let cache_idx = ((pc >> 1) & 0x0fff) as usize;
        if decode_cache_enabled {
            if let Some(entry) = self.decode_cache[cache_idx] {
                if entry.tag == pc && entry.pc_increment == 2 {
                    return Some(entry.opcode as u16);
                }
            }
        }

        let op = bus.flash.read_u16(u64::from(pc))?;
        bus.note_memory_read();
        if decode_cache_enabled {
            self.insert_decoded_entry(DecodeCacheEntry {
                tag: pc,
                instruction: decode_thumb_16(op),
                opcode: u32::from(op),
                pc_increment: 2,
                cycles: 1,
            });
        }
        Some(op)
    }

    /// Retire the common Thumb-1 RAM-loop instructions without entering the
    /// full multi-architecture bus/decoder path.
    ///
    /// This is deliberately a narrow, fallible fast path: instruction fetch
    /// must resolve directly to the primary flash image, data accesses must
    /// resolve directly to RAM, and callers must already have ruled out
    /// observers, pending exceptions, IT state, and an armed logic tap.  Any
    /// other instruction or address returns `false` before changing state and
    /// is executed by `step_internal` instead.
    #[inline(always)]
    fn try_step_t16_ram_fast(&mut self, bus: &mut SystemBus, decode_cache_enabled: bool) -> bool {
        let op = if let Some(op) = self.cached_t16(self.pc) {
            op
        } else {
            let Some(op) = bus.flash.read_u16(u64::from(self.pc)) else {
                return false;
            };
            if !matches!(op & 0xf800, 0x3000 | 0x6000 | 0x6800 | 0xe000) {
                return false;
            }
            // The direct read above is only a speculative admission check.
            // Unsupported (including 32-bit) encodings never poison the cache
            // before falling back.
            let Some(op) = self.fetch_t16_fast(bus, self.pc, decode_cache_enabled) else {
                return false;
            };
            op
        };

        match op & 0xf800 {
            0x3000 => {
                // ADDS Rd, #imm8
                let rd = ((op >> 8) & 7) as u8;
                let (result, carry, overflow) =
                    add_with_flags(self.read_reg(rd), u32::from(op & 0xff));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
                self.pc = self.pc.wrapping_add(2);
            }
            0x6000 => {
                // STR Rt, [Rn, #imm5*4]
                let rt = (op & 7) as u8;
                let rn = ((op >> 3) & 7) as u8;
                let addr = self
                    .read_reg(rn)
                    .wrapping_add(u32::from((op >> 6) & 0x1f) << 2);
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u32(u64::from(addr), self.read_reg(rt))
                {
                    return false;
                }
                bus.note_memory_write();
                self.pc = self.pc.wrapping_add(2);
            }
            0x6800 => {
                // LDR Rt, [Rn, #imm5*4]
                let rt = (op & 7) as u8;
                let rn = ((op >> 3) & 7) as u8;
                let addr = self
                    .read_reg(rn)
                    .wrapping_add(u32::from((op >> 6) & 0x1f) << 2);
                let Some(value) = bus.ram.read_u32(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, value);
                self.pc = self.pc.wrapping_add(2);
            }
            0xe000 => {
                // B <label>: SignExtend(imm11:'0', 32), relative to PC+4.
                let offset = (((i32::from(op & 0x07ff)) << 21) >> 20) as u32;
                self.pc = self.pc.wrapping_add(4).wrapping_add(offset);
            }
            _ => return false,
        }

        true
    }

    #[inline(always)]
    fn run_t16_ram_fast(
        &mut self,
        bus: &mut SystemBus,
        max_count: u32,
        decode_cache_enabled: bool,
    ) -> u32 {
        if !decode_cache_enabled || max_count == 0 {
            return 0;
        }

        // Admission is cache-only. Normal execution populates these entries
        // during the first trip around a loop; a non-matching hot loop then
        // pays a few cache reads, never repeated speculative flash reads.
        let Some(current) = self.cached_t16(self.pc) else {
            return 0;
        };
        let phase = match current & 0xf800 {
            0x3000 => 0,
            0x6000 => 1,
            0x6800 => 2,
            0xe000 => 3,
            _ => return 0,
        };
        let start = self.pc.wrapping_sub(phase * 2);
        let Some(add) = self.cached_t16(start) else {
            return 0;
        };
        let Some(store) = self.cached_t16(start.wrapping_add(2)) else {
            return 0;
        };
        let Some(load) = self.cached_t16(start.wrapping_add(4)) else {
            return 0;
        };
        let Some(branch) = self.cached_t16(start.wrapping_add(6)) else {
            return 0;
        };

        let add_rd = ((add >> 8) & 7) as u8;
        let store_rt = (store & 7) as u8;
        let store_rn = ((store >> 3) & 7) as u8;
        let load_rt = (load & 7) as u8;
        let load_rn = ((load >> 3) & 7) as u8;
        let store_imm = (store >> 6) & 0x1f;
        let load_imm = (load >> 6) & 0x1f;
        let branch_offset = (((i32::from(branch & 0x07ff)) << 21) >> 20) as u32;
        let branch_target = start.wrapping_add(10).wrapping_add(branch_offset);

        if add & 0xf800 != 0x3000
            || store & 0xf800 != 0x6000
            || load & 0xf800 != 0x6800
            || branch & 0xf800 != 0xe000
            || store_rt != add_rd
            || load_rn != store_rn
            || store_imm != load_imm
            || add_rd == store_rn
            || load_rt == add_rd
            || load_rt == store_rn
            || branch_target != start
        {
            return 0;
        }
        self.t16_pattern_admitted = true;

        // Finish the partial iteration at the front of a rotated batch, then
        // coalesce complete iterations from the canonical block start.
        let mut executed = 0;
        while self.pc != start && executed < max_count {
            if !self.try_step_t16_ram_fast(bus, true) {
                return executed;
            }
            executed += 1;
        }

        let remaining = max_count - executed;
        let iterations = remaining / 4;
        if iterations > 0 {
            let addr = self
                .read_reg(store_rn)
                .wrapping_add(u32::from(store_imm) << 2);
            // A non-Allow RAM policy must not commit through the closed-form
            // recurrence: refuse the fold and defer to the gated slow path.
            if bus.ram_cpu_writes_blocked(u64::from(addr)) {
                return executed;
            }
            if bus.ram.read_u32(u64::from(addr)).is_none() {
                return executed;
            }
            // SELF-MODIFYING CODE. This block lives in RAM and the loop writes
            // a word; if that word lands inside the four instructions being
            // coalesced, the guest is rewriting the code it is executing.
            // Hardware re-fetches every iteration, so the folded single write
            // below would be a different program. Refuse and let the
            // interpreter run it.
            //
            // Upstream reached the same conclusion for the RISC-V spin
            // recovery (23cce610, "invalidate restored code"): a hot-loop fast
            // path must not out-live the bytes it was decoded from.
            const BLOCK_BYTES: u32 = 4 * 2; // four 16-bit instructions
            let code_end = start.wrapping_add(BLOCK_BYTES);
            let store_end = addr.wrapping_add(4);
            if addr < code_end && start < store_end {
                return executed;
            }
            let imm = u32::from(add & 0xff);
            let before_last = self
                .read_reg(add_rd)
                .wrapping_add(imm.wrapping_mul(iterations - 1));
            let (result, carry, overflow) = add_with_flags(before_last, imm);
            self.write_reg(add_rd, result);
            self.update_nzcv(result, carry, overflow);
            let wrote = bus.ram.write_u32(u64::from(addr), result);
            debug_assert!(wrote);
            self.write_reg(load_rt, result);
            bus.note_memory_reads(u64::from(iterations));
            bus.note_memory_writes(u64::from(iterations));
            executed += iterations * 4;
        }
        while executed < max_count && self.try_step_t16_ram_fast(bus, true) {
            executed += 1;
        }
        executed
    }

    /// Fold rustc's current volatile-store spin loop:
    ///
    /// `STR Rt,[SP,#imm]; MOV Rd,SP; ADDS Rt,Rt,#imm3; B loop`.
    ///
    /// This is deliberately narrower than the generic T16 block runner.  The
    /// latter preserves arbitrary blocks by executing one decoded operation at
    /// a time; doing that for this four-instruction loop cost ~47 host
    /// instructions per guest instruction and left high-clock M7 parts below
    /// real time.  Here all complete iterations have one closed-form result.
    /// Partial iterations at either end are still applied exactly, so a
    /// scheduler boundary may enter at any of the four instructions.
    #[inline(always)]
    fn run_t16_store_spin(&mut self, bus: &mut SystemBus, max_count: u32) -> u32 {
        if max_count == 0 {
            return 0;
        }

        let Some(current) = self.cached_t16(self.pc) else {
            return 0;
        };
        let phase = if current & 0xf800 == 0x9000 {
            0
        } else if current & 0xff78 == 0x4668 {
            1
        } else if current & 0xfe00 == 0x1c00 {
            2
        } else if current & 0xf800 == 0xe000 {
            3
        } else {
            return 0;
        };
        let start = self.pc.wrapping_sub(phase * 2);
        let (Some(store), Some(mov), Some(add), Some(branch)) = (
            self.cached_t16(start),
            self.cached_t16(start.wrapping_add(2)),
            self.cached_t16(start.wrapping_add(4)),
            self.cached_t16(start.wrapping_add(6)),
        ) else {
            return 0;
        };

        let store_rt = ((store >> 8) & 7) as u8;
        let store_imm = u32::from(store & 0xff) << 2;
        let mov_rd = (((mov >> 4) & 8) | (mov & 7)) as u8;
        let mov_rm = ((mov >> 3) & 0xf) as u8;
        let add_imm = u32::from((add >> 6) & 7);
        let add_rn = ((add >> 3) & 7) as u8;
        let add_rd = (add & 7) as u8;
        let branch_offset = (((i32::from(branch & 0x07ff)) << 21) >> 20) as u32;
        let branch_target = start.wrapping_add(10).wrapping_add(branch_offset);
        if store & 0xf800 != 0x9000
            || mov & 0xff78 != 0x4668
            || add & 0xfe00 != 0x1c00
            || branch & 0xf800 != 0xe000
            || mov_rm != 13
            || mov_rd >= 13
            || mov_rd == add_rd
            || add_rd != add_rn
            || add_rd != store_rt
            || add_imm == 0
            || branch_target != start
        {
            return 0;
        }
        self.t16_pattern_admitted = true;

        let addr = self.sp.wrapping_add(store_imm);
        // A non-Allow RAM policy must not commit through the closed-form
        // recurrence: refuse the fold and defer to the gated slow path.
        if bus.ram_cpu_writes_blocked(u64::from(addr)) {
            return 0;
        }
        if bus.ram.read_u32(u64::from(addr)).is_none() {
            return 0;
        }
        const BLOCK_BYTES: u32 = 4 * 2;
        let code_end = start.wrapping_add(BLOCK_BYTES);
        let store_end = addr.wrapping_add(4);
        if addr < code_end && start < store_end {
            return 0;
        }

        let mut executed = 0;
        // Complete a rotated iteration.  At most three operations execute here.
        while self.pc != start && executed < max_count {
            let p = ((self.pc - start) / 2) as u8;
            match p {
                1 => {
                    self.write_reg(mov_rd, self.sp);
                    self.pc = self.pc.wrapping_add(2);
                }
                2 => {
                    let before = self.read_reg(add_rd);
                    let (result, carry, overflow) = add_with_flags(before, add_imm);
                    self.write_reg(add_rd, result);
                    self.update_nzcv(result, carry, overflow);
                    self.pc = self.pc.wrapping_add(2);
                }
                3 => self.pc = start,
                _ => return executed,
            }
            executed += 1;
        }

        let iterations = (max_count - executed) / 4;
        if iterations > 0 {
            let initial = self.read_reg(add_rd);
            let last_stored = initial.wrapping_add(add_imm.wrapping_mul(iterations - 1));
            let result = initial.wrapping_add(add_imm.wrapping_mul(iterations));
            let before_last = result.wrapping_sub(add_imm);
            let (_, carry, overflow) = add_with_flags(before_last, add_imm);
            let wrote = bus.ram.write_u32(u64::from(addr), last_stored);
            debug_assert!(wrote);
            bus.note_memory_writes(u64::from(iterations));
            self.write_reg(mov_rd, self.sp);
            self.write_reg(add_rd, result);
            self.update_nzcv(result, carry, overflow);
            self.pc = start;
            executed += iterations * 4;
        }

        // Apply the tail (at most three operations) without falling back to the
        // generic block executor and changing the accounting boundary.
        while executed < max_count {
            match ((self.pc - start) / 2) as u8 {
                0 => {
                    let wrote = bus.ram.write_u32(u64::from(addr), self.read_reg(store_rt));
                    debug_assert!(wrote);
                    bus.note_memory_write();
                    self.pc = self.pc.wrapping_add(2);
                }
                1 => {
                    self.write_reg(mov_rd, self.sp);
                    self.pc = self.pc.wrapping_add(2);
                }
                2 => {
                    let before = self.read_reg(add_rd);
                    let (result, carry, overflow) = add_with_flags(before, add_imm);
                    self.write_reg(add_rd, result);
                    self.update_nzcv(result, carry, overflow);
                    self.pc = self.pc.wrapping_add(2);
                }
                3 => self.pc = start,
                _ => break,
            }
            executed += 1;
        }
        executed
    }

    #[inline]
    fn t16_block_op_supported(op: Instruction) -> bool {
        matches!(
            op,
            Instruction::Nop
                | Instruction::MovImm { .. }
                | Instruction::MovReg { rd: 0..=14, .. }
                | Instruction::AddReg { .. }
                | Instruction::AddImm3 { .. }
                | Instruction::AddImm8 { .. }
                | Instruction::SubReg { .. }
                | Instruction::SubImm3 { .. }
                | Instruction::SubImm8 { .. }
                | Instruction::AddSp { .. }
                | Instruction::SubSp { .. }
                | Instruction::CmpImm { .. }
                | Instruction::CmpReg { .. }
                | Instruction::Cmn { .. }
                | Instruction::Tst { .. }
                | Instruction::AddRegHigh { rd: 0..=14, .. }
                | Instruction::And { .. }
                | Instruction::Bic { .. }
                | Instruction::Orr { .. }
                | Instruction::Eor { .. }
                | Instruction::Mvn { .. }
                | Instruction::Mul { .. }
                | Instruction::Rsbs { .. }
                | Instruction::Lsl { .. }
                | Instruction::Lsr { .. }
                | Instruction::Asr { .. }
                | Instruction::LslReg { .. }
                | Instruction::LsrReg { .. }
                | Instruction::AsrReg { .. }
                | Instruction::Adc { .. }
                | Instruction::Sbc { .. }
                | Instruction::Ror { .. }
                | Instruction::Uxtb { .. }
                | Instruction::Uxth { .. }
                | Instruction::Sxtb { .. }
                | Instruction::Sxth { .. }
                | Instruction::AddSpReg { .. }
                | Instruction::LdrImm { .. }
                | Instruction::StrImm { .. }
                | Instruction::LdrReg { .. }
                | Instruction::StrReg { .. }
                | Instruction::LdrSp { .. }
                | Instruction::StrSp { .. }
                | Instruction::LdrbImm { .. }
                | Instruction::LdrbReg { .. }
                | Instruction::StrbImm { .. }
                | Instruction::StrbReg { .. }
                | Instruction::LdrhImm { .. }
                | Instruction::LdrhReg { .. }
                | Instruction::StrhImm { .. }
                | Instruction::StrhReg { .. }
        )
    }

    fn compile_t16_fast_block(&self, start: u32) -> Option<T16FastBlock> {
        // Most candidates are poll-loop tails that cannot form a block. Check
        // their shape through borrowed cache entries before constructing the
        // large instruction array; unsuccessful discovery needs no payload.
        let mut end = None;
        for i in 0..T16_FAST_BLOCK_MAX {
            let pc = start.wrapping_add((i as u32) * 2);
            let entry = self.decode_cache[((pc >> 1) & 0x0fff) as usize].as_ref()?;
            if entry.tag != pc || entry.pc_increment != 2 {
                return None;
            }
            match entry.instruction {
                Instruction::Branch { offset } | Instruction::BranchCond { offset, .. } => {
                    let target = (pc as i32).wrapping_add(4).wrapping_add(offset) as u32;
                    if i == 0 || target != start {
                        return None;
                    }
                    end = Some((pc, i + 1));
                    break;
                }
                op if Self::t16_block_op_supported(op) => {}
                _ => return None,
            }
        }
        let (end, len) = end?;
        let mut ops = [Instruction::Nop; T16_FAST_BLOCK_MAX];
        for (i, slot) in ops.iter_mut().enumerate().take(len) {
            let pc = start.wrapping_add((i as u32) * 2);
            // The immutable first pass verified every tag and width. There is
            // no guest execution or cache mutation between the two passes.
            *slot = self.decode_cache[((pc >> 1) & 0x0fff) as usize]
                .as_ref()?
                .instruction;
        }
        Some(T16FastBlock {
            start,
            end,
            len: len as u8,
            ops,
        })
    }

    #[inline(always)]
    fn execute_t16_fast_op(&mut self, bus: &mut SystemBus, op: Instruction) -> bool {
        let next_pc = self.pc.wrapping_add(2);
        match op {
            Instruction::Nop => {}
            Instruction::MovImm { rd, imm } => {
                self.write_reg(rd, u32::from(imm));
                self.update_nz(u32::from(imm));
            }
            Instruction::MovReg { rd, rm } if rd != 15 => {
                self.write_reg(rd, self.read_reg_pc4(rm));
            }
            Instruction::AddReg { rd, rn, rm } => {
                let (result, carry, overflow) =
                    add_with_flags(self.read_reg(rn), self.read_reg(rm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::AddImm3 { rd, rn, imm } => {
                let (result, carry, overflow) = add_with_flags(self.read_reg(rn), u32::from(imm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::AddImm8 { rd, imm } => {
                let (result, carry, overflow) = add_with_flags(self.read_reg(rd), u32::from(imm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::SubReg { rd, rn, rm } => {
                let (result, carry, overflow) =
                    sub_with_flags(self.read_reg(rn), self.read_reg(rm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::SubImm3 { rd, rn, imm } => {
                let (result, carry, overflow) = sub_with_flags(self.read_reg(rn), u32::from(imm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::SubImm8 { rd, imm } => {
                let (result, carry, overflow) = sub_with_flags(self.read_reg(rd), u32::from(imm));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::AddSp { imm } => {
                self.sp = self.sp.wrapping_add(u32::from(imm));
            }
            Instruction::SubSp { imm } => {
                self.sp = self.sp.wrapping_sub(u32::from(imm));
            }
            Instruction::CmpImm { rn, imm } => {
                let (result, carry, overflow) = sub_with_flags(self.read_reg(rn), u32::from(imm));
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::CmpReg { rn, rm } => {
                let (result, carry, overflow) =
                    sub_with_flags(self.read_reg(rn), self.read_reg(rm));
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::Cmn { rn, rm } => {
                let (result, carry, overflow) =
                    add_with_flags(self.read_reg(rn), self.read_reg(rm));
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::Tst { rn, rm } => {
                let result = self.read_reg(rn) & self.read_reg(rm);
                self.update_nz(result);
            }
            Instruction::AddRegHigh { rd, rm } if rd != 15 => {
                let result = self.read_reg(rd).wrapping_add(self.read_reg_pc4(rm));
                self.write_reg(rd, result);
            }
            Instruction::And { rd, rm } => {
                let result = self.read_reg(rd) & self.read_reg(rm);
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Bic { rd, rm } => {
                let result = self.read_reg(rd) & !self.read_reg(rm);
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Orr { rd, rm } => {
                let result = self.read_reg(rd) | self.read_reg(rm);
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Eor { rd, rm } => {
                let result = self.read_reg(rd) ^ self.read_reg(rm);
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Mvn { rd, rm } => {
                let result = !self.read_reg(rm);
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Mul { rd, rn } => {
                let result = self.read_reg(rd).wrapping_mul(self.read_reg(rn));
                self.write_reg(rd, result);
                self.update_nz(result);
            }
            Instruction::Rsbs { rd, rn } => {
                let (result, carry, overflow) = sub_with_flags(0, self.read_reg(rn));
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::Lsl { rd, rm, imm } => {
                let value = self.read_reg(rm);
                let result = value.wrapping_shl(u32::from(imm));
                self.write_reg(rd, result);
                if imm == 0 {
                    self.update_nz(result);
                } else {
                    let carry = (value >> (32 - u32::from(imm))) & 1 == 1;
                    self.update_nzcv(result, carry, self.get_overflow());
                }
            }
            Instruction::Lsr { rd, rm, imm } => {
                let value = self.read_reg(rm);
                let shift = if imm == 0 { 32 } else { u32::from(imm) };
                let result = if shift == 32 { 0 } else { value >> shift };
                let carry = (value >> (shift - 1)) & 1 == 1;
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::Asr { rd, rm, imm } => {
                let value = self.read_reg(rm);
                let shift = if imm == 0 { 32 } else { u32::from(imm) };
                let result = ((value as i32) >> shift.min(31)) as u32;
                let carry = (value >> (shift - 1)) & 1 == 1;
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::LslReg { rd, rm } => {
                let value = self.read_reg(rd);
                let shift = self.read_reg(rm) & 0xff;
                let (result, carry) = if shift == 0 {
                    (value, self.get_carry())
                } else if shift < 32 {
                    (value << shift, (value >> (32 - shift)) & 1 == 1)
                } else if shift == 32 {
                    (0, value & 1 == 1)
                } else {
                    (0, false)
                };
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::LsrReg { rd, rm } => {
                let value = self.read_reg(rd);
                let shift = self.read_reg(rm) & 0xff;
                let (result, carry) = if shift == 0 {
                    (value, self.get_carry())
                } else if shift < 32 {
                    (value >> shift, (value >> (shift - 1)) & 1 == 1)
                } else if shift == 32 {
                    (0, (value >> 31) & 1 == 1)
                } else {
                    (0, false)
                };
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::AsrReg { rd, rm } => {
                let value = self.read_reg(rd);
                let shift = self.read_reg(rm) & 0xff;
                let (result, carry) = if shift == 0 {
                    (value, self.get_carry())
                } else if shift < 32 {
                    (
                        ((value as i32) >> shift) as u32,
                        (value >> (shift - 1)) & 1 == 1,
                    )
                } else {
                    (((value as i32) >> 31) as u32, (value >> 31) & 1 == 1)
                };
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::Adc { rd, rm } => {
                let (result, carry, overflow) = adc_with_flags(
                    self.read_reg(rd),
                    self.read_reg(rm),
                    u32::from(self.get_carry()),
                );
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::Sbc { rd, rm } => {
                let (result, carry, overflow) = sbc_with_flags(
                    self.read_reg(rd),
                    self.read_reg(rm),
                    u32::from(self.get_carry()),
                );
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, overflow);
            }
            Instruction::Ror { rd, rm } => {
                let value = self.read_reg(rd);
                let shift = self.read_reg(rm) & 0xff;
                let (result, carry) = if shift == 0 {
                    (value, self.get_carry())
                } else {
                    let result = value.rotate_right(shift % 32);
                    (result, (result >> 31) & 1 == 1)
                };
                self.write_reg(rd, result);
                self.update_nzcv(result, carry, self.get_overflow());
            }
            Instruction::Uxtb { rd, rm } => {
                let result = self.read_reg(rm) & 0xff;
                self.write_reg(rd, result);
            }
            Instruction::Uxth { rd, rm } => {
                let result = self.read_reg(rm) & 0xffff;
                self.write_reg(rd, result);
            }
            Instruction::Sxtb { rd, rm } => {
                let result = self.read_reg(rm) as u8 as i8 as i32 as u32;
                self.write_reg(rd, result);
            }
            Instruction::Sxth { rd, rm } => {
                let result = self.read_reg(rm) as u16 as i16 as i32 as u32;
                self.write_reg(rd, result);
            }
            Instruction::AddSpReg { rd, imm } => {
                self.write_reg(rd, self.sp.wrapping_add(u32::from(imm)));
            }
            Instruction::LdrImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                let Some(value) = bus.ram.read_u32(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, value);
            }
            Instruction::StrImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u32(u64::from(addr), self.read_reg(rt))
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::LdrReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                let Some(value) = bus.ram.read_u32(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, value);
            }
            Instruction::StrReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u32(u64::from(addr), self.read_reg(rt))
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::LdrSp { rt, imm } => {
                let Some(value) = bus
                    .ram
                    .read_u32(u64::from(self.sp.wrapping_add(u32::from(imm))))
                else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, value);
            }
            Instruction::StrSp { rt, imm } => {
                let addr = self.sp.wrapping_add(u32::from(imm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u32(u64::from(addr), self.read_reg(rt))
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::LdrbImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                let Some(value) = bus.ram.read_u8(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, u32::from(value));
            }
            Instruction::LdrbReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                let Some(value) = bus.ram.read_u8(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, u32::from(value));
            }
            Instruction::StrbImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u8(u64::from(addr), self.read_reg(rt) as u8)
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::StrbReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u8(u64::from(addr), self.read_reg(rt) as u8)
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::LdrhImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                let Some(value) = bus.ram.read_u16(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, u32::from(value));
            }
            Instruction::LdrhReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                let Some(value) = bus.ram.read_u16(u64::from(addr)) else {
                    return false;
                };
                bus.note_memory_read();
                self.write_reg(rt, u32::from(value));
            }
            Instruction::StrhImm { rt, rn, imm } => {
                let addr = self.read_reg(rn).wrapping_add(u32::from(imm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u16(u64::from(addr), self.read_reg(rt) as u16)
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::StrhReg { rt, rn, rm } => {
                let addr = self.read_reg(rn).wrapping_add(self.read_reg(rm));
                if bus.ram_cpu_writes_blocked(u64::from(addr))
                    || !bus.ram.write_u16(u64::from(addr), self.read_reg(rt) as u16)
                {
                    return false;
                }
                bus.note_memory_write();
            }
            Instruction::Branch { offset } => {
                self.pc = (self.pc as i32).wrapping_add(4).wrapping_add(offset) as u32;
                return true;
            }
            Instruction::BranchCond { cond, offset } => {
                if self.check_condition(cond) {
                    self.pc = (self.pc as i32).wrapping_add(4).wrapping_add(offset) as u32;
                } else {
                    self.pc = next_pc;
                }
                return true;
            }
            _ => return false,
        }
        self.pc = next_pc;
        true
    }

    /// Admission is structural, not a persistent negative cache: a cold or
    /// collided entry may become eligible after ordinary decoding. Any block
    /// spanning `pc` must contain this exact tagged, supported T16 instruction.
    fn t16_block_entry_admitted(&self, pc: u32) -> bool {
        let Some(entry) = self.decode_cache[((pc >> 1) & 0x0fff) as usize].as_ref() else {
            return false;
        };
        entry.tag == pc
            && entry.pc_increment == 2
            && (Self::t16_block_op_supported(entry.instruction)
                || matches!(
                    entry.instruction,
                    Instruction::Branch { .. } | Instruction::BranchCond { .. }
                ))
    }

    /// Read-only cache inspection. Code edits must call Cpu::invalidate_code_caches;
    /// mutable raw cache access would bypass discovery-generation invalidation.
    pub fn decoded_entry(&self, pc: u32) -> Option<DecodeCacheEntry> {
        self.decode_cache[((pc >> 1) & 0x0fff) as usize].filter(|entry| entry.tag == pc)
    }

    fn advance_decode_generation(&mut self) {
        self.decode_generation = self.decode_generation.wrapping_add(1).max(1);
    }

    fn insert_decoded_entry(&mut self, entry: DecodeCacheEntry) {
        self.advance_decode_generation();
        let slot = ((entry.tag >> 1) & 0x0fff) as usize;
        self.decode_cache[slot] = Some(entry);
        // A new entry can make discovery succeed for any PC whose window
        // reaches this slot; forget exactly those misses. Removing an entry
        // (store invalidation) can only turn a success into a failure, so it
        // needs no memo update.
        for d in 0..=2 * T16_DISCOVERY_REACH {
            self.t16_discovery_misses[(slot + 4096 - T16_DISCOVERY_REACH + d) & 0x0fff] = (0, 0);
        }
    }

    fn clear_decoded_state(&mut self) {
        self.advance_decode_generation();
        self.decode_cache.fill(None);
        self.t16_discovery_misses.fill((0, 0));
        self.t16_fast_block = None;
    }

    #[inline(always)]
    fn t16_discovery_memoized(&self, pc: u32) -> bool {
        self.t16_discovery_misses[((pc >> 1) & 0x0fff) as usize].0 == pc | 1
    }

    fn memoize_t16_discovery_miss(&mut self) {
        self.t16_discovery_misses[((self.pc >> 1) & 0x0fff) as usize].0 = self.pc | 1;
    }

    #[inline(always)]
    fn t16_patterns_rejected(&self, pc: u32) -> bool {
        self.t16_discovery_misses[((pc >> 1) & 0x0fff) as usize].1 == pc | 1
    }

    fn run_t16_fast_block(&mut self, bus: &mut SystemBus, max_count: u32) -> u32 {
        let cached = self.t16_fast_block.as_ref().filter(|block| {
            self.pc >= block.start && self.pc <= block.end && (self.pc - block.start) % 2 == 0
        });
        let block = if let Some(block) = cached {
            *block
        } else {
            // Do not copy the payload of Option::None on the common rejection
            // path. Only successful discovery materializes a block.
            self.t16_fast_block = None;
            if self.t16_discovery_memoized(self.pc) {
                return 0;
            }
            if !self.t16_block_entry_admitted(self.pc) {
                self.memoize_t16_discovery_miss();
                return 0;
            }
            let mut found = None;
            // Batch boundaries can land anywhere within a loop. Search the small
            // decoded window behind PC so a rotated entry still discovers the
            // canonical block start and its backward branch.
            for back in 0..T16_FAST_BLOCK_MAX {
                let Some(start) = self.pc.checked_sub((back as u32) * 2) else {
                    break;
                };
                // An earlier candidate would also have to span this barrier.
                // Avoid repeatedly constructing/copying 16-op blocks around
                // T32/MMIO poll loops that cannot qualify. No guest execution,
                // timing, MMIO observation or scheduler deadline is skipped.
                if !self.t16_block_entry_admitted(start) {
                    break;
                }
                found = self.compile_t16_fast_block(start).filter(|candidate| {
                    self.pc >= candidate.start
                        && self.pc <= candidate.end
                        && (self.pc - candidate.start) % 2 == 0
                });
                if found.is_some() {
                    break;
                }
            }
            let Some(block) = found else {
                self.memoize_t16_discovery_miss();
                return 0;
            };
            self.t16_fast_block = Some(block);
            block
        };
        let mut index = ((self.pc - block.start) / 2) as usize;
        let mut executed = 0;
        while executed < max_count {
            let op = block.ops[index];
            if !self.execute_t16_fast_op(bus, op) {
                self.t16_fast_block = None;
                break;
            }
            executed += 1;
            if matches!(op, Instruction::BranchCond { .. }) && self.pc != block.start {
                break;
            }
            index += 1;
            if index == usize::from(block.len) {
                index = 0;
            }
        }
        executed
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_exclusive_monitor(&mut self) {
        self.exclusive_subword = None;
    }

    pub fn get_vtor(&self) -> u32 {
        self.vtor.load(Ordering::SeqCst)
    }

    pub fn set_vtor(&mut self, val: u32) {
        self.vtor.store(val, Ordering::SeqCst);
    }

    pub fn set_shared_vtor(&mut self, vtor: Arc<AtomicU32>) {
        self.vtor = vtor;
    }

    pub fn set_shared_vectactive(&mut self, vectactive: Arc<AtomicU32>) {
        self.vectactive = vectactive;
    }

    /// Wire the three SHPR atomics shared with the SCB peripheral. Once
    /// shared, `exception_priority` can read live priorities and the
    /// dispatch loop honours ARMv7-M priority rules instead of just
    /// picking the lowest-numbered pending exception.
    pub fn set_shared_shpr(
        &mut self,
        shpr1: Arc<AtomicU32>,
        shpr2: Arc<AtomicU32>,
        shpr3: Arc<AtomicU32>,
    ) {
        self.shpr1 = shpr1;
        self.shpr2 = shpr2;
        self.shpr3 = shpr3;
    }

    /// Wire ICSR.PENDSTSET to the CPU's live SysTick pending state.
    pub fn set_shared_systick_pending(&mut self, pending: Arc<AtomicBool>) {
        self.systick_pending_live = pending;
    }

    /// Wire ICSR.PENDSVSET to the CPU's live PendSV pending state.
    pub fn set_shared_pendsv_pending(&mut self, pending: Arc<AtomicBool>) {
        self.pendsv_pending_live = pending;
    }

    /// Wire AIRCR.PRIGROUP from the shared SCB state.
    pub fn set_shared_priority_group(&mut self, priority_group: Arc<AtomicU32>) {
        self.priority_group = priority_group;
    }

    /// Wire the NVIC's shared state so `exception_priority` can read
    /// IPR bytes for IRQs (exception number ≥ 16).
    pub fn set_shared_nvic_state(&mut self, state: Arc<crate::peripherals::nvic::NvicState>) {
        self.nvic_state = Some(state);
    }

    /// Wire the SCB's SYSRESETREQ mirror so the batch loop can stop on the
    /// instruction that requests a system reset. See the field docs.
    pub fn set_shared_sysreset_signal(&mut self, signal: Arc<AtomicBool>) {
        self.sysreset_signal = Some(signal);
    }

    pub fn set_debug_halt(&mut self, state: Arc<crate::peripherals::scs_debug::DebugHaltState>) {
        self.debug_halt = Some(state);
    }

    pub fn debug_halted(&self) -> bool {
        self.debug_halt.as_ref().is_some_and(|s| s.halted())
    }

    /// A keyed `C_STEP` write is waiting for the next batch to retire one
    /// instruction. The store that armed it does not count.
    #[inline(always)]
    pub fn debug_step_pending(&self) -> bool {
        self.debug_halt.as_ref().is_some_and(|s| s.step_pending())
    }

    /// Stop a multi-instruction window. A pending step ends the window
    /// without retiring the stepped instruction; the next entry does that.
    #[inline(always)]
    pub fn debug_batch_break(&self) -> bool {
        match &self.debug_halt {
            Some(s) => s.halted() || s.step_pending(),
            None => false,
        }
    }

    /// `C_MASKINTS` masks PendSV, SysTick, and external IRQs. NMI and
    /// HardFault still preempt.
    #[inline(always)]
    fn debug_masks_irq(&self, exc: u32) -> bool {
        let Some(debug) = &self.debug_halt else {
            return false;
        };
        if !debug.maskints_active() {
            return false;
        }
        exc == 14 || exc == 15 || exc >= 16
    }

    /// Mirror WFI sleep transitions into `DHCSR.S_SLEEP`.
    #[inline(always)]
    pub(in crate::cpu::cortex_m) fn set_core_sleeping(&mut self, sleeping: bool) {
        if self.sleeping == sleeping {
            return;
        }
        self.sleeping = sleeping;
        if let Some(halt) = &self.debug_halt {
            halt.set_sleeping(sleeping);
        }
    }

    /// Retire the one instruction a pending `C_STEP` asked for, then halt.
    /// The token is cleared first so a DHCSR write inside the instruction
    /// can arm the following step.
    pub fn retire_pending_debug_step(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
    ) -> SimResult<()> {
        if let Some(halt) = &self.debug_halt {
            halt.begin_stepped_instruction();
            // The debug request wakes WFI. Otherwise the step token would
            // be consumed by an empty sleeping cycle.
            self.set_core_sleeping(false);
        }
        let result = self.step(bus, observers, config);
        if let Some(halt) = &self.debug_halt {
            if !halt.step_pending() {
                halt.halt_for_debug_event();
            }
        }
        result
    }

    /// Vector catch halts and does not pend the fault. A matching specific
    /// bit wins; `VC_HARDERR` applies only when the fault escalated to
    /// HardFault and the specific bit did not match.
    fn vector_catch_halts(&self, specific: u32, target: u32) -> bool {
        let Some(debug) = &self.debug_halt else {
            return false;
        };
        if !debug.c_debugen() {
            return false;
        }
        let demcr = debug.demcr();
        let caught = if specific != 0 && (demcr & specific) != 0 {
            true
        } else {
            target == 3 && (demcr & crate::peripherals::scs_debug::DEMCR_VC_HARDERR) != 0
        };
        if caught {
            debug.halt_for_debug_event();
        }
        caught
    }

    /// Wire the SCB's ARMv7-M fault register file so the core can report a
    /// fault through CFSR/HFSR/BFAR and read SHCSR to decide whether BusFault is
    /// enabled. See [`ScbFaultState`].
    pub fn set_shared_faults(&mut self, faults: Arc<ScbFaultState>) {
        self.faults = Some(faults);
    }

    /// Give the core the FP extension's context control state (see
    /// [`CortexM::fp_ctx`]).
    pub fn set_shared_fp_context(
        &mut self,
        fp: Arc<crate::peripherals::cortex_m_fpu::FpContextState>,
    ) {
        self.fp_ctx = Some(fp);
    }

    /// Share the SCB.CPACR register when this chip declares an FP extension.
    pub fn set_shared_cpacr(&mut self, cpacr: Arc<AtomicU32>) {
        self.cpacr = Some(cpacr);
    }

    /// CP10 and CP11 must both permit the current privilege level. Reserved
    /// access value `0b10` is treated as denied; it is not a usable grant.
    ///
    /// Only a chip that declares the FP extension (`cortex_m_fpu`) gets the
    /// CPACR check. Many FPU parts (STM32L476, H563, U575, WBA52, ...) do not
    /// declare that block, and their firmware enables CPACR through an SCB
    /// that then has no CPACR state; denying VFP there faulted real firmware
    /// at its first FP instruction. Such cores keep the earlier contract: VFP
    /// executes. Known gap: an FPU-less core (M0/M3) is not faulted either.
    #[inline]
    fn fp_access_allowed(&self) -> bool {
        if self.fp_ctx.is_none() {
            return true;
        }
        let Some(cpacr) = self.cpacr.as_ref() else {
            return false;
        };
        let value = cpacr.load(Ordering::Relaxed);
        let cp10 = (value >> 20) & 0x3;
        let cp11 = (value >> 22) & 0x3;
        let privileged = self.active_exception != 0 || self.control & 1 == 0;
        [cp10, cp11].into_iter().all(|access| {
            if privileged {
                access == 0b01 || access == 0b11
            } else {
                access == 0b11
            }
        })
    }

    /// Give the core the Armv8-M MPU region file (see [`CortexM::mpu_v8`]).
    pub fn set_shared_mpu_v8(&mut self, mpu: Arc<crate::peripherals::armv8m_mpu::MpuV8State>) {
        // Separate region files can have identical generation counters.
        self.mpu_fetch_span = MpuSpanCache::default();
        self.mpu_data_span = MpuSpanCache::default();
        self.mpu_previous_data = MpuSpanCache::default();
        self.mpu_v8 = Some(mpu);
    }

    /// CONTROL bits MRS/MSR see: FPCA (bit 2) only with the FP extension.
    #[inline]
    pub(crate) fn control_mask(&self) -> u32 {
        if self.fp_ctx.is_some() {
            0x7
        } else {
            0x3
        }
    }

    /// The architecture's `ExecuteFPCheck`, run before every executed FP
    /// instruction on a core with the FP extension. It completes any pending
    /// lazy context save before the instruction can change FP state; with
    /// FPCCR.ASPEN set, the first FP instruction of a context then sets
    /// CONTROL.FPCA and starts FPSCR's AHP/DN/FZ/RMode from FPDSCR.
    #[inline]
    fn fp_execute_check<B: Bus + ?Sized>(&mut self, bus: &mut B) -> SimResult<()> {
        if let Some(fp) = self.fp_ctx.as_ref().cloned() {
            if fp.lspact() {
                let fpcar = fp.fpcar();
                for i in 0..16 {
                    Self::bus_store(
                        bus,
                        fpcar.wrapping_add(4 * i as u32),
                        AccessWidth::Word,
                        self.fpu_s[i],
                    )?;
                }
                Self::bus_store(bus, fpcar.wrapping_add(0x40), AccessWidth::Word, self.fpscr)?;
                fp.set_lspact(false);
            }
            if self.control & 0x4 == 0 && fp.aspen() {
                let m = crate::peripherals::cortex_m_fpu::FPDSCR_MASK;
                self.fpscr = (self.fpscr & !m) | (fp.fpdscr() & m);
                self.control |= 0x4;
            }
        }
        Ok(())
    }

    /// An FP block does not run `ExecuteFPCheck`. Interpret it while access
    /// is denied, a context needs initialization (ASPEN set, FPCA clear), or
    /// a lazy save is pending. Integer blocks do not change FP context.
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn fp_context_pending(&self) -> bool {
        self.fp_ctx.as_ref().is_some_and(|fp| {
            !self.fp_access_allowed() || fp.lspact() || (self.control & 0x4 == 0 && fp.aspen())
        })
    }

    /// Turn ARMv7-M fault escalation (and the SCB fault register surface) on or
    /// off. The process default is **on** (`LABWIRED_CORTEXM_FAULTS` is the
    /// opt-out); this is the explicit per-core override, and the single switch
    /// for the whole feature:
    /// the CPU and the SCB read the same `AtomicBool`, so they cannot disagree
    /// about whether firmware can enable a handler the core will never pend.
    ///
    /// No-op on a core with no SCB wired (`faults == None`).
    pub fn set_faults_enabled(&mut self, enabled: bool) {
        if let Some(f) = &self.faults {
            f.enabled.store(enabled, Ordering::Relaxed);
        }
    }

    /// True when `CCR.DIV_0_TRP` is set and fault modelling is on: SDIV/UDIV
    /// with a zero divisor must then raise UsageFault(DIVBYZERO) instead of
    /// writing 0 (ARMv7-M A7.7.127 / A7.7.195).
    #[inline]
    pub(in crate::cpu::cortex_m) fn div_0_trap_armed(&self) -> bool {
        self.faults
            .as_ref()
            .is_some_and(|f| f.is_enabled() && f.ccr_div_0_trp.load(Ordering::Relaxed))
    }

    /// Latch a DIVBYZERO UsageFault for `step_internal` to escalate. The PC
    /// stays on the divide, so the stacked PC is the faulting instruction.
    #[cold]
    pub(in crate::cpu::cortex_m) fn raise_div_by_zero(&mut self) -> SimResult<PcAdvance> {
        self.pending_div0 = true;
        Err(SimulationError::ExceptionRaised {
            cause: 6,
            pc: self.pc,
        })
    }

    /// Latch a NOCP UsageFault for a denied or unavailable FP instruction.
    /// The PC stays on the coprocessor instruction so stacking identifies it.
    #[cold]
    fn raise_nocp(&mut self) -> SimResult<()> {
        self.pending_nocp = true;
        Err(SimulationError::ExceptionRaised {
            cause: 6,
            pc: self.pc,
        })
    }

    /// The live SCB fault status registers, or `None` when fault modelling is
    /// off or no SCB is wired.
    fn live_fault_regs(&self) -> Option<FaultRegs> {
        let f = self.faults.as_ref().filter(|f| f.is_enabled())?;
        Some(FaultRegs {
            hfsr: f.hfsr.load(Ordering::Relaxed),
            cfsr: f.cfsr.load(Ordering::Relaxed),
            mmfar: f.mmfar.load(Ordering::Relaxed),
            bfar: f.bfar.load(Ordering::Relaxed),
        })
    }

    /// True when ARMv7-M fault escalation is modelled on this core.
    #[inline(always)]
    fn faults_enabled(&self) -> bool {
        self.faults.as_ref().is_some_and(|f| f.is_enabled())
    }

    /// True once firmware has latched AIRCR.SYSRESETREQ and the machine has
    /// not yet drained it. One relaxed load; `false` when no SCB is wired.
    /// Compiled backends read this to end a window on the AIRCR store the way
    /// the interpreter does, instead of retiring past the reboot request.
    #[inline(always)]
    pub fn sysreset_latched(&self) -> bool {
        self.sysreset_signal
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
    }

    /// `SYS_EXIT` has latched a code `Machine::advance` has not taken yet.
    /// Same shape as [`Self::sysreset_latched`]: compiled windows poll it and
    /// must not call `take_firmware_exit`, or advance never sees the code.
    #[inline(always)]
    pub fn firmware_exit_latched(&self) -> bool {
        self.firmware_exit.is_some()
    }

    /// ARMv7-M exception priority. Lower numeric value = higher priority.
    /// Reset(1) = -3, NMI(2) = -2, HardFault(3) = -1 are fixed. Configurable
    /// system exceptions read from SHPR1/2/3. IRQs (≥16) read from the
    /// NVIC IPR byte for that IRQ. Unmapped or unknown exceptions return
    /// 0xFF (lowest configurable priority).
    pub fn exception_priority(&self, exc: u32) -> i32 {
        match exc {
            0 => 256,
            1 => -3,
            2 => -2,
            3 => -1,
            4 => (self.shpr1.load(Ordering::Relaxed) & 0xFF) as i32,
            5 => ((self.shpr1.load(Ordering::Relaxed) >> 8) & 0xFF) as i32,
            6 => ((self.shpr1.load(Ordering::Relaxed) >> 16) & 0xFF) as i32,
            11 => ((self.shpr2.load(Ordering::Relaxed) >> 24) & 0xFF) as i32,
            14 => ((self.shpr3.load(Ordering::Relaxed) >> 16) & 0xFF) as i32,
            15 => ((self.shpr3.load(Ordering::Relaxed) >> 24) & 0xFF) as i32,
            n if n >= 16 => {
                if let Some(nvic) = &self.nvic_state {
                    nvic.ipr_priority((n - 16) as usize) as i32
                } else {
                    0xFF
                }
            }
            _ => 0xFF,
        }
    }

    /// Convert a raw exception priority into the group priority used for
    /// preemption and priority boosting. AIRCR.PRIGROUP assigns PRIGROUP+1
    /// low-order bits to subpriority on ARMv7-M/ARMv8-M Mainline. ARMv6-M and
    /// ARMv8-M Baseline have no priority grouping and use every implemented
    /// priority bit for preemption.
    #[inline]
    fn group_priority(&self, priority: i32) -> i32 {
        if !(0..=0xFF).contains(&priority)
            || self
                .faults
                .as_ref()
                .is_some_and(|faults| !faults.priority_group_supported.load(Ordering::Relaxed))
        {
            return priority;
        }
        let subpriority_bits = (self.priority_group.load(Ordering::Relaxed) & 0x7) + 1;
        priority & !((1_i32 << subpriority_bits) - 1)
    }

    #[inline]
    fn exception_group_priority(&self, exc: u32) -> i32 {
        self.group_priority(self.exception_priority(exc))
    }

    /// True if BASEPRI masks an exception of the given priority. A non-zero
    /// BASEPRI masks any exception whose group priority is numerically >= its
    /// own group priority. Subpriority does not affect priority boosting.
    /// NMI/HardFault (negative priority) are never masked.
    #[inline]
    fn masked_by_basepri(&self, prio: i32) -> bool {
        self.basepri != 0 && self.group_priority(prio) >= self.group_priority(self.basepri as i32)
    }

    /// Whether ANY exception is pending — the cheap precondition every
    /// pending-exception decision starts with.
    ///
    /// An eight-way OR rather than `self.pending_exceptions.iter().any(..)`:
    /// the iterator form compiled to a real loop over the array and cost
    /// 16 Ir per retired instruction in `step_batch` alone
    /// (docs/performance/2026-09-17-bus-scheduler-pass.md). Same answer —
    /// the OR of every word is true exactly when some word is non-zero —
    /// with no branch per word.
    #[inline(always)]
    fn any_exception_pending(&self) -> bool {
        let [w0, w1, w2, w3, w4, w5, w6, w7] = self.pending_exceptions;
        (w0 | w1 | w2 | w3 | w4 | w5 | w6 | w7) != 0
    }

    /// Among the pending exceptions, return the one with the highest
    /// priority (lowest numeric value). Ties break by exception number
    /// (lower number wins, per ARMv7-M B1.5.4).
    fn highest_priority_pending(&self) -> Option<u32> {
        let mut best: Option<(i32, u32)> = None;
        for (word_idx, &word) in self.pending_exceptions.iter().enumerate() {
            let mut mask = word;
            while mask != 0 {
                let exc = (word_idx as u32) * 64 + mask.trailing_zeros();
                mask &= mask - 1;
                let prio = self.exception_priority(exc);
                best = Some(match best {
                    Some((bp, be)) if bp <= prio => (bp, be),
                    _ => (prio, exc),
                });
            }
        }
        best.map(|(_, e)| e)
    }

    /// Update both the local field and the SCB.ICSR mirror in one go.
    fn set_active_exception(&mut self, exc: u32) {
        self.active_exception = exc;
        let ret_to_base = u32::from(exc != 0 && self.active_depth == 1) << 11;
        self.vectactive.store(
            (exc & 0x1FF) | ret_to_base,
            std::sync::atomic::Ordering::Relaxed,
        );
        if exc >= 16 {
            if let Some(nvic) = &self.nvic_state {
                let irq = exc - 16;
                let word = (irq / 32) as usize;
                let bit = 1u32 << (irq % 32);
                if word < nvic.iabr.len() {
                    nvic.iabr[word].fetch_or(bit, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
    }

    /// Clear the active bit for the exception that is returning. A nested
    /// return then restores the previously active IRQ without clearing its
    /// bit; `set_active_exception` keeps that outer activation visible.
    fn clear_active_exception(&self) {
        let exc = self.active_exception;
        if exc >= 16 {
            if let Some(nvic) = &self.nvic_state {
                let irq = exc - 16;
                let word = (irq / 32) as usize;
                let bit = 1u32 << (irq % 32);
                if word < nvic.iabr.len() {
                    nvic.iabr[word].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
    }

    fn xpsr_with_itstate(&self, xpsr: u32) -> u32 {
        let mut out = xpsr & !((0b11 << 25) | (0b11_1111 << 10));
        out |= ((self.it_state as u32) & 0b11) << 25;
        out |= (((self.it_state as u32) >> 2) & 0b11_1111) << 10;
        out
    }

    fn itstate_from_xpsr(xpsr: u32) -> u8 {
        let low = ((xpsr >> 25) & 0b11) as u8;
        let high = ((xpsr >> 10) & 0b11_1111) as u8;
        low | (high << 2)
    }

    /// Read a double-precision value from the S-register pair at low index `d_lo`
    /// (= 2*Dn). Little-endian: the low S-register holds bits [31:0].
    fn read_f64(&self, d_lo: u8) -> f64 {
        let lo = self.fpu_s.get(d_lo as usize).copied().unwrap_or(0) as u64;
        let hi = self.fpu_s.get(d_lo as usize + 1).copied().unwrap_or(0) as u64;
        f64::from_bits((hi << 32) | lo)
    }

    /// Write a double-precision value to the S-register pair at low index `d_lo`.
    fn write_f64(&mut self, d_lo: u8, v: f64) {
        let bits = v.to_bits();
        if (d_lo as usize + 1) < 32 {
            self.fpu_s[d_lo as usize] = bits as u32;
            self.fpu_s[d_lo as usize + 1] = (bits >> 32) as u32;
        }
    }

    #[inline(always)]
    fn read_reg(&self, n: u8) -> u32 {
        let Some(&offset) = REG_FIELD_OFFSETS.get(usize::from(n)) else {
            return 0;
        };
        // SAFETY: `offset` is `offset_of!` of one of the `u32` fields named in
        // `REG_FIELD_OFFSETS`, so the pointer is in bounds of `*self`, aligned
        // for `u32` and derived from a reference to the whole struct.
        unsafe {
            std::ptr::from_ref(self)
                .cast::<u8>()
                .add(offset)
                .cast::<u32>()
                .read()
        }
    }

    /// A register operand of a 16-bit high-register `ADD`/`MOV`: PC reads as
    /// the instruction address plus 4 (ARMv7-M ARM A5.1.2). `self.pc` still
    /// holds the instruction address while an instruction executes.
    #[inline(always)]
    pub(in crate::cpu::cortex_m) fn read_reg_pc4(&self, n: u8) -> u32 {
        if n == 15 {
            self.pc.wrapping_add(4)
        } else {
            self.read_reg(n)
        }
    }

    #[inline(always)]
    fn write_reg(&mut self, n: u8, val: u32) {
        let Some(&offset) = REG_FIELD_OFFSETS.get(usize::from(n)) else {
            return;
        };
        // SAFETY: as in `read_reg`; the pointer comes from `&mut self`.
        unsafe {
            std::ptr::from_mut(self)
                .cast::<u8>()
                .add(offset)
                .cast::<u32>()
                .write(val)
        }
    }

    fn update_nz(&mut self, result: u32) {
        let n = (result >> 31) & 1;
        let z = if result == 0 { 1 } else { 0 };
        // Clear N/Z (bits 31, 30)
        self.xpsr &= !(0xC000_0000);
        self.xpsr |= (n << 31) | (z << 30);
    }

    fn get_carry(&self) -> bool {
        (self.xpsr >> 29) & 1 == 1
    }

    /// APSR.GE[3:0] live in xpsr bits [19:16]; each corresponds to one byte
    /// lane of a SIMD add/sub and is consumed by SEL. `ge` low nibble = GE[3:0].
    fn set_ge(&mut self, ge: u32) {
        self.xpsr &= !(0xF << 16);
        self.xpsr |= (ge & 0xF) << 16;
    }

    fn get_ge(&self) -> u32 {
        (self.xpsr >> 16) & 0xF
    }

    fn get_overflow(&self) -> bool {
        (self.xpsr >> 28) & 1 == 1
    }

    fn update_nzcv(&mut self, result: u32, carry: bool, overflow: bool) {
        let n = (result >> 31) & 1;
        let z = if result == 0 { 1 } else { 0 };
        let c = if carry { 1 } else { 0 };
        let v = if overflow { 1 } else { 0 };

        self.xpsr &= !(0xF000_0000);
        self.xpsr |= (n << 31) | (z << 30) | (c << 29) | (v << 28);
    }

    #[inline(always)]
    fn check_condition(&self, cond: u8) -> bool {
        let n = (self.xpsr >> 31) & 1 == 1;
        let z = (self.xpsr >> 30) & 1 == 1;
        let c = (self.xpsr >> 29) & 1 == 1;
        let v = (self.xpsr >> 28) & 1 == 1;

        match cond {
            0x0 => z,              // EQ (Equal)
            0x1 => !z,             // NE (Not Equal)
            0x2 => c,              // CS/HS (Carry Set)
            0x3 => !c,             // CC/LO (Carry Clear)
            0x4 => n,              // MI (Minus)
            0x5 => !n,             // PL (Plus)
            0x6 => v,              // VS (Overflow)
            0x7 => !v,             // VC (No Overflow)
            0x8 => c && !z,        // HI (Unsigned Higher)
            0x9 => !c || z,        // LS (Unsigned Lower or Same)
            0xA => n == v,         // GE (Signed Greater or Equal)
            0xB => n != v,         // LT (Signed Less Than)
            0xC => !z && (n == v), // GT (Signed Greater Than)
            0xD => z || (n != v),  // LE (Signed Less or Equal)
            0xE => true,           // AL (Always)
            _ => false,            // Undefined/Reserved
        }
    }

    fn branch_to<B: Bus + ?Sized>(&mut self, addr: u32, bus: &mut B) -> SimResult<()> {
        if (addr & 0xFFFFFFE0) == 0xFFFFFFE0 {
            // EXC_RETURN: 0xFFFFFFF1/F9/FD, and the FP-frame variants E1/E9/ED
            // (bit 4 clear) a core with the FP extension returns.
            self.exception_return(addr, bus)?;
        } else {
            self.pc = addr & !1;
        }
        Ok(())
    }

    /// True if FAULTMASK currently blocks taking the given exception. FAULTMASK
    /// masks everything except NMI (exception 2).
    #[inline]
    fn faultmask_blocks(&self, exc: u32) -> bool {
        self.faultmask && exc != 2
    }

    /// ARMv7-M WFI wake-up condition: a pending exception whose priority would
    /// preempt the current execution priority *if it were unmasked*. This
    /// deliberately ignores PRIMASK — the canonical `__disable_irq(); wfi();`
    /// idle pattern must wake on a pend even though PRIMASK blocks the actual
    /// entry (the core then falls through without taking the exception).
    /// BASEPRI/FAULTMASK still gate: an exception they suppress would not
    /// preempt, so it is not a wake event. Mirrors the takeable-exception break
    /// in `step_batch`, minus the `!self.primask` guard.
    fn wfi_wake_pending(&self) -> bool {
        if !self.any_exception_pending() {
            return false;
        }
        let Some(exc) = self.highest_priority_pending() else {
            return false;
        };
        let exc_prio = self.exception_group_priority(exc);
        let active_prio = self.exception_group_priority(self.active_exception);
        exc_prio < active_prio && !self.masked_by_basepri(exc_prio) && !self.faultmask_blocks(exc)
    }

    /// A compiled backend must interpret the wake boundary before running
    /// a cached block at the instruction following WFE.
    pub fn waiting_for_event(&self) -> bool {
        self.waiting_for_event
    }

    fn event_pending(&self) -> bool {
        self.event_register
            || self
                .nvic_state
                .as_ref()
                .is_some_and(|n| n.event_register.load(Ordering::Relaxed))
    }

    fn consume_event(&mut self) -> bool {
        let local = std::mem::take(&mut self.event_register);
        let shared = self
            .nvic_state
            .as_ref()
            .is_some_and(|n| n.event_register.swap(false, Ordering::Relaxed));
        local || shared
    }

    fn wfe_wake_pending(&self) -> bool {
        if self.event_pending() {
            return true;
        }
        for (word_idx, &word) in self.pending_exceptions.iter().enumerate() {
            let mut mask = word;
            while mask != 0 {
                let exc = word_idx as u32 * 64 + mask.trailing_zeros();
                mask &= mask - 1;
                // CPU pending bits may outlive ICPR/ICER writes. A stale or
                // disabled external line must not wake WFE (SEVONPEND events
                // are latched separately when ISPR transitions).
                if exc >= 16 {
                    if let Some(nvic) = &self.nvic_state {
                        let irq = exc - 16;
                        let idx = (irq / 32) as usize;
                        let bit = 1 << (irq % 32);
                        if (nvic.ispr[idx].load(Ordering::Relaxed)
                            & nvic.iser[idx].load(Ordering::Relaxed)
                            & bit)
                            == 0
                        {
                            continue;
                        }
                    }
                }
                let priority = self.exception_group_priority(exc);
                if !self.masked_by_primask(exc)
                    && priority < self.exception_group_priority(self.active_exception)
                    && !self.masked_by_basepri(priority)
                    && !self.faultmask_blocks(exc)
                {
                    return true;
                }
            }
        }
        false
    }

    /// True when the live `sp` is the Process stack: Thread mode with
    /// CONTROL.SPSEL set. Handler mode always uses MSP.
    #[inline]
    fn use_psp(&self) -> bool {
        self.active_exception == 0 && (self.control & 0x2) != 0
    }

    /// Persist the live `sp` into whichever bank it currently represents.
    /// Call this *before* a transition that changes the selected stack.
    #[inline]
    fn sync_sp_to_bank(&mut self) {
        if self.use_psp() {
            self.psp = self.sp;
        } else {
            self.msp = self.sp;
        }
    }

    /// The stored value of the bank that selection *would* make active now.
    #[inline]
    fn current_stack_value(&self) -> u32 {
        if self.use_psp() {
            self.psp
        } else {
            self.msp
        }
    }

    /// Read MSP regardless of which bank is live.
    #[inline]
    fn read_msp(&self) -> u32 {
        if self.use_psp() {
            self.msp
        } else {
            self.sp
        }
    }

    /// Read PSP regardless of which bank is live.
    #[inline]
    fn read_psp(&self) -> u32 {
        if self.use_psp() {
            self.sp
        } else {
            self.psp
        }
    }

    /// Return from the active exception as if the handler had executed
    /// `bx lr` with the EXC_RETURN value in LR. Used by high-level emulation
    /// of firmware that is not present (the nRF SoftDevice services SVCalls
    /// this way: crate::sd_hle).
    pub fn hle_exception_return<B: Bus + ?Sized>(&mut self, bus: &mut B) -> SimResult<()> {
        let lr = self.lr;
        self.exception_return(lr, bus)
    }

    /// Service an already-pending IRQ on exception return without unstacking
    /// and restacking the interrupted context. Cortex-M calls this tail
    /// chaining. The saved frame remains in place until the final handler
    /// returns to Thread mode (or to the previously active Handler).
    fn tail_chain_pending_irq<B: Bus + ?Sized>(
        &mut self,
        return_to_exception: u32,
        exc_return: u32,
        bus: &mut B,
    ) -> SimResult<bool> {
        // This path intentionally handles configurable external IRQs and the
        // two architected deferred exceptions. Fault escalation and NMI keep
        // using the ordinary entry path so their fault-frame bookkeeping is
        // unchanged.
        if !self.systick_pending_live.load(Ordering::Relaxed) {
            self.pending_exceptions[0] &= !(1 << 15);
        }
        if !self.pendsv_pending_live.load(Ordering::Relaxed) {
            self.pending_exceptions[0] &= !(1 << 14);
        }

        let return_priority = self.exception_group_priority(return_to_exception);
        let mut best: Option<(i32, u32)> = None;
        let pending = self.pending_exceptions;
        for (word_idx, &word) in pending.iter().enumerate() {
            let mut mask = word;
            while mask != 0 {
                let exception = word_idx as u32 * 64 + mask.trailing_zeros();
                mask &= mask - 1;

                if exception != 14 && exception != 15 && exception < 16 {
                    continue;
                }
                if exception >= 16 && !bus.is_nvic_irq_pending(exception) {
                    self.pending_exceptions[(exception / 64) as usize] &=
                        !(1u64 << (exception % 64));
                    continue;
                }

                let priority = self.exception_priority(exception);
                let group_priority = self.group_priority(priority);
                if group_priority >= return_priority
                    || self.masked_by_primask(exception)
                    || self.masked_by_basepri(group_priority)
                    || self.faultmask_blocks(exception)
                    || self.debug_masks_irq(exception)
                {
                    continue;
                }

                best = Some(match best {
                    Some((best_priority, best_exception))
                        if best_priority < priority
                            || (best_priority == priority && best_exception < exception) =>
                    {
                        (best_priority, best_exception)
                    }
                    _ => (priority, exception),
                });
            }
        }

        let Some((_, exception)) = best else {
            return Ok(false);
        };
        let vector_addr = self
            .vtor
            .load(Ordering::SeqCst)
            .wrapping_add(exception.wrapping_mul(4));
        let handler = Self::bus_load(bus, vector_addr, AccessWidth::Word)?;

        self.pending_exceptions[(exception / 64) as usize] &= !(1u64 << (exception % 64));
        if exception == 14 {
            self.pendsv_pending_live.store(false, Ordering::Relaxed);
        } else if exception == 15 {
            self.systick_pending_live.store(false, Ordering::Relaxed);
        }
        bus.clear_nvic_pending(exception);

        self.clear_active_exception();
        self.set_active_exception(exception);
        self.xpsr = (self.xpsr & !0x1FF) | (exception & 0x1FF);
        self.it_state = 0;
        self.it_state_restored = true;
        self.lr = exc_return;
        self.pc = handler & !1;
        if self.fp_ctx.is_some() {
            self.control &= !0x4;
        }
        // Exception return sets the architectural event register even when it
        // chains directly into another handler.
        self.event_register = true;
        Ok(true)
    }

    fn exception_return<B: Bus + ?Sized>(&mut self, exc_return: u32, bus: &mut B) -> SimResult<()> {
        // FAULTMASK is cleared automatically on exception return, except when
        // returning from NMI (exception 2).
        if self.active_exception != 2 {
            self.faultmask = false;
        }

        // We are in Handler mode, so the live `sp` is MSP — capture it.
        self.sync_sp_to_bank();

        // EXC_RETURN bit 2 selects the stack the frame was stacked on:
        // 0 → MSP (returning to a handler or Thread/MSP), 1 → PSP (Thread/PSP).
        let frame_on_psp = (exc_return & 0x4) != 0;
        let frame_ptr = if frame_on_psp { self.psp } else { self.msp };

        let stacked_xpsr = bus.read_u32(frame_ptr.wrapping_add(28) as u64)?;
        let return_to_exception = stacked_xpsr & 0x1FF;
        if self.tail_chain_pending_irq(return_to_exception, exc_return, bus)? {
            return Ok(());
        }

        self.r0 = bus.read_u32(frame_ptr as u64)?;
        self.r1 = bus.read_u32(frame_ptr.wrapping_add(4) as u64)?;
        self.r2 = bus.read_u32(frame_ptr.wrapping_add(8) as u64)?;
        self.r3 = bus.read_u32(frame_ptr.wrapping_add(12) as u64)?;
        self.r12 = bus.read_u32(frame_ptr.wrapping_add(16) as u64)?;
        self.lr = bus.read_u32(frame_ptr.wrapping_add(20) as u64)?;
        self.pc = bus.read_u32(frame_ptr.wrapping_add(24) as u64)? & !1;
        let stack_alignment_padding = if stacked_xpsr & XPSR_STACK_ALIGN != 0 {
            4
        } else {
            0
        };
        // xPSR[9] is metadata in the stacked frame, not a live xPSR bit.
        self.xpsr = stacked_xpsr & !XPSR_STACK_ALIGN;
        self.it_state = Self::itstate_from_xpsr(self.xpsr);
        self.it_state_restored = true;

        // FP extension: EXC_RETURN[4] = 0 marks the extended frame (S0-S15 at
        // +0x20, FPSCR at +0x60, a reserved word at +0x64), and CONTROL.FPCA
        // takes NOT EXC_RETURN[4] (ARMv7-M B1.5.8 ExceptionReturn).
        let mut frame_len = 32;
        if self.fp_ctx.is_some() {
            if exc_return & 0x10 == 0 {
                let lazy_save_pending = self.fp_ctx.as_ref().is_some_and(|fp| fp.lspact());
                if lazy_save_pending {
                    // No handler FP instruction triggered the save. The live
                    // FP registers still belong to the interrupted context,
                    // so discard the reserved stack area without unstacking it.
                    if let Some(fp) = self.fp_ctx.as_ref() {
                        fp.set_lspact(false);
                    }
                } else {
                    for i in 0..16 {
                        self.fpu_s[i] =
                            bus.read_u32(frame_ptr.wrapping_add(0x20 + 4 * i as u32) as u64)?;
                    }
                    self.fpscr = bus.read_u32(frame_ptr.wrapping_add(0x60) as u64)?;
                }
                frame_len = 0x68;
                self.control |= 0x4;
            } else {
                self.control &= !0x4;
            }
        }

        // Advance the bank the frame was popped from.
        let new_sp = frame_ptr
            .wrapping_add(frame_len)
            .wrapping_add(stack_alignment_padding);
        if frame_on_psp {
            self.psp = new_sp;
        } else {
            self.msp = new_sp;
        }

        // Restore active exception from stacked xPSR IPSR bits [8:0].
        // When taking an exception, we saved the previous active_exception in IPSR,
        // so restoring it here correctly handles both non-nested and nested cases.
        self.clear_active_exception();
        let outer = self.xpsr & 0x1FF;
        self.active_depth = if outer == 0 {
            0
        } else {
            self.active_depth.saturating_sub(1)
        };
        self.set_active_exception(outer);

        // On return to Thread mode, CONTROL.SPSEL takes EXC_RETURN[2].
        if self.active_exception == 0 {
            if frame_on_psp {
                self.control |= 0x2;
            } else {
                self.control &= !0x2;
            }
        }

        // Re-point the live `sp` at whichever bank is now selected.
        self.sp = self.current_stack_value();
        // ARM event register is set by exception return, including an ISR
        // that completed before its thread reaches WFE.
        self.event_register = true;

        tracing::debug!(
            "EXC_RETURN: frame={:#010x} restored LR={:#010x} PC={:#010x} active_exc={} sp={:#010x}",
            frame_ptr,
            self.lr,
            self.pc,
            self.active_exception,
            self.sp
        );
        Ok(())
    }
}

/// Thumb-2 wasm-JIT dispatch helpers for `Machine<CortexM>`.
#[cfg(feature = "jit")]
const CORTEX_M_JIT_HOT_THRESHOLD: u32 = 50;

/// Maximum loop-trace iterations per dispatch. Bounds the work one block run
/// can do so the wasm cache stays warm and a dispatch still returns to the
/// scheduler; far below any useful window's cycle budget for a small ALU
/// loop.
#[cfg(feature = "jit")]
const MAX_TRACE_ITERS: u32 = 4096;

/// Thumb batch gates shared by the in-tree JIT (`jit`) and out-of-tree
/// compiled backends (`jit-framework`: the browser adapter). A backend that
/// dispatches its own blocks asks these before running one, so an exception
/// the interpreter would take, or a SysTick edge the block would cross,
/// always ends the compiled window first.
#[cfg(any(feature = "jit", feature = "jit-framework"))]
impl CortexM {
    /// True when a pending exception is takeable *now*: pending, not masked by
    /// PRIMASK/BASEPRI/FAULTMASK, and higher priority than the active
    /// exception. A backend must not run a compiled block while this holds.
    pub fn jit_takeable_exception(&self) -> bool {
        if !self.any_exception_pending() {
            return false;
        }
        let Some(exc) = self.highest_priority_pending() else {
            return false;
        };
        let exc_prio = self.exception_group_priority(exc);
        let active_prio = self.exception_group_priority(self.active_exception);
        !self.masked_by_primask(exc)
            && exc_prio < active_prio
            && !self.masked_by_basepri(exc_prio)
            && !self.faultmask_blocks(exc)
            && !self.debug_masks_irq(exc)
    }

    /// RISC-V `block_would_cross_irq` analogue: a compiled block of `n`
    /// instructions is `n` cycles. If SysTick would underflow (TICKINT edge)
    /// inside that span, interpret instead so exception 15 pends on the same
    /// instruction the interpreter would pend it. Already-takeable exceptions
    /// also refuse the block (the interpreter would trap within one insn).
    pub fn block_would_cross_irq(&self, bus: &dyn Bus, n: u32) -> bool {
        if self.jit_takeable_exception() {
            return true;
        }
        match bus.systick_ticks_until_fire() {
            Some(h) => u64::from(n) >= h,
            None => false,
        }
    }
}

#[cfg(feature = "jit")]
impl CortexM {
    fn jit_gate_allows(&self, bus: &dyn Bus, observers: &[Arc<dyn SimulationObserver>]) -> bool {
        if !observers.is_empty() {
            return false;
        }
        // IT is interpreted insn-by-insn inside `run_jit_loop`; do not
        // disable the whole batch (that skipped compiled code after the IT).
        if bus.logic_tap().is_some_and(|t| t.push_armed()) {
            return false;
        }
        if bus.requires_cycle_accurate() {
            return false;
        }
        // Compiled blocks bypass the MPU check in `load`/`store`/fetch.
        if self.mpu_enforcing() {
            return false;
        }
        if let Some(sb) = bus
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::bus::SystemBus>())
        {
            // A non-default RAM `cpu_writes` policy is enforced by the
            // interpreter's store gate; compiled blocks write `bus.ram.data`
            // directly, so they must not run while it is in force.
            if sb.ram_cpu_writes_gated() {
                return false;
            }
            // Same reasoning, one level up: compiled blocks also bypass the
            // accessors that latch a debug watch, and they run whole blocks
            // without the machine getting a window boundary to stop at. Refuse
            // while ANY watch is armed — store-only watches included, because
            // the gate's job is to keep raw-RAM writes off the path, and the
            // per-batch test is cheaper than reasoning about which block might
            // touch which range. `plan_cpu_window` already clamps to one
            // instruction while a watch is armed; this refusal is
            // defence-in-depth for direct `step_batch` callers.
            if !sb.debug_watches.is_empty() {
                return false;
            }
        }
        true
    }

    fn step_batch_jit(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &crate::SimulationConfig,
        max_count: u32,
    ) -> SimResult<u32> {
        let mut engine = self.jit_engine.take().unwrap_or_else(|| {
            let mut e = crate::cpu::jit_framework::cortex_m::CortexMJitEngine::new(
                CORTEX_M_JIT_HOT_THRESHOLD,
            );
            if config.cortex_m_jit_min_block_instrs != 0 {
                e.set_min_profitable(config.cortex_m_jit_min_block_instrs);
            }
            e
        });
        engine.set_loop_traces(config.cortex_m_jit_loop_traces);
        let out = self.run_jit_loop(&mut engine, bus, observers, config, max_count);
        self.jit_engine = Some(engine);
        out
    }

    fn run_jit_loop(
        &mut self,
        engine: &mut crate::cpu::jit_framework::cortex_m::CortexMJitEngine,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &crate::SimulationConfig,
        max_count: u32,
    ) -> SimResult<u32> {
        use crate::bus::SystemBus;
        use crate::cpu::jit_framework::block_cache::Lookup;

        // Match the interpreter `step_batch` SystemBus arm: advance the
        // in-place cycle accumulator AFTER each retirement, and do not
        // republish CycleClock (MMIO does that via `note_mmio_activity`).
        // The RISC-V JIT publishes before each dispatch and clamps to the
        // next scheduler deadline; Cortex-M interpreter does neither.
        // Computed unconditionally so this loop does not grow another
        // `#[cfg(feature = "event-scheduler")]` site; the bump below is the
        // one place the feature still forks.
        let live_step = u64::from(config.peripheral_tick_interval > 1);

        // The post-chunk halt check is too late when the core is already
        // halted on a hot PC: `Lookup::Ready` would retire the block before
        // that check ran. `step_execute` refuses the fetch. A pending
        // `C_STEP` retires one instruction here so a compiled block cannot
        // run past it.
        if self.debug_step_pending() {
            self.retire_pending_debug_step(bus, observers, config)?;
            return Ok(1);
        }
        if self.debug_halted() {
            return Ok(0);
        }

        let mut retired: u32 = 0;
        while retired < max_count {
            let mut n: u32 = 1;
            if self.jit_takeable_exception() {
                // Match interpreter `step_batch`: at executed==0 a takeable
                // pending exception is DISPATCHED by `step_internal`. After
                // progress, break so `Machine::run` can drain before the
                // next batch takes it. Never `run_ready` while takeable.
                if retired > 0 {
                    break;
                }
                self.step(bus, observers, config)?;
                engine.note_interpreted();
            } else if self.it_state != 0 || self.sleeping || self.waiting_for_event {
                self.step(bus, observers, config)?;
                engine.note_interpreted();
            } else {
                let pc = self.pc as u64;
                match engine.observe(pc) {
                    Lookup::Ready => {
                        // A halt or an armed C_STEP that landed after the
                        // chunk check, before this block runs.
                        if self.debug_batch_break() {
                            break;
                        }
                        let per_iter = engine.ready_iter_instr_count(pc);
                        let mut cap = None;
                        let must_interpret = if let Some(per) = per_iter {
                            // Counted loop trace: cap iterations so this run
                            // fits the batch budget and does not cross a
                            // SysTick edge inside one block.
                            let remaining = max_count.saturating_sub(retired);
                            let mut cap_budget = u64::from(remaining / per);
                            if let Some(h) = bus.systick_ticks_until_fire() {
                                cap_budget = cap_budget.min(h.saturating_sub(1) / u64::from(per));
                            }
                            let c = cap_budget.min(u64::from(MAX_TRACE_ITERS)) as u32;
                            cap = Some(c);
                            // The emitted do-while cannot terminate once
                            // started with cap 0: interpret one instruction
                            // instead, exactly like a block that does not fit
                            // the budget.
                            c == 0
                        } else {
                            let block_n = engine.ready_instr_count(pc).unwrap_or(0);
                            block_n == 0
                                || retired + block_n > max_count
                                || self.block_would_cross_irq(bus, block_n)
                        };
                        if must_interpret {
                            self.step(bus, observers, config)?;
                            engine.note_interpreted();
                        } else {
                            let ran = if let Some(sb) =
                                bus.as_any_mut().and_then(|a| a.downcast_mut::<SystemBus>())
                            {
                                let (actual_n, next_pc, clear_exclusive, needs_interp) =
                                    engine.run_ready(pc, self, &mut sb.ram.data, cap);
                                if clear_exclusive {
                                    self.exclusive_subword = None;
                                }
                                self.pc = next_pc as u32;
                                Some((actual_n, needs_interp))
                            } else {
                                None
                            };
                            match ran {
                                Some((actual_n, needs_interp)) => {
                                    n = actual_n;
                                    if per_iter.is_some() {
                                        if actual_n == 0 {
                                            // A trace that retired nothing
                                            // must not charge or advance the
                                            // pc; rewind and interpret one.
                                            self.pc = pc as u32;
                                            self.step(bus, observers, config)?;
                                            engine.note_interpreted();
                                            n = 1;
                                        } else {
                                            bus.systick_consume_cycles(u64::from(actual_n));
                                            // No chaining: re-dispatch at
                                            // NEXT_PC (the head on cap exit)
                                            // so the cap is recomputed
                                            // against the remaining budget.
                                        }
                                    } else if actual_n == 0 && needs_interp {
                                        self.step(bus, observers, config)?;
                                        engine.note_interpreted();
                                        n = 1;
                                    } else if actual_n > 0 {
                                        bus.systick_consume_cycles(u64::from(actual_n));
                                        if !needs_interp {
                                            // Chain to the next compiled block without
                                            // observe() (hot-counter) or interpreter.
                                            while retired + n < max_count
                                                && !self.debug_batch_break()
                                                && !self.jit_takeable_exception()
                                                && self.it_state == 0
                                            {
                                                let npc = self.pc as u64;
                                                let bn = engine.ready_instr_count(npc).unwrap_or(0);
                                                if bn == 0
                                                    || retired + n + bn > max_count
                                                    || self.block_would_cross_irq(bus, bn)
                                                {
                                                    break;
                                                }
                                                let more = if let Some(sb) = bus
                                                    .as_any_mut()
                                                    .and_then(|a| a.downcast_mut::<SystemBus>())
                                                {
                                                    let (
                                                        extra,
                                                        next_pc,
                                                        clear_exclusive,
                                                        needs_interp,
                                                    ) = engine.run_ready(
                                                        npc,
                                                        self,
                                                        &mut sb.ram.data,
                                                        None,
                                                    );
                                                    if clear_exclusive {
                                                        self.exclusive_subword = None;
                                                    }
                                                    self.pc = next_pc as u32;
                                                    Some((extra, needs_interp))
                                                } else {
                                                    None
                                                };
                                                match more {
                                                    Some((extra, needs_interp)) => {
                                                        if extra > 0 {
                                                            engine.note_chained();
                                                            bus.systick_consume_cycles(u64::from(
                                                                extra,
                                                            ));
                                                        }
                                                        n += extra;
                                                        if extra == 0 || needs_interp {
                                                            break;
                                                        }
                                                    }
                                                    None => break,
                                                }
                                            }
                                        }
                                    }
                                }
                                None => {
                                    self.step(bus, observers, config)?;
                                    engine.note_interpreted();
                                }
                            }
                        }
                    }
                    Lookup::Interpret { promote } => {
                        if promote {
                            if let Some(sb) =
                                bus.as_any().and_then(|a| a.downcast_ref::<SystemBus>())
                            {
                                engine.try_compile_from_bus(pc, sb);
                            }
                        }
                        self.step(bus, observers, config)?;
                        engine.note_interpreted();
                    }
                }
            }

            #[cfg(feature = "event-scheduler")]
            if live_step != 0 && n != 0 {
                if let Some(sb) = bus.as_any_mut().and_then(|a| a.downcast_mut::<SystemBus>()) {
                    sb.current_cycle += live_step * n as u64;
                } else {
                    bus.advance_cycle(live_step * n as u64);
                }
            }
            retired += n;
            if self.sysreset_latched() || self.debug_batch_break() || self.firmware_exit_latched() {
                break;
            }
            if config.idle_fast_forward_enabled && self.idle_fast_forward_budget(bus).is_some() {
                break;
            }
        }
        Ok(retired)
    }

    pub fn jit_stats(&self) -> Option<crate::cpu::jit_framework::cortex_m::EngineStats> {
        self.jit_engine.as_ref().map(|e| e.stats())
    }
}

impl CortexM {
    /// Whether ending the batch at the poll-loop anchor just reached can pay
    /// off. The anchor exists so the machine can prove the loop a fixed point
    /// and skip it ([`Cpu::poll_loop_skip_budget`]); that proof refuses any
    /// iteration that touches a device. When the core's previous arrival at
    /// this same head is known and a device access happened since, the
    /// iteration just run touched a device: the batch runs on instead of
    /// handing the machine a window boundary and a proof that would fail. The
    /// anchor stays set and is refused at the next batch start, like any
    /// anchor the machine did not take, so the detector still backs off.
    ///
    /// Only the cost of a refused proof is saved. No clause that guards
    /// observable behaviour depends on this break: a skip the machine does
    /// take is exact by construction, and every deadline still ends the
    /// window through the plan.
    #[inline]
    fn anchor_may_skip(&mut self, bus: &SystemBus) -> bool {
        let accesses = bus.access_counts().2;
        let pc = self.pc;
        let marks = &mut self.anchor_device_marks;
        if let Some(slot) = marks.iter_mut().find(|(head, _)| *head == pc) {
            let quiet = slot.1 == accesses;
            slot.1 = accesses;
            return quiet;
        }
        marks.rotate_left(1);
        marks[3] = (pc, accesses);
        true
    }
}

impl Cpu for CortexM {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn set_vector_table_base(&mut self, base: u32) -> bool {
        self.set_vtor(base);
        true
    }

    fn svcall_frame_at(&self, handler: u32) -> Option<u32> {
        if self.active_exception == 11 && self.get_pc() & !1 == handler & !1 {
            Some(if self.lr & 4 != 0 { self.psp } else { self.sp })
        } else {
            None
        }
    }

    fn hle_return_from_exception(&mut self, bus: &mut dyn crate::Bus) -> SimResult<bool> {
        self.hle_exception_return(bus)?;
        Ok(true)
    }

    fn fault_capture(&self) -> Option<FaultCapture> {
        let live = self.live_fault_regs()?;
        // The registers as they were when the handler was entered: a handler
        // that acknowledges the fault clears them. On LOCKUP the bits the
        // failed escalation just set are added.
        let regs = match (self.fault_entry.is_some(), self.lockup.is_some()) {
            (true, false) => self.fault_entry_regs,
            (true, true) => FaultRegs {
                hfsr: self.fault_entry_regs.hfsr | live.hfsr,
                cfsr: self.fault_entry_regs.cfsr | live.cfsr,
                mmfar: live.mmfar,
                bfar: live.bfar,
            },
            (false, _) => live,
        };
        let capture = FaultCapture {
            regs,
            entry: self.fault_entry,
            lockup: self.lockup,
            armv6m: self
                .faults
                .as_ref()
                .is_some_and(|f| f.armv6m.load(Ordering::Relaxed)),
        };
        capture.is_fault().then_some(capture)
    }

    #[cfg(feature = "jit")]
    fn jit_engine_stats(&self) -> Option<crate::CpuJitStats> {
        self.jit_stats().map(|s| crate::CpuJitStats {
            compiled: s.compiled,
            block_runs: s.block_runs,
            block_instrs: s.block_instrs,
            interpreted: s.interpreted,
        })
    }

    fn reset(&mut self, bus: &mut dyn Bus) -> SimResult<()> {
        self.pc = 0x0000_0000;
        self.sp = 0x2000_0000;
        self.pending_exceptions = [0; 8];
        self.systick_pending_live.store(false, Ordering::Relaxed);
        self.pendsv_pending_live.store(false, Ordering::Relaxed);
        // Reset is not exception return: no interrupt mask, IT block or
        // exception-return LR from the previous boot may survive. Cortex-M4
        // DUI0553A table 2-1 defines these reset values. General registers
        // remain architecturally UNKNOWN; do not invent a zeroing promise.
        self.primask = false;
        self.basepri = 0;
        self.faultmask = false;
        self.it_state = 0;
        self.xpsr = 0x0100_0000;
        self.lr = u32::MAX;
        self.exclusive_subword = None;
        self.firmware_exit = None;
        self.set_core_sleeping(false);
        self.waiting_for_event = false;
        self.event_register = false;
        if let Some(nvic) = &self.nvic_state {
            nvic.event_register.store(false, Ordering::Relaxed);
            for active in &nvic.iabr {
                active.store(0, Ordering::SeqCst);
            }
        }
        self.active_depth = 0;
        self.set_active_exception(0);
        self.clear_decoded_state();
        self.fault_entry = None;
        self.fault_entry_regs = FaultRegs::default();
        self.lockup = None;
        self.pending_nocp = false;

        // Out of reset the core is in Thread mode using MSP (CONTROL=0); PSP
        // is architecturally UNKNOWN — start it at 0.
        self.control = 0;
        self.psp = 0;
        if let Some(cpacr) = &self.cpacr {
            cpacr.store(0, Ordering::Relaxed);
        }

        let vtor = self.vtor.load(Ordering::SeqCst) as u64;
        // NOT wrapped in `census_bus!`, deliberately. These two are the only
        // discards left in this file and they are named in ALLOWED_DISCARDS,
        // which is keyed on the literal source line — wrapping them changes
        // the text, so the shrink-only guard stops recognising its own two
        // documented exceptions and the whole contract test goes red. The
        // census is a measurement; it does not get to move a guard's goalposts.
        if let Ok(sp) = bus.read_u32(vtor) {
            self.sp = sp;
        }
        if let Ok(pc) = bus.read_u32(vtor + 4) {
            self.pc = pc & !1;
        }
        self.msp = self.sp;

        if let Some(halt) = &self.debug_halt {
            halt.on_cpu_reset();
        }

        Ok(())
    }

    fn get_pc(&self) -> u32 {
        self.pc
    }
    fn set_pc(&mut self, val: u32) {
        self.pc = val & !1;
    }
    fn set_sp(&mut self, val: u32) {
        self.sp = val;
        // Keep the active bank coherent (out-of-reset / external SP loads are
        // on the currently-selected stack).
        self.sync_sp_to_bank();
    }
    fn set_exception_pending(&mut self, exception_num: u32) {
        if trace_exc_enabled() {
            eprintln!("EXC pend num={} pc=0x{:08X}", exception_num, self.pc);
        }
        if exception_num < 512 {
            if exception_num == 15 {
                self.systick_pending_live.store(true, Ordering::Relaxed);
            } else if exception_num == 14 {
                self.pendsv_pending_live.store(true, Ordering::Relaxed);
            }
            let word = &mut self.pending_exceptions[(exception_num / 64) as usize];
            let mask = 1u64 << (exception_num % 64);
            // External IRQ transitions are tracked in NVIC ISPR, including
            // disabled lines. System exceptions have their pending bits here.
            if exception_num < 16
                && *word & mask == 0
                && self
                    .nvic_state
                    .as_ref()
                    .is_some_and(|n| n.sev_on_pend.load(Ordering::Relaxed))
            {
                self.event_register = true;
            }
            *word |= mask;
        }
    }

    fn take_firmware_exit(&mut self) -> Option<u32> {
        self.firmware_exit.take()
    }

    fn supports_semihosting(&self) -> bool {
        true
    }

    fn get_register(&self, id: u8) -> u32 {
        self.read_reg(id)
    }

    fn invalidate_code_caches(&mut self) {
        self.clear_decoded_state();

        #[cfg(feature = "jit")]
        if let Some(jit) = self.jit_engine.as_mut() {
            jit.invalidate_blocks();
        }
    }

    fn set_register(&mut self, id: u8, val: u32) {
        self.write_reg(id, val);
    }

    fn snapshot(&self) -> crate::snapshot::CpuSnapshot {
        crate::snapshot::CpuSnapshot::Arm(crate::snapshot::ArmCpuSnapshot {
            registers: vec![
                self.r0, self.r1, self.r2, self.r3, self.r4, self.r5, self.r6, self.r7, self.r8,
                self.r9, self.r10, self.r11, self.r12, self.sp, self.lr, self.pc,
            ],
            pc: self.pc,
            xpsr: self.xpsr,
            primask: self.primask,
            pending_exceptions: self.pending_exceptions[0],
            pending_exceptions_hi: self.pending_exceptions[1..].to_vec(),
            vtor: self.vtor.load(Ordering::Relaxed),
            waiting_for_event: self.waiting_for_event,
            event_register: self.event_pending(),
        })
    }

    fn apply_snapshot(&mut self, snapshot: &crate::snapshot::CpuSnapshot) {
        // A restore can replace the CODE at an address this core has already
        // decoded, so every cached decode is suspect. `reset()` clears these;
        // the restore path did not, and the t16 RAM fast path makes that
        // sharper because it also caches a whole BLOCK. Same rule upstream
        // applied to the RISC-V spin recovery in 23cce610 — reset AND both
        // restore paths.
        self.clear_decoded_state();
        if let crate::snapshot::CpuSnapshot::Arm(s) = snapshot {
            if s.registers.len() >= 16 {
                self.r0 = s.registers[0];
                self.r1 = s.registers[1];
                self.r2 = s.registers[2];
                self.r3 = s.registers[3];
                self.r4 = s.registers[4];
                self.r5 = s.registers[5];
                self.r6 = s.registers[6];
                self.r7 = s.registers[7];
                self.r8 = s.registers[8];
                self.r9 = s.registers[9];
                self.r10 = s.registers[10];
                self.r11 = s.registers[11];
                self.r12 = s.registers[12];
                self.sp = s.registers[13];
                self.lr = s.registers[14];
                self.pc = s.pc; // Use explicit PC field
            }
            self.xpsr = s.xpsr;
            self.primask = s.primask;
            self.pending_exceptions = [0; 8];
            self.pending_exceptions[0] = s.pending_exceptions;
            for (i, w) in s.pending_exceptions_hi.iter().take(7).enumerate() {
                self.pending_exceptions[i + 1] = *w;
            }
            self.systick_pending_live.store(
                self.pending_exceptions[0] & (1 << 15) != 0,
                Ordering::Relaxed,
            );
            self.pendsv_pending_live.store(
                self.pending_exceptions[0] & (1 << 14) != 0,
                Ordering::Relaxed,
            );
            self.vtor.store(s.vtor, Ordering::Relaxed);
            self.waiting_for_event = s.waiting_for_event;
            self.event_register = s.event_register;
            self.set_core_sleeping(false);
            self.firmware_exit = None;
            if let Some(nvic) = &self.nvic_state {
                nvic.event_register.store(false, Ordering::Relaxed);
            }
        }
    }

    fn get_register_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for i in 0..13 {
            names.push(format!("R{}", i));
        }
        names.push("SP".to_string());
        names.push("LR".to_string());
        names.push("PC".to_string());
        names
    }

    fn index_of_register(&self, name: &str) -> Option<u8> {
        match name.to_uppercase().as_str() {
            "R0" => Some(0),
            "R1" => Some(1),
            "R2" => Some(2),
            "R3" => Some(3),
            "R4" => Some(4),
            "R5" => Some(5),
            "R6" => Some(6),
            "R7" => Some(7),
            "R8" => Some(8),
            "R9" => Some(9),
            "R10" => Some(10),
            "R11" => Some(11),
            "R12" => Some(12),
            "SP" | "R13" => Some(13),
            "LR" | "R14" => Some(14),
            "PC" | "R15" => Some(15),
            "XPSR" => Some(16),
            _ => None,
        }
    }

    fn step(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
    ) -> SimResult<()> {
        self.step_internal(bus, observers, config)
    }

    fn step_batch(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
        max_count: u32,
    ) -> SimResult<u32> {
        if self.debug_step_pending() {
            self.retire_pending_debug_step(bus, observers, config)?;
            return Ok(1);
        }
        self.poll_batch_start();
        #[cfg(feature = "jit")]
        {
            self.jit_enabled = config.cortex_m_jit_enabled;
            if self.jit_enabled && max_count > 1 && self.jit_gate_allows(bus, observers) {
                return self.step_batch_jit(bus, observers, config, max_count);
            }
        }

        // Push-mode logic capture: while armed, the tap clock advances once
        // per retired instruction (BEFORE executing it) so MMIO pad writes
        // stamp with the cycle boundary they become observable at. One Arc
        // clone + flag check per batch when disarmed.
        let tap = bus.logic_tap().filter(|t| t.push_armed());

        // Exact-cycle clock (issue #842) — the ARM counterpart of the
        // `exact_clock` block in `RiscV::step_batch`, which ARM never got.
        // Same contract, cheaper shape (see the accumulator note below).
        //
        // `bus.current_cycle` (and the `CycleClock` published in lock-step with
        // it) is refreshed at machine boundaries, so for the whole of a batch it
        // holds the BATCH-START cycle. Every model that advances lazily off it —
        // nRF52 TIMER/RTC, RP2040 TIMER, SysTick, DWT — therefore reads FROZEN
        // mid-batch, on both the read side (`&self` clock sync) and the write
        // side (`sync_scheduler_peripheral`, which reads `current_cycle`).
        // Firmware polling a free-running counter in a tight loop sees it stop
        // dead for a whole quantum: `TIER1 timer FAIL code=timer-not-advancing`
        // on nrf52832 / nrf52840 / rp2040.
        //
        // Advancing the cycle once per retired instruction makes those accesses
        // cycle-EXACT — instruction `i` of the batch runs at `batch_start + i`,
        // which is what interval 1 already gives, where the batch is one
        // instruction and the boundary refresh does it. That is why this is a
        // fidelity fix and not a heuristic: the poll exits on the same
        // instruction at any tick interval.
        //
        // Only ARM was affected because only ARM lacked this: RISC-V has carried
        // it since its own walk-free migration, which is why no RISC-V board is
        // on the batched-path divergence list.
        //
        // `current_cycle` is its OWN accumulator: it already holds the
        // batch-start cycle on entry, so advancing it in place AFTER each
        // retired instruction spells the whole fix as one read-modify-write
        // (`add [bus+off], reg`) and costs no loop-carried register.
        //
        // That shape is not incidental. Keeping the live cycle in a local and
        // storing it (`live = batch_start; …; bus.current_cycle = live; live +=
        // step`) needs two extra u64s alive across the `step_internal` call, so
        // both spill to the stack every iteration — measured at +3.2% Ir/step on
        // all four boards, over the 3% gate. This form measures clean.
        //
        // `live_step` is 0 at interval 1, making the update a no-op write that
        // leaves `current_cycle` pinned to batch-start for the whole batch —
        // exactly the pre-#842 behaviour, with no test-and-branch per
        // instruction.
        #[cfg(feature = "event-scheduler")]
        let live_step = u64::from(config.peripheral_tick_interval > 1);

        if !config.batch_mode_enabled {
            for i in 0..max_count {
                if let Some(tap) = &tap {
                    tap.bump_clock();
                }
                self.step(bus, observers, config)?;
                // End the batch at the instruction that RECORDED a FLASH op,
                // so `Machine::apply_pending_flash_op` drains it there. Asked
                // through the Bus trait rather than a downcast: this runs per
                // instruction, and the impl short-circuits on its cached bool.
                if bus.has_pending_flash_op() {
                    return Ok(i + 1);
                }
                // Advance AFTER the step: the instruction just retired ran at
                // the cycle already published, and this readies the next one.
                // See the `live_step` block above.
                #[cfg(feature = "event-scheduler")]
                bus.advance_cycle(live_step);
                // A latched SYSRESETREQ ends the batch on the instruction that
                // wrote AIRCR, so the machine boundary applies the reset before
                // anything else retires (see `CortexM::sysreset_signal`).
                if self.sysreset_latched()
                    || self.debug_batch_break()
                    || self.firmware_exit_latched()
                    || tap.as_ref().is_some_and(|t| t.batch_stop_hit())
                {
                    return Ok(i + 1);
                }
                // WFI idle escape: leave the batch once the core is sleeping so
                // `Machine::run` can fast-forward the idle window (mirrors the
                // batch paths below and the RISC-V core).
                if config.idle_fast_forward_enabled && self.idle_fast_forward_budget(bus).is_some()
                {
                    return Ok(i + 1);
                }
            }
            return Ok(max_count);
        }

        let mut executed = 0;

        if let Some(sysbus) = bus.as_any_mut().and_then(|a| a.downcast_mut::<SystemBus>()) {
            let t16_ram_fast = observers.is_empty()
                && sysbus.observers.is_empty()
                && tap.is_none()
                && !trace_insn_enabled()
                && !self.mpu_enforcing();
            while executed < max_count {
                // End the batch early when a takeable exception is pending:
                // its priority must be strictly higher (smaller number) than
                // the currently-active one (or 256 = thread mode baseline).
                // Only ONCE the batch has made progress (`executed > 0`) —
                // at the batch top the pending exception must instead be
                // DISPATCHED by the `step_internal` below (which takes it
                // exactly like the single-step path). Breaking at zero made
                // `Machine::run` return no-progress forever the moment a
                // walk/scheduler-pended IRQ (e.g. SysTick) became takeable
                // between batches, wedging every batched IRQ-driven Cortex-M
                // firmware (walk-free campaign B1 surfaced this — batching is
                // pointless if an armed SysTick freezes the run loop).
                if executed > 0 && self.any_exception_pending() {
                    if let Some(exc) = self.highest_priority_pending() {
                        let exc_prio = self.exception_group_priority(exc);
                        let active_prio = self.exception_group_priority(self.active_exception);
                        if !self.masked_by_primask(exc)
                            && exc_prio < active_prio
                            && !self.masked_by_basepri(exc_prio)
                            && !self.faultmask_blocks(exc)
                            && !self.debug_masks_irq(exc)
                        {
                            break;
                        }
                    }
                }
                // Discovery is only profitable when there is enough batch
                // budget to amortize it. Cycle-accurate boards deliberately
                // arrive with a one-instruction budget; probing there is pure
                // overhead and previously regressed H5/H7/nRF54 by 5-10%.
                // `any_exception_pending()` is upstream's own `(w0|w1|w2|w3) != 0`
                // over the pending bitmap — the same test this port's upstream
                // side had already hoisted behind a helper. Nothing between that
                // check and here mutates `pending_exceptions`, so asking again is
                // equivalent, and it keeps one spelling of the question.
                if t16_ram_fast
                    && !self.debug_batch_break()
                    && !self.any_exception_pending()
                    && self.it_state == 0
                    && max_count - executed >= 8
                {
                    // Never let a multi-instruction chunk retire past an event a
                    // write earlier in this batch armed (no MMIO runs inside a
                    // chunk, so nothing new can be armed during one).
                    let budget = sysbus
                        .pending_wake_left()
                        .map_or(max_count - executed, |left| {
                            (max_count - executed).min(u32::try_from(left).unwrap_or(u32::MAX))
                        });
                    let fast = if config.decode_cache_enabled && budget >= 8 {
                        self.run_t16_cached_fast_paths(sysbus, budget)
                    } else {
                        0
                    };
                    if fast > 0 {
                        #[cfg(feature = "event-scheduler")]
                        {
                            sysbus.current_cycle += live_step * u64::from(fast);
                        }
                        executed += fast;
                        // RAM chunks cannot store DHCSR. A halt or a step
                        // armed before the chunk still ends the batch here.
                        if self.debug_batch_break() {
                            break;
                        }
                        continue;
                    }
                }
                if let Some(tap) = &tap {
                    tap.bump_clock();
                }
                let pc_before = self.pc;
                self.step_internal(sysbus, observers, config)?;
                self.note_poll_step(pc_before);
                // The hot arm. Concrete `SystemBus`, so this is one in-place
                // add on a field, not a virtual call — and deliberately NOT
                // `set_current_cycle`, whose extra job is republishing the
                // `CycleClock`. That republish is an atomic store and belongs
                // on the per-MMIO path (`note_mmio_activity`), not here.
                #[cfg(feature = "event-scheduler")]
                {
                    sysbus.current_cycle += live_step;
                }
                executed += 1;
                if sysbus.has_pending_flash_op() {
                    break;
                }
                // Gap #1 (RISC-V has had this all along): a write that armed a
                // peripheral event leaves it in `pending_schedule` until the
                // post-batch drain. End the batch once its deadline is reached,
                // so a delay-0 EasyDMA completion lands on the next cycle
                // instead of after the rest of a 1024-instruction batch.
                if sysbus.pending_wake_left() == Some(0) {
                    break;
                }
                // A device access under `Machine::exact_batch_boundaries`.
                if sysbus.batch_stop.hit() {
                    break;
                }
                // See the `!batch_mode_enabled` arm: a latched SYSRESETREQ ends
                // the batch here so the reset lands on this exact boundary.
                if self.sysreset_latched()
                    || self.debug_batch_break()
                    || self.firmware_exit_latched()
                    || tap.as_ref().is_some_and(|t| t.batch_stop_hit())
                {
                    break;
                }
                // Taken branches no longer break the batch — the run loop bounds
                // it to the next peripheral tick, so bouncing back through
                // `Machine::run` at every branch was pure overhead. WFI sleep
                // leaves the batch, so the machine can fast-forward the idle
                // window, and so does a poll-loop anchor, so the machine can
                // try to prove and skip the loop.
                if config.idle_fast_forward_enabled
                    && (self.idle_fast_forward_budget(sysbus).is_some()
                        || (self.poll_anchor_ready() && self.anchor_may_skip(sysbus)))
                {
                    break;
                }
            }
        } else {
            while executed < max_count {
                // Same early-out rule as the SystemBus arm above: break only
                // after progress; at the batch top a takeable pending
                // exception is dispatched by `step_internal`, never spun on.
                if executed > 0 && self.any_exception_pending() {
                    if let Some(exc) = self.highest_priority_pending() {
                        let exc_prio = self.exception_group_priority(exc);
                        let active_prio = self.exception_group_priority(self.active_exception);
                        if !self.masked_by_primask(exc)
                            && exc_prio < active_prio
                            && !self.masked_by_basepri(exc_prio)
                            && !self.faultmask_blocks(exc)
                            && !self.debug_masks_irq(exc)
                        {
                            break;
                        }
                    }
                }
                if let Some(tap) = &tap {
                    tap.bump_clock();
                }
                let pc_before = self.pc;
                self.step_internal(bus, observers, config)?;
                self.note_poll_step(pc_before);
                // See the `live_step` block above.
                #[cfg(feature = "event-scheduler")]
                bus.advance_cycle(live_step);
                executed += 1;
                if bus.batch_stop_hit() {
                    break;
                }
                if self.sysreset_latched()
                    || self.debug_batch_break()
                    || self.firmware_exit_latched()
                    || tap.as_ref().is_some_and(|t| t.batch_stop_hit())
                {
                    break;
                }
                if config.idle_fast_forward_enabled
                    && (self.idle_fast_forward_budget(bus).is_some() || self.poll_anchor_ready())
                {
                    break;
                }
            }
        }

        Ok(executed)
    }

    fn poll_loop_anchor_ready(&self) -> bool {
        self.poll_anchor_ready()
    }

    fn poll_loop_skip_budget(&mut self, bus: &dyn Bus, limit: u64) -> Option<(u64, u64)> {
        self.poll_skip_budget(bus, limit)
    }

    fn fast_forward_poll_loop(&mut self, cycles: u64) -> Option<u64> {
        self.poll_fast_forward(cycles)
    }

    fn poll_loop_plan_stores(&self) -> bool {
        self.poll_plan_stores()
    }

    fn stalled_loop_loads(&mut self, bus: &dyn Bus) -> Option<Vec<u64>> {
        self.stalled_loads(bus)
    }

    fn idle_fast_forward_budget(&self, _bus: &dyn Bus) -> Option<u64> {
        // Asked after every interpreted instruction of a batch; a core that
        // is neither in WFE nor WFI answers before the debug-state loads.
        if !self.waiting_for_event && !self.sleeping {
            return None;
        }
        if self.debug_batch_break() {
            return None;
        }
        // Only fast-forward while the core sleeps in WFI and no wake-up event
        // has arrived. A pending wake exception (evaluated ignoring PRIMASK)
        // resumes normal execution: the machine must re-enter `step` so the
        // core either takes the exception or, under PRIMASK, falls through it.
        if self.waiting_for_event {
            return (!self.wfe_wake_pending()).then_some(u64::MAX);
        }
        if !self.sleeping || self.wfi_wake_pending() {
            return None;
        }
        // Cortex-M has no core-local timer to bound the skip (SysTick lives on
        // the bus). Offer an unbounded budget; `Machine::run` clamps it to the
        // next scheduler deadline, exactly as it does for a RISC-V core whose
        // mtimecmp is disabled.
        Some(u64::MAX)
    }

    fn fast_forward_idle_cycles(&mut self, _cycles: u64) {
        // Cortex-M keeps no core-local cycle counter (unlike RISC-V mtime); the
        // machine owns `total_cycles` and advances it. Nothing to do here.
    }
}

/// Half-open ranges overlap. A wrapped range (a store at the top of the
/// address space) is treated as overlapping so a cached decode cannot survive it.
fn store_overlaps(start: u32, end: u32, addr: u32, addr_end: u32) -> bool {
    if end < start || addr_end < addr {
        return true;
    }
    start < addr_end && addr < end
}

/// Width of a Cortex-M data-side memory access.
///
/// The third argument to [`CortexM::load`] / [`CortexM::store`], which are the
/// only two doors through which this core touches the data bus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AccessWidth {
    Byte,
    Half,
    Word,
}

impl CortexM {
    /// The ONE data-side load on this core.
    ///
    /// `bus/accessors.rs` returns `Err(SimulationError::MemoryViolation(addr))`
    /// for any address no memory region or peripheral window covers. This helper
    /// propagates that `Err` to the caller, which propagates it out of
    /// `step_internal` with `?` — the same contract `RiscV::step_internal` has
    /// always had, and the reason the same firmware bug is fatal there.
    ///
    /// It exists so there is exactly one place where a Cortex-M load can decide
    /// what a failed access means. Before it, 41 call sites decided
    /// independently, and every one of them decided "pretend it worked": a
    /// failed load left the destination register holding its previous value and
    /// the run continued green.
    ///
    /// On top of that contract it **latches the faulting address** in
    /// `pending_bus_fault`, which is what lets `step_internal` tell a precise
    /// *data-access* fault — the one ARMv7-M B1.5.14 turns into a BusFault —
    /// apart from a fetch failure. An exception-entry stacking fault
    /// or a vector-table read fault. Those are different architectural
    /// contracts with different status bits, and they stay on the abort path;
    /// see [`CortexM::bus_load`].
    #[inline(always)]
    fn load<B: Bus + ?Sized>(&mut self, bus: &B, addr: u32, width: AccessWidth) -> SimResult<u32> {
        if self.mpu_v8.is_some() && !self.mpu_allows(addr, PERM_READ, false) {
            return Err(self.latch_mpu_denial(addr));
        }
        match Self::bus_load(bus, addr, width) {
            Err(SimulationError::MemoryViolation(a)) => {
                self.pending_bus_fault = Some(AccessCause::Data(a as u32));
                Err(SimulationError::MemoryViolation(a))
            }
            other => other,
        }
    }

    /// The ONE data-side store on this core. Counterpart to [`CortexM::load`];
    /// see that doc for why. A failed store used to vanish at 25 `let _ =
    /// bus.write_*` sites.
    #[inline(always)]
    fn store<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        addr: u32,
        width: AccessWidth,
        value: u32,
    ) -> SimResult<()> {
        if self.mpu_v8.is_some() && !self.mpu_allows(addr, PERM_WRITE, false) {
            return Err(self.latch_mpu_denial(addr));
        }
        match Self::bus_store(bus, addr, width, value) {
            Err(SimulationError::MemoryViolation(a)) => {
                self.pending_bus_fault = Some(AccessCause::Data(a as u32));
                Err(SimulationError::MemoryViolation(a))
            }
            Ok(()) => {
                // The decode cache is keyed only by PC and skips the fetch on
                // a hit. A store that rewrites those bytes (a loader copying a
                // second image over the same RAM, then branching back) must
                // drop the stale decode. RISC-V re-reads the opcode instead.
                self.invalidate_decode_for_store(addr, width);
                Ok(())
            }
            Err(other) => Err(other),
        }
    }

    /// Drop cached decodes whose instruction bytes overlap `[addr, addr+width)`.
    ///
    /// A Thumb instruction is at most 4 bytes, so the only cache slots that can
    /// hold an overlapping decode are the halfword starts at `addr-2`, `addr`,
    /// and `addr+2`. The slot index is the low bits of the PC, so a data store
    /// often lands in the same slot as an unrelated instruction; the tag check
    /// keeps that entry.
    fn invalidate_decode_for_store(&mut self, addr: u32, width: AccessWidth) {
        let size = match width {
            AccessWidth::Byte => 1u32,
            AccessWidth::Half => 2,
            AccessWidth::Word => 4,
        };
        let end = addr.wrapping_add(size);
        let candidates = [
            addr.wrapping_sub(2) & !1,
            addr & !1,
            addr.wrapping_add(2) & !1,
        ];
        for pc in candidates {
            let idx = ((pc >> 1) & 0x0fff) as usize;
            // Borrow the tag and width; copying the whole entry out of the
            // slot costs more than the check on every store.
            let overlaps = self.decode_cache[idx].as_ref().is_some_and(|entry| {
                let start = entry.tag & !1;
                let inst_end = start.wrapping_add(u32::from(entry.pc_increment));
                store_overlaps(start, inst_end, addr, end)
            });
            if overlaps {
                self.decode_cache[idx] = None;
            }
        }
        if let Some(block) = self.t16_fast_block {
            let block_end = block.end.wrapping_add(2);
            if store_overlaps(block.start, block_end, addr, end) {
                self.t16_fast_block = None;
            }
        }
    }

    /// The raw bus load, **without** latching a data fault. Propagates `Err`
    /// exactly like [`CortexM::load`] — it is not a discard — but the failure
    /// will not be escalated into a BusFault.
    ///
    /// Used by the two accesses that are architecturally *not* precise
    /// data-access faults:
    ///   * exception-entry stacking, which on silicon raises
    ///     `BFSR.STKERR` and can end in LOCKUP rather than a recoverable
    ///     handler entry (ARMv7-M B1.5.15);
    ///   * the vector-table read, which raises `HFSR.VECTTBL`.
    ///
    /// Both are separate contracts with their own blast radius; escalating them
    /// here would also risk an unbounded re-entry loop, since the stack or the
    /// vector table is exactly what is broken.
    #[inline(always)]
    fn bus_load<B: Bus + ?Sized>(bus: &B, addr: u32, width: AccessWidth) -> SimResult<u32> {
        Ok(match width {
            AccessWidth::Byte => bus.read_u8(addr as u64)? as u32,
            AccessWidth::Half => bus.read_u16(addr as u64)? as u32,
            AccessWidth::Word => bus.read_u32(addr as u64)?,
        })
    }

    /// The raw bus store, without latching a data fault. See [`CortexM::bus_load`].
    #[inline(always)]
    fn bus_store<B: Bus + ?Sized>(
        bus: &mut B,
        addr: u32,
        width: AccessWidth,
        value: u32,
    ) -> SimResult<()> {
        match width {
            AccessWidth::Byte => bus.write_u8(addr as u64, value as u8),
            AccessWidth::Half => bus.write_u16(addr as u64, value as u16),
            AccessWidth::Word => bus.write_u32(addr as u64, value),
        }
    }

    /// ARMv7-M **execution priority** (B1.5.4 "Execution priority and priority
    /// boosting"): the group priority of the currently executing code, which
    /// an exception must beat (numerically smaller) to be taken.
    ///
    /// It is the minimum of the active exception's group priority and the
    /// three priority-boosting registers: `FAULTMASK` boosts to -1, `PRIMASK`
    /// to 0, and a non-zero `BASEPRI` to its group priority. Thread mode with nothing
    /// boosting is 256, the "lower than anything configurable" baseline the rest
    /// of this file already uses.
    fn execution_priority(&self) -> i32 {
        let mut prio = self.exception_group_priority(self.active_exception);
        if self.faultmask {
            prio = prio.min(-1);
        }
        if self.primask {
            prio = prio.min(0);
        }
        if self.basepri != 0 {
            prio = prio.min(self.group_priority(self.basepri as i32));
        }
        prio
    }

    /// True when PRIMASK blocks taking `exc`.
    ///
    /// With fault modelling **off** this is exactly `self.primask` — the blanket
    /// guard this core has always used, so nothing changes. With it **on**,
    /// PRIMASK is modelled as what ARMv7-M B1.5.4 says it is: a boost of the
    /// execution priority to 0, which by construction cannot mask NMI (-2) or
    /// HardFault (-1). Without this, an escalated HardFault raised inside a
    /// `__disable_irq()` critical section would pend and never dispatch, and the
    /// core would re-execute the faulting instruction forever.
    #[inline(always)]
    fn masked_by_primask(&self, exc: u32) -> bool {
        if !self.primask {
            return false;
        }
        if !self.faults_enabled() {
            return true;
        }
        self.exception_priority(exc) >= 0
    }

    /// ARMv7-M B1.5.14 escalation for a failed instruction fetch or precise data access.
    ///
    /// Records the fault in the status registers firmware actually reads, then
    /// decides between BusFault and HardFault:
    ///
    /// * Instruction fetch sets IBUSERR only. The next two items apply to data.
    /// * `CFSR.BFSR.PRECISERR` (B3.2.15) — the access was synchronous with the
    ///   instruction, so the stacked PC is the faulting instruction.
    /// * `CFSR.BFSR.BFARVALID` + `BFAR` (B3.2.15 / B3.2.17) — BFAR holds the
    ///   address the access faulted on.
    /// * `HFSR.FORCED` (B3.2.16) — set **only** when the fault escalates.
    ///
    /// The escalation rule (B1.5.14): *"a fault occurs and the handler for that
    /// fault is not enabled"*, and *"an exception handler causes a fault for
    /// which the priority is the same as or lower than the currently executing
    /// exception"*. Both collapse to: pend BusFault(5) if `SHCSR.BUSFAULTENA` is
    /// set **and** BusFault's priority beats the current execution priority;
    /// otherwise pend HardFault(3) with `HFSR.FORCED`.
    ///
    /// Returns `false` when even HardFault cannot be taken. On silicon that is
    /// LOCKUP (B1.5.15), which this model does not have; the caller then leaves
    /// the original `Err` to stop the run, rather than pending an exception that
    /// can never dispatch and spinning on the faulting instruction forever.
    fn escalate_bus_fault(&mut self, cause: AccessCause) -> bool {
        let Some(faults) = self.faults.clone() else {
            return false;
        };
        let bits = match cause {
            AccessCause::Fetch => CFSR_BFSR_IBUSERR,
            AccessCause::Data(addr) => {
                faults.bfar.store(addr, Ordering::Relaxed);
                CFSR_BFSR_PRECISERR | CFSR_BFSR_BFARVALID
            }
        };
        faults.cfsr.fetch_or(bits, Ordering::Relaxed);

        let busfault_enabled = faults.shcsr.load(Ordering::Relaxed) & SHCSR_BUSFAULTENA != 0;
        let exec_prio = self.execution_priority();
        let target = if busfault_enabled && self.exception_group_priority(5) < exec_prio {
            5
        } else {
            // Escalated: the HardFault handler needs to know it is standing in
            // for a configurable fault, and CFSR above tells it which one.
            faults.hfsr.fetch_or(HFSR_FORCED, Ordering::Relaxed);
            3
        };
        if self.exception_group_priority(target) >= exec_prio {
            return false; // LOCKUP — see the doc comment.
        }
        if trace_exc_enabled() {
            eprintln!("EXC fault {cause:?} -> exc={} pc=0x{:08X}", target, self.pc);
        }
        if self.vector_catch_halts(crate::peripherals::scs_debug::DEMCR_VC_BUSERR, target) {
            return true;
        }
        self.set_exception_pending(target);
        true
    }

    /// The Armv8-M MPU access check for one access by the current code
    /// (`mpu_v8` must be `Some`). Privileged is Handler mode or CONTROL.nPRIV
    /// clear. A hit in the cached span costs four compares; anything else,
    /// and every access at a negative execution priority (where HFNMIENA
    /// decides whether the MPU applies at all), resolves the region file.
    ///
    /// With the MPU disabled (`CTRL.ENABLE` = 0) no region applies: the
    /// default memory map decides (B3.1), and only the PPB depends on
    /// privilege. That is decided here without the span cache, because the
    /// cache check costs ~34 host instructions per step and almost every
    /// image on an MPU-capable core runs with the MPU off.
    #[inline(always)]
    fn mpu_allows(&mut self, addr: u32, need: u8, fetch: bool) -> bool {
        if !self.mpu_v8.as_deref().is_some_and(|m| m.enabled()) {
            return if fetch {
                // Execute-never in the default map: the Peripheral, Device
                // and System blocks (2, 5, 6, 7), the PPB included.
                (DEFAULT_MAP_XN_BLOCKS >> (addr >> 29)) & 1 == 0
            } else {
                // Every block is read/write; unprivileged code may not
                // touch the PPB.
                !(crate::peripherals::armv8m_mpu::is_ppb(addr)
                    && self.active_exception == 0
                    && self.control & 1 != 0)
            };
        }
        let privileged = self.active_exception != 0 || self.control & 1 == 0;
        let negative_priority = self.faultmask || matches!(self.active_exception, 2 | 3);
        let generation = self.mpu_v8.as_deref().map_or(0, |m| m.generation());
        let slot = if fetch {
            &self.mpu_fetch_span
        } else {
            &self.mpu_data_span
        };
        if !negative_priority && slot.matches(addr, generation, privileged) {
            return slot.perms & need == need;
        }
        self.mpu_resolve(addr, need, fetch, privileged, negative_priority)
    }

    #[inline(never)]
    fn mpu_resolve(
        &mut self,
        addr: u32,
        need: u8,
        fetch: bool,
        privileged: bool,
        negative_priority: bool,
    ) -> bool {
        let Some(mpu) = self.mpu_v8.as_deref() else {
            return true;
        };
        // Probe the second data span only on the slow path. Alternating
        // flash and SRAM hits need no writes or region walks.
        let previous = &self.mpu_previous_data;
        if !fetch && !negative_priority && previous.matches(addr, mpu.generation(), privileged) {
            return previous.perms & need == need;
        }
        let bypass = negative_priority && mpu.ctrl() & CTRL_HFNMIENA == 0;
        let span = mpu.resolve(addr, privileged, bypass);
        if !negative_priority {
            let entry = MpuSpanCache {
                generation: mpu.generation(),
                privileged,
                lo: span.lo,
                hi: span.hi,
                perms: span.perms,
            };
            if fetch {
                self.mpu_fetch_span = entry;
            } else {
                self.mpu_previous_data = self.mpu_data_span;
                self.mpu_data_span = entry;
            }
        }
        span.perms & need == need
    }

    /// Record a data access [`CortexM::mpu_allows`] refused. Unprivileged
    /// code touching the PPB is a precise BusFault (ARMv8-M ARM B3.5.1, the
    /// PPB is privileged-only); anything else the MPU denied is MemManage.
    #[cold]
    fn latch_mpu_denial(&mut self, addr: u32) -> SimulationError {
        if crate::peripherals::armv8m_mpu::is_ppb(addr) {
            self.pending_bus_fault = Some(AccessCause::Data(addr));
        } else {
            self.pending_mem_manage = Some(AccessCause::Data(addr));
        }
        SimulationError::MemoryViolation(u64::from(addr))
    }

    /// True while an Armv8-M MPU is enabled. The Thumb-1 fast paths and the
    /// JIT read and write memory without going through [`CortexM::load`] /
    /// [`CortexM::store`], so they stand down.
    #[inline(always)]
    fn mpu_enforcing(&self) -> bool {
        self.mpu_v8.as_deref().is_some_and(|m| m.enabled())
    }

    /// ARMv7-M B1.5.14 escalation for an access the **MPU denied**.
    ///
    /// Same shape as [`CortexM::escalate_bus_fault`], with MemManage
    /// (exception 4, enabled by `SHCSR.MEMFAULTENA`) in place of BusFault:
    ///
    /// * data access: `CFSR.MMFSR.DACCVIOL` + `MMARVALID`, `MMFAR` = address;
    /// * instruction fetch: `CFSR.MMFSR.IACCVIOL`, MMFAR not written.
    ///
    /// The stacked PC is the faulting instruction either way. Returns `false`
    /// for LOCKUP (B1.5.15).
    fn escalate_mem_manage(&mut self, cause: AccessCause) -> bool {
        let Some(faults) = self.faults.clone() else {
            return false;
        };
        match cause {
            AccessCause::Data(addr) => {
                faults.cfsr.fetch_or(
                    CFSR_MMFSR_DACCVIOL | CFSR_MMFSR_MMARVALID,
                    Ordering::Relaxed,
                );
                faults.mmfar.store(addr, Ordering::Relaxed);
            }
            AccessCause::Fetch => {
                faults.cfsr.fetch_or(CFSR_MMFSR_IACCVIOL, Ordering::Relaxed);
            }
        }
        let memfault_enabled = faults.shcsr.load(Ordering::Relaxed) & SHCSR_MEMFAULTENA != 0;
        let exec_prio = self.execution_priority();
        let target = if memfault_enabled && self.exception_group_priority(4) < exec_prio {
            4
        } else {
            faults.hfsr.fetch_or(HFSR_FORCED, Ordering::Relaxed);
            3
        };
        if self.exception_group_priority(target) >= exec_prio {
            return false; // LOCKUP
        }
        if trace_exc_enabled() {
            eprintln!(
                "EXC mpu fault {:?} -> exc={} pc=0x{:08X}",
                cause, target, self.pc
            );
        }
        if self.vector_catch_halts(crate::peripherals::scs_debug::DEMCR_VC_MMERR, target) {
            return true;
        }
        self.set_exception_pending(target);
        true
    }

    /// ARMv7-M B1.5.14 escalation for an **undefined instruction**.
    ///
    /// Same shape as [`CortexM::escalate_bus_fault`], with UsageFault
    /// in place of BusFault and no fault address — UFSR has no companion to
    /// BFAR:
    ///
    /// * `CFSR.UFSR.UNDEFINSTR` (B3.2.15) — the processor attempted to execute
    ///   an instruction it does not define.
    /// * `HFSR.FORCED` (B3.2.16) — set only when the fault escalates, i.e. when
    ///   `SHCSR.USGFAULTENA` is clear or UsageFault cannot preempt.
    ///
    /// Returns `false` when even HardFault cannot be taken (LOCKUP on silicon,
    /// B1.5.15). The caller then stops the run rather than pending an exception
    /// that can never dispatch and spinning on the faulting instruction.
    fn escalate_usage_fault(&mut self, ufsr_bit: u32) -> bool {
        let Some(faults) = self.faults.clone() else {
            return false;
        };
        faults.cfsr.fetch_or(ufsr_bit, Ordering::Relaxed);

        let usagefault_enabled = faults.shcsr.load(Ordering::Relaxed) & SHCSR_USGFAULTENA != 0;
        let exec_prio = self.execution_priority();
        let target = if usagefault_enabled && self.exception_group_priority(6) < exec_prio {
            6
        } else {
            faults.hfsr.fetch_or(HFSR_FORCED, Ordering::Relaxed);
            3
        };
        if self.exception_group_priority(target) >= exec_prio {
            return false; // LOCKUP — see the doc comment.
        }
        if trace_exc_enabled() {
            eprintln!(
                "EXC usage fault cfsr_bit=0x{:08X} -> exc={} pc=0x{:08X}",
                ufsr_bit, target, self.pc
            );
        }
        let specific = if ufsr_bit == CFSR_UFSR_UNDEFINSTR {
            crate::peripherals::scs_debug::DEMCR_VC_STATERR
        } else if ufsr_bit == CFSR_UFSR_DIVBYZERO {
            crate::peripherals::scs_debug::DEMCR_VC_CHKERR
        } else if ufsr_bit == CFSR_UFSR_NOCP {
            crate::peripherals::scs_debug::DEMCR_VC_NOCPERR
        } else {
            0
        };
        if self.vector_catch_halts(specific, target) {
            return true;
        }
        self.set_exception_pending(target);
        true
    }

    /// One instruction, with ARMv7-M fault escalation layered over
    /// [`CortexM::step_execute`].
    ///
    /// A synchronous bus fault leaves the PC on the faulting instruction and
    /// returns `Ok(())`: the exception is pended here and *dispatched* by the
    /// next `step_execute`, whose entry block stacks a frame whose return
    /// address is the faulting instruction — which is what B1.5.6 requires for a
    /// synchronous fault.
    ///
    /// With fault modelling off (the `LABWIRED_CORTEXM_FAULTS` opt-out) this is
    /// `step_execute` verbatim:
    /// `pending_bus_fault` is only ever written on the error path, and the
    /// `Err` is returned unchanged.
    #[inline(always)]
    fn step_internal<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
    ) -> SimResult<()> {
        match self.step_execute(bus, observers, config) {
            Err(e) => {
                // `take` unconditionally: the latch must not survive into the
                // next step even when escalation is off.
                let undef = std::mem::take(&mut self.pending_undef_instruction);
                let div0 = std::mem::take(&mut self.pending_div0);
                let nocp = std::mem::take(&mut self.pending_nocp);
                let bus_fault = self.pending_bus_fault.take();
                let mpu = self.pending_mem_manage.take();
                if !self.faults_enabled() {
                    return Err(e);
                }
                let escalated = match (bus_fault, undef, div0, nocp) {
                    _ if mpu.is_some() => mpu.map(|cause| self.escalate_mem_manage(cause)),
                    (Some(cause), _, _, _) => Some(self.escalate_bus_fault(cause)),
                    // An undefined instruction escalates to UsageFault, or to
                    // HardFault when UsageFault is not enabled. Escalation
                    // failing means LOCKUP on silicon, so the `Err` stands and
                    // stops the run — which is still incomparably better than
                    // the old behaviour of advancing the PC and continuing.
                    (None, true, _, _) => Some(self.escalate_usage_fault(CFSR_UFSR_UNDEFINSTR)),
                    (None, false, true, _) => Some(self.escalate_usage_fault(CFSR_UFSR_DIVBYZERO)),
                    (None, false, false, true) => Some(self.escalate_usage_fault(CFSR_UFSR_NOCP)),
                    (None, false, false, false) => None,
                };
                match escalated {
                    Some(true) => Ok(()),
                    Some(false) => {
                        // LOCKUP: record it for the fault verdict, then stop.
                        if self.lockup.is_none() {
                            self.lockup = Some(LockupEntry {
                                pc: self.pc,
                                active_exception: self.active_exception,
                            });
                        }
                        Err(e)
                    }
                    None => Err(e),
                }
            }
            ok => ok,
        }
    }

    #[inline(always)]
    fn step_execute<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        _observers: &[Arc<dyn SimulationObserver>],
        config: &SimulationConfig,
    ) -> SimResult<()> {
        if self.debug_halted() {
            return Ok(());
        }
        // A single-cycle reference run must honor WFE too. Sleeping cycles
        // advance devices without fetching another instruction. Acceleration
        // only coalesces these same cycles up to the next scheduler deadline.
        if self.waiting_for_event {
            if !self.wfe_wake_pending() {
                return Ok(());
            }
            self.waiting_for_event = false;
            self.consume_event();
        }
        // A short window (or disabled acceleration) must not retire the
        // resume instruction until the same wake condition as a skip.
        if self.sleeping {
            if !self.wfi_wake_pending() {
                return Ok(());
            }
            self.set_core_sleeping(false);
        }
        // Check for pending exceptions before executing instruction.
        // Use real ARMv7-M priority dispatch: pick the highest-priority
        // pending exception (smallest numeric priority value), and only
        // take it if its priority is strictly higher than the currently
        // active exception's. This is the dispatch path that makes
        // FreeRTOS PendSV-driven context switches behave correctly —
        // PendSV at priority 0xFF only runs when no other ISR is active.
        //
        // Ask "is anything pending at all" FIRST. `highest_priority_pending`
        // walks the pending bitmap through a slice iterator and consults
        // `exception_priority` per set bit; with nothing pending — every
        // instruction of every firmware that is not currently taking an
        // interrupt — it does all of that to return `None`. Measured at 60
        // Ir per instruction on nrf52840, ~26 % of the whole per-step cost
        // (docs/performance/2026-09-17-bus-scheduler-pass.md). The guard is
        // behaviour-preserving by construction: with no bit set the old
        // `unwrap_or(0)` produced `exception_num == 0`, and the `&& exception_num
        // != 0` arm below already made the whole block dead.
        // ICSR.PENDSTCLR clears a pending SysTick in the SCB. Keep the CPU's
        // arbitration bitmap in step with that live, architecturally visible
        // state so a cleared exception cannot still be taken from a stale bit.
        if !self.systick_pending_live.load(Ordering::Relaxed) {
            self.pending_exceptions[0] &= !(1 << 15);
        }
        if !self.pendsv_pending_live.load(Ordering::Relaxed) {
            self.pending_exceptions[0] &= !(1 << 14);
        }
        let exception_num = if self.any_exception_pending() {
            self.highest_priority_pending().unwrap_or(0)
        } else {
            0
        };
        if exception_num != 0 && !self.masked_by_primask(exception_num) {
            let take_prio = self.exception_group_priority(exception_num);
            let active_prio = self.exception_group_priority(self.active_exception);
            let can_take = take_prio < active_prio
                && !self.masked_by_basepri(take_prio)
                && !self.faultmask_blocks(exception_num)
                && !self.debug_masks_irq(exception_num);

            if can_take {
                // For NVIC-routed exceptions (num >= 16): verify the NVIC ISPR bit is
                // still set before taking the exception.  Firmware may have called
                // NVIC_ClearPendingIRQ (writing NVIC ICPR) while the ISR was active,
                // which clears ISPR but leaves our cpu-side `pending_exceptions` stale.
                // Without this check the stale bit causes a spurious second ISR after the
                // real one returns.  On real ARM Cortex-M the hardware never re-latches a
                // pending bit whose ISPR was cleared by software before ISR exit.
                if exception_num >= 16 && !bus.is_nvic_irq_pending(exception_num) {
                    // Stale pending_exceptions bit — drop it without taking the exception.
                    self.pending_exceptions[(exception_num / 64) as usize] &=
                        !(1u64 << (exception_num % 64));
                    // Fall through to normal instruction execution.
                } else {
                    self.exclusive_subword = None;
                    self.pending_exceptions[(exception_num / 64) as usize] &=
                        !(1u64 << (exception_num % 64));
                    if exception_num == 15 {
                        self.systick_pending_live.store(false, Ordering::Relaxed);
                    } else if exception_num == 14 {
                        self.pendsv_pending_live.store(false, Ordering::Relaxed);
                    }

                    // Clear NVIC ISPR for this exception so it isn't immediately re-pended.
                    // On real ARM hardware this happens automatically when the exception is taken.
                    bus.clear_nvic_pending(exception_num);

                    // Capture the entry context BEFORE switching to Handler mode:
                    // which mode/stack we came from determines EXC_RETURN.
                    let entered_from_handler = self.active_exception != 0;
                    let entry_on_psp = self.use_psp();

                    // Perform Stacking on the CURRENT (preempted) stack. With
                    // CONTROL.FPCA set (FP extension) the frame is the
                    // extended one: S0-S15 and FPSCR above the basic eight.
                    let sp = self.sp;
                    let fp_frame = self.fp_ctx.is_some() && self.control & 0x4 != 0;
                    let frame_len = if fp_frame { 0x68 } else { 32 };
                    // When CCR.STKALIGN is enabled, keep exception frames
                    // double-word aligned and record the optional word in
                    // stacked xPSR[9]. Hand-built cores without an SCB use the
                    // architectural reset behavior.
                    let stkalign = self
                        .faults
                        .as_ref()
                        .is_none_or(|faults| faults.ccr_stkalign.load(Ordering::Relaxed));
                    let stack_alignment_padding = if stkalign && sp & 0x4 != 0 { 4 } else { 0 };
                    let frame_ptr = sp
                        .wrapping_sub(frame_len)
                        .wrapping_sub(stack_alignment_padding);

                    // Save the previous active_exception in xPSR IPSR bits [8:0] so that
                    // exception_return can restore the correct nesting level.
                    let mut save_xpsr = self.xpsr_with_itstate(
                        (self.xpsr & !(0x1FF | XPSR_STACK_ALIGN)) | self.active_exception,
                    );
                    if stack_alignment_padding != 0 {
                        save_xpsr |= XPSR_STACK_ALIGN;
                    }

                    // Stack: R0, R1, R2, R3, R12, LR, PC, xPSR (with previous IPSR)
                    let stacked_lr = self.lr;
                    let stacked_pc = self.pc;
                    // Stacking is a data-side store like any other: if the frame
                    // does not fit in mapped memory the write must surface, not
                    // vanish. `exception_return`'s matching unstacking loads have
                    // always propagated with `?`; this makes entry symmetric.
                    // `bus_store`, not `store`: a stacking failure is
                    // BFSR.STKERR / LOCKUP territory (B1.5.15), not a precise
                    // data-access fault, and escalating it would re-enter this
                    // same broken stack forever. See `CortexM::bus_load`.
                    Self::bus_store(bus, frame_ptr, AccessWidth::Word, self.r0)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(4), AccessWidth::Word, self.r1)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(8), AccessWidth::Word, self.r2)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(12), AccessWidth::Word, self.r3)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(16), AccessWidth::Word, self.r12)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(20), AccessWidth::Word, self.lr)?;
                    Self::bus_store(bus, frame_ptr.wrapping_add(24), AccessWidth::Word, self.pc)?;
                    Self::bus_store(
                        bus,
                        frame_ptr.wrapping_add(28),
                        AccessWidth::Word,
                        save_xpsr,
                    )?;
                    if stack_alignment_padding != 0 {
                        // The padding word's value is architecturally
                        // unspecified. Zero it so reads remain deterministic.
                        Self::bus_store(
                            bus,
                            frame_ptr.wrapping_add(frame_len),
                            AccessWidth::Word,
                            0,
                        )?;
                    }
                    if fp_frame {
                        let lazy_save = self.fp_ctx.as_ref().is_some_and(|fp| fp.lspen());
                        if lazy_save {
                            if let Some(fp) = self.fp_ctx.as_ref() {
                                fp.set_fpcar(frame_ptr.wrapping_add(0x20));
                                fp.set_lspact(true);
                            }
                        } else {
                            // With LSPEN clear, save the extended frame during
                            // exception entry instead of deferring it to the
                            // handler's first FP instruction.
                            for i in 0..16 {
                                Self::bus_store(
                                    bus,
                                    frame_ptr.wrapping_add(0x20 + 4 * i as u32),
                                    AccessWidth::Word,
                                    self.fpu_s[i],
                                )?;
                            }
                            Self::bus_store(
                                bus,
                                frame_ptr.wrapping_add(0x60),
                                AccessWidth::Word,
                                self.fpscr,
                            )?;
                            if let Some(fp) = self.fp_ctx.as_ref() {
                                fp.set_fpcar(frame_ptr.wrapping_add(0x20));
                                fp.set_lspact(false);
                            }
                        }
                    }

                    // Bank the preempted stack pointer into its bank (PSP or MSP)
                    // BEFORE entering Handler mode, then switch the live `sp` to MSP.
                    if entry_on_psp {
                        self.psp = frame_ptr;
                    } else {
                        self.msp = frame_ptr;
                    }

                    // Update active exception (→ Handler mode) so nested exceptions
                    // see the correct level. Handler always runs on MSP.
                    self.active_depth += 1;
                    self.set_active_exception(exception_num);
                    self.sp = self.msp;
                    self.it_state = 0;

                    // EXC_RETURN encodes the mode/stack to restore on return:
                    //   0xFFFFFFF1 → return to Handler mode (nested), frame on MSP
                    //   0xFFFFFFF9 → return to Thread/MSP
                    //   0xFFFFFFFD → return to Thread/PSP
                    // An extended (FP) frame clears bit 4 (0xFFFFFFE1/E9/ED),
                    // and the handler starts without an FP context.
                    let exc_return = if entered_from_handler {
                        0xFFFF_FFF1
                    } else if entry_on_psp {
                        0xFFFF_FFFD
                    } else {
                        0xFFFF_FFF9
                    };
                    self.lr = if fp_frame {
                        exc_return & !0x10
                    } else {
                        exc_return
                    };
                    if self.fp_ctx.is_some() {
                        self.control &= !0x4;
                    }

                    // Fault verdict: record the first fault-handler entry — the
                    // frame just stacked and the EXC_RETURN just built. Only
                    // exceptions 3..=6, so ordinary interrupts cost one compare.
                    if (3..=6).contains(&exception_num) && self.fault_entry.is_none() {
                        self.fault_entry_regs = self.live_fault_regs().unwrap_or_default();
                        self.fault_entry = Some(FaultEntry {
                            exception: exception_num,
                            exc_return: self.lr,
                            frame_sp: frame_ptr,
                            frame: StackedFrame {
                                r0: self.r0,
                                r1: self.r1,
                                r2: self.r2,
                                r3: self.r3,
                                r12: self.r12,
                                lr: stacked_lr,
                                pc: stacked_pc,
                                xpsr: save_xpsr,
                            },
                        });
                    }

                    // Jump to ISR handler
                    let vtor = self.vtor.load(Ordering::SeqCst);
                    let vector_addr = vtor.wrapping_add(exception_num.wrapping_mul(4));
                    if trace_exc_enabled() {
                        eprintln!(
                            "EXC take num={} vtor=0x{:08X} vec=0x{:08X} fetch={:?}",
                            exception_num,
                            vtor,
                            vector_addr,
                            bus.read_u32(vector_addr as u64)
                        );
                    }
                    // `bus_load`: a failed vector-table read is HFSR.VECTTBL,
                    // not a precise data-access fault. See `CortexM::bus_load`.
                    let handler = Self::bus_load(bus, vector_addr, AccessWidth::Word)?;
                    self.pc = handler & !1;
                    tracing::debug!(
                        "EXC_ENTRY: exc={} handler={:#010x} frame={:#010x} stacked_lr={:#010x} stacked_pc={:#010x}",
                        exception_num, self.pc, frame_ptr, stacked_lr, stacked_pc
                    );

                    return Ok(());
                } // end else (NVIC ISPR still set — take the exception)
            }
            // Can't take this exception right now (lower priority than active).
            // Fall through and execute the current instruction normally.
        }
        // An MPU-denied fetch (XN region, or no region for unprivileged code)
        // faults before decode, whether or not the decode is cached.
        if self.mpu_v8.is_some() && !self.mpu_allows(self.pc & !1, PERM_EXEC, true) {
            self.pending_mem_manage = Some(AccessCause::Fetch);
            return Err(SimulationError::MemoryViolation(u64::from(self.pc)));
        }
        // Fetch/Decode with optional Cache
        // Check the tag through a borrow before copying the cached payload.
        let cache_idx = ((self.pc >> 1) & 0xFFF) as usize;
        let cache_hit = config.decode_cache_enabled
            && self.decode_cache[cache_idx]
                .as_ref()
                .is_some_and(|e| e.tag == self.pc);

        let (instruction, opcode, mut pc_increment, _cycles) = if cache_hit {
            let e = self.decode_cache[cache_idx]
                .as_ref()
                .expect("cache_hit implies a populated slot");
            (e.instruction, e.opcode, e.pc_increment as u32, e.cycles)
        } else {
            let fetch_pc = self.pc & !1;
            // Only architectural fetches can raise IBUSERR. A fault on the
            // second halfword still stacks the start of the Thumb instruction.
            let mut fetch = |address: u32| {
                bus.read_u16(u64::from(address)).inspect_err(|error| {
                    if matches!(error, SimulationError::MemoryViolation(_)) {
                        self.pending_bus_fault = Some(AccessCause::Fetch);
                    }
                })
            };
            let h1 = fetch(fetch_pc)?;
            let is_32bit = (h1 & 0xE000) == 0xE000 && (h1 & 0x1800) != 0;

            let (instr, op, pincr, cyc) = if is_32bit {
                let h2 = fetch(fetch_pc.wrapping_add(2))?;
                let instr = decode_thumb_32(h1, h2);
                let op = ((h1 as u32) << 16) | h2 as u32;
                (instr, op, 4, 2)
            } else {
                let instr = decode_thumb_16(h1);
                (instr, h1 as u32, 2, 1)
            };

            if config.decode_cache_enabled {
                self.insert_decoded_entry(DecodeCacheEntry {
                    tag: self.pc,
                    instruction: instr,
                    opcode: op,
                    pc_increment: pincr as u8,
                    cycles: cyc,
                });
            }

            (instr, op, pincr as u32, cyc)
        };

        // Per-instruction PC trace gated on LABWIRED_TRACE_INSN env var.
        // Use only for short runs — VERY chatty. Format suitable for grepping:
        //   INSN pc=0xPPPPPPPP op=0xOOOOOOOO
        if self.trace_insn {
            eprintln!("INSN pc=0x{:08X} op=0x{:08X}", self.pc, opcode);
        }

        let retired_pc = self.pc;
        if !_observers.is_empty() {
            for observer in _observers {
                observer.on_step_start(self.pc, opcode);
            }
        }

        let mut execute = true;
        let mut it_block_instruction = false;

        if self.it_state != 0 {
            it_block_instruction = true;
            // Cleared only here, not on every step: the flag is read only for
            // an instruction inside an IT block, and this runs first for each
            // of those. A flag left set by a return outside an IT block is
            // cleared before anything reads it.
            self.it_state_restored = false;
            let cond = self.it_state >> 4;
            execute = self.check_condition(cond);
        }

        if execute {
            #[cfg(debug_assertions)]
            tracing::debug!(
                "PC={:#x}, Opcode={:#04x}, Instr={:?}",
                self.pc,
                opcode,
                instruction
            );

            if instruction.is_vfp() {
                if !self.fp_access_allowed() {
                    return self.raise_nocp();
                }
                self.fp_execute_check(bus)?;
            }

            // Execute
            match instruction {
                Instruction::Bfi { rd, rn, lsb, width } => {
                    pc_increment = self.exec_bfi(rd, rn, lsb, width)?.apply(pc_increment);
                }
                Instruction::Bfc { rd, lsb, width } => {
                    pc_increment = self.exec_bfc(rd, lsb, width)?.apply(pc_increment);
                }
                Instruction::Sbfx { rd, rn, lsb, width } => {
                    pc_increment = self.exec_sbfx(rd, rn, lsb, width)?.apply(pc_increment);
                }
                Instruction::Ubfx { rd, rn, lsb, width } => {
                    pc_increment = self.exec_ubfx(rd, rn, lsb, width)?.apply(pc_increment);
                }
                Instruction::Clz { rd, rm } => {
                    pc_increment = self.exec_clz(rd, rm)?.apply(pc_increment);
                }
                Instruction::Rbit { rd, rm } => {
                    pc_increment = self.exec_rbit(rd, rm)?.apply(pc_increment);
                }
                Instruction::SimdAddSub8 { rd, rn, rm, op } => {
                    pc_increment = self.exec_simd_add_sub8(rd, rn, rm, op)?.apply(pc_increment);
                }
                Instruction::SimdAddSub16 {
                    rd,
                    rn,
                    rm,
                    op,
                    sub,
                } => {
                    pc_increment = self
                        .exec_simd_add_sub16(rd, rn, rm, op, sub)?
                        .apply(pc_increment);
                }
                Instruction::SimdParallel {
                    rd,
                    rn,
                    rm,
                    op1,
                    op2,
                } => {
                    pc_increment = self
                        .exec_simd_parallel(rd, rn, rm, op1, op2)?
                        .apply(pc_increment);
                }
                Instruction::SatArith { rd, rn, rm, op } => {
                    pc_increment = self.exec_sat_arith(rd, rn, rm, op)?.apply(pc_increment);
                }
                Instruction::Usad8 { rd, rn, rm, ra } => {
                    pc_increment = self.exec_usad8(rd, rn, rm, ra)?.apply(pc_increment);
                }
                Instruction::Sel { rd, rn, rm } => {
                    pc_increment = self.exec_sel(rd, rn, rm)?.apply(pc_increment);
                }
                Instruction::Sdiv { rd, rn, rm } => {
                    pc_increment = self.exec_sdiv(rd, rn, rm)?.apply(pc_increment);
                }
                Instruction::Udiv { rd, rn, rm } => {
                    pc_increment = self.exec_udiv(rd, rn, rm)?.apply(pc_increment);
                }
                Instruction::DataProc32 {
                    op,
                    rn,
                    rd,
                    rm,
                    imm5,
                    shift_type,
                    set_flags,
                } => {
                    pc_increment = self
                        .exec_data_proc32(op, rn, rd, rm, imm5, shift_type, set_flags)?
                        .apply(pc_increment);
                }
                Instruction::DataProcImm32 {
                    op,
                    rn,
                    rd,
                    imm12,
                    set_flags,
                } => {
                    pc_increment = self
                        .exec_data_proc_imm32(op, rn, rd, imm12, set_flags)?
                        .apply(pc_increment);
                }
                Instruction::ShiftReg32 {
                    rd,
                    rn,
                    rm,
                    shift_type,
                    set_flags,
                } => {
                    pc_increment = self
                        .exec_shift_reg32(rd, rn, rm, shift_type, set_flags)?
                        .apply(pc_increment);
                }
                Instruction::Movw { rd, imm } => {
                    pc_increment = self.exec_movw(rd, imm)?.apply(pc_increment);
                }
                Instruction::Movt { rd, imm } => {
                    pc_increment = self.exec_movt(rd, imm)?.apply(pc_increment);
                }
                Instruction::LdrImm32 { rt, rn, imm12 } => {
                    pc_increment = self.exec_ldr_imm32(bus, rt, rn, imm12)?.apply(pc_increment);
                }
                Instruction::StrImm32 { rt, rn, imm12 } => {
                    pc_increment = self.exec_str_imm32(bus, rt, rn, imm12)?.apply(pc_increment);
                }
                Instruction::LdrImm32Idx {
                    rt,
                    rn,
                    imm8,
                    pre_index,
                    add,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_ldr_imm32_idx(bus, rt, rn, imm8, pre_index, add, writeback)?
                        .apply(pc_increment);
                }
                Instruction::StrImm32Idx {
                    rt,
                    rn,
                    imm8,
                    pre_index,
                    add,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_str_imm32_idx(bus, rt, rn, imm8, pre_index, add, writeback)?
                        .apply(pc_increment);
                }
                Instruction::Ldrd {
                    rt,
                    rt2,
                    rn,
                    imm8,
                    add_imm,
                    index,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_ldrd(bus, rt, rt2, rn, imm8, add_imm, index, writeback)?
                        .apply(pc_increment);
                }
                Instruction::Strd {
                    rt,
                    rt2,
                    rn,
                    imm8,
                    add_imm,
                    index,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_strd(bus, rt, rt2, rn, imm8, add_imm, index, writeback)?
                        .apply(pc_increment);
                }
                Instruction::Tbb { rn, rm } => {
                    pc_increment = self.exec_tbb(bus, rn, rm)?.apply(pc_increment);
                }
                Instruction::Tbh { rn, rm } => {
                    pc_increment = self.exec_tbh(bus, rn, rm)?.apply(pc_increment);
                }
                Instruction::Unknown32(h1, h2) => {
                    pc_increment = self.exec_unknown32(bus, h1, h2)?.apply(pc_increment);
                }
                Instruction::Nop => { /* Do nothing */ }
                Instruction::Wfi => {
                    pc_increment = self.exec_wfi()?.apply(pc_increment);
                }
                Instruction::Wfe => {
                    if !self.consume_event() && !self.wfe_wake_pending() {
                        self.waiting_for_event = true;
                    }
                }
                Instruction::Sev => {
                    self.event_register = true;
                }
                Instruction::MovImm { rd, imm } => {
                    pc_increment = self
                        .exec_mov_imm(rd, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Cbz { rn, imm } => {
                    pc_increment = self.exec_cbz(rn, imm)?.apply(pc_increment);
                }
                Instruction::Cbnz { rn, imm } => {
                    pc_increment = self.exec_cbnz(rn, imm)?.apply(pc_increment);
                }
                Instruction::Branch { offset } => {
                    pc_increment = self.exec_branch(offset)?.apply(pc_increment);
                }
                Instruction::AddReg { rd, rn, rm } => {
                    pc_increment = self
                        .exec_add_reg(rd, rn, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::AddImm3 { rd, rn, imm } => {
                    pc_increment = self
                        .exec_add_imm3(rd, rn, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::AddImm8 { rd, imm } => {
                    pc_increment = self
                        .exec_add_imm8(rd, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::SubReg { rd, rn, rm } => {
                    pc_increment = self
                        .exec_sub_reg(rd, rn, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::SubImm3 { rd, rn, imm } => {
                    pc_increment = self
                        .exec_sub_imm3(rd, rn, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::SubImm8 { rd, imm } => {
                    pc_increment = self
                        .exec_sub_imm8(rd, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::AddSp { imm } => {
                    pc_increment = self.exec_add_sp(imm)?.apply(pc_increment);
                }
                Instruction::SubSp { imm } => {
                    pc_increment = self.exec_sub_sp(imm)?.apply(pc_increment);
                }
                Instruction::Uxtb { rd, rm } => {
                    pc_increment = self.exec_uxtb(rd, rm)?.apply(pc_increment);
                }
                Instruction::Uxth { rd, rm } => {
                    pc_increment = self.exec_uxth(rd, rm)?.apply(pc_increment);
                }
                Instruction::Sxtb { rd, rm } => {
                    pc_increment = self.exec_sxtb(rd, rm)?.apply(pc_increment);
                }
                Instruction::Sxth { rd, rm } => {
                    pc_increment = self.exec_sxth(rd, rm)?.apply(pc_increment);
                }
                Instruction::ExtendB16 {
                    rd,
                    rn,
                    rm,
                    rotate,
                    signed,
                } => {
                    pc_increment = self
                        .exec_extend_b16(rd, rn, rm, rotate, signed)?
                        .apply(pc_increment);
                }
                Instruction::ExtendW {
                    rd,
                    rn,
                    rm,
                    rotate,
                    op,
                } => {
                    pc_increment = self
                        .exec_extend_w(rd, rn, rm, rotate, op)?
                        .apply(pc_increment);
                }
                Instruction::It { cond, mask } => {
                    self.it_state = (cond << 4) | mask;
                    it_block_instruction = false; // The IT instruction itself doesn't count towards the block's instructions
                }
                Instruction::AddRegHigh { rd, rm } => {
                    pc_increment = self.exec_add_reg_high(rd, rm)?.apply(pc_increment);
                }
                Instruction::CmpImm { rn, imm } => {
                    pc_increment = self.exec_cmp_imm(rn, imm)?.apply(pc_increment);
                }
                Instruction::CmpReg { rn, rm } => {
                    pc_increment = self.exec_cmp_reg(rn, rm)?.apply(pc_increment);
                }
                Instruction::MovReg { rd, rm } => {
                    pc_increment = self.exec_mov_reg(rd, rm)?.apply(pc_increment);
                }
                Instruction::And { rd, rm } => {
                    pc_increment = self
                        .exec_and(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Bic { rd, rm } => {
                    pc_increment = self
                        .exec_bic(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Orr { rd, rm } => {
                    pc_increment = self
                        .exec_orr(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Eor { rd, rm } => {
                    pc_increment = self
                        .exec_eor(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Mvn { rd, rm } => {
                    pc_increment = self
                        .exec_mvn(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Mul { rd, rn } => {
                    pc_increment = self
                        .exec_mul(rd, rn, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Mul32 { rd, rn, rm } => {
                    pc_increment = self.exec_mul32(rd, rn, rm)?.apply(pc_increment);
                }
                Instruction::Cpsie { primask, faultmask } => {
                    pc_increment = self.exec_cpsie(primask, faultmask)?.apply(pc_increment);
                }
                Instruction::Cpsid { primask, faultmask } => {
                    pc_increment = self.exec_cpsid(primask, faultmask)?.apply(pc_increment);
                }
                Instruction::Lsl { rd, rm, imm } => {
                    pc_increment = self
                        .exec_lsl(rd, rm, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Lsr { rd, rm, imm } => {
                    pc_increment = self
                        .exec_lsr(rd, rm, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Asr { rd, rm, imm } => {
                    pc_increment = self
                        .exec_asr(rd, rm, imm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::LslReg { rd, rm } => {
                    pc_increment = self
                        .exec_lsl_reg(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::LsrReg { rd, rm } => {
                    pc_increment = self
                        .exec_lsr_reg(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::AsrReg { rd, rm } => {
                    pc_increment = self
                        .exec_asr_reg(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Adc { rd, rm } => {
                    pc_increment = self
                        .exec_adc(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Sbc { rd, rm } => {
                    pc_increment = self
                        .exec_sbc(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Ror { rd, rm } => {
                    pc_increment = self
                        .exec_ror(rd, rm, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::Rev { rd, rm } => {
                    pc_increment = self.exec_rev(rd, rm)?.apply(pc_increment);
                }
                Instruction::Rev16 { rd, rm } => {
                    pc_increment = self.exec_rev16(rd, rm)?.apply(pc_increment);
                }
                Instruction::RevSh { rd, rm } => {
                    pc_increment = self.exec_rev_sh(rd, rm)?.apply(pc_increment);
                }
                Instruction::Tst { rn, rm } => {
                    pc_increment = self.exec_tst(rn, rm)?.apply(pc_increment);
                }
                Instruction::Cmn { rn, rm } => {
                    pc_increment = self.exec_cmn(rn, rm)?.apply(pc_increment);
                }
                Instruction::Rsbs { rd, rn } => {
                    pc_increment = self
                        .exec_rsbs(rd, rn, it_block_instruction)?
                        .apply(pc_increment);
                }
                Instruction::LdrImm { rt, rn, imm } => {
                    pc_increment = self.exec_ldr_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::StrImm { rt, rn, imm } => {
                    pc_increment = self.exec_str_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::LdrReg { rt, rn, rm } => {
                    pc_increment = self.exec_ldr_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::StrReg { rt, rn, rm } => {
                    pc_increment = self.exec_str_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::LdrLit { rt, imm } => {
                    pc_increment = self.exec_ldr_lit(bus, rt, imm)?.apply(pc_increment);
                }
                Instruction::LdrSp { rt, imm } => {
                    pc_increment = self.exec_ldr_sp(bus, rt, imm)?.apply(pc_increment);
                }
                Instruction::StrSp { rt, imm } => {
                    pc_increment = self.exec_str_sp(bus, rt, imm)?.apply(pc_increment);
                }
                Instruction::AddSpReg { rd, imm } => {
                    pc_increment = self.exec_add_sp_reg(rd, imm)?.apply(pc_increment);
                }
                Instruction::Adr { rd, imm } => {
                    pc_increment = self.exec_adr(rd, imm)?.apply(pc_increment);
                }
                Instruction::Vfp { op } => {
                    pc_increment = self.exec_vfp_generic(op)?.apply(pc_increment);
                }
                Instruction::AdrSub { rd, imm } => {
                    pc_increment = self.exec_adr_sub(rd, imm)?.apply(pc_increment);
                }
                Instruction::AddwImm { rd, rn, imm } => {
                    pc_increment = self.exec_addw_imm(rd, rn, imm)?.apply(pc_increment);
                }
                Instruction::SubwImm { rd, rn, imm } => {
                    pc_increment = self.exec_subw_imm(rd, rn, imm)?.apply(pc_increment);
                }
                Instruction::LdrbImm { rt, rn, imm } => {
                    pc_increment = self.exec_ldrb_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::LdrbReg { rt, rn, rm } => {
                    pc_increment = self.exec_ldrb_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::StrbReg { rt, rn, rm } => {
                    pc_increment = self.exec_strb_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::LdrsbReg { rt, rn, rm } => {
                    pc_increment = self.exec_ldrsb_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::LdrhReg { rt, rn, rm } => {
                    pc_increment = self.exec_ldrh_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::StrhReg { rt, rn, rm } => {
                    pc_increment = self.exec_strh_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::LdrshReg { rt, rn, rm } => {
                    pc_increment = self.exec_ldrsh_reg(bus, rt, rn, rm)?.apply(pc_increment);
                }
                Instruction::StrbImm { rt, rn, imm } => {
                    pc_increment = self.exec_strb_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::LdrhImm { rt, rn, imm } => {
                    pc_increment = self.exec_ldrh_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::StrhImm { rt, rn, imm } => {
                    pc_increment = self.exec_strh_imm(bus, rt, rn, imm)?.apply(pc_increment);
                }
                Instruction::Bkpt { imm8 } => {
                    pc_increment = self.exec_bkpt(bus, imm8)?.apply(pc_increment);
                }
                Instruction::Svc { .. } => {
                    pc_increment = self.exec_svc()?.apply(pc_increment);
                }
                Instruction::Push { registers, m } => {
                    pc_increment = self.exec_push(bus, registers, m)?.apply(pc_increment);
                }
                Instruction::Pop { registers, p } => {
                    pc_increment = self.exec_pop(bus, registers, p)?.apply(pc_increment);
                }
                Instruction::Ldm { rn, registers } => {
                    pc_increment = self.exec_ldm(bus, rn, registers)?.apply(pc_increment);
                }
                Instruction::Stm { rn, registers } => {
                    pc_increment = self.exec_stm(bus, rn, registers)?.apply(pc_increment);
                }
                Instruction::StmdbW {
                    rn,
                    reg_list,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_stmdb_w(bus, rn, reg_list, writeback)?
                        .apply(pc_increment);
                }
                Instruction::StmiaW {
                    rn,
                    reg_list,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_stmia_w(bus, rn, reg_list, writeback)?
                        .apply(pc_increment);
                }
                Instruction::LdmdbW {
                    rn,
                    reg_list,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_ldmdb_w(bus, rn, reg_list, writeback)?
                        .apply(pc_increment);
                }
                Instruction::LdmiaW {
                    rn,
                    reg_list,
                    writeback,
                } => {
                    pc_increment = self
                        .exec_ldmia_w(bus, rn, reg_list, writeback)?
                        .apply(pc_increment);
                }
                Instruction::Bl { offset } => {
                    pc_increment = self.exec_bl(offset)?.apply(pc_increment);
                }
                Instruction::Dls { rn } => {
                    pc_increment = self.exec_dls(rn)?.apply(pc_increment);
                }
                Instruction::Wls { rn, imm } => {
                    pc_increment = self.exec_wls(rn, imm)?.apply(pc_increment);
                }
                Instruction::Le { lr, imm } => {
                    pc_increment = self.exec_le(lr, imm)?.apply(pc_increment);
                }
                Instruction::Csel {
                    rd,
                    rn,
                    rm,
                    cond,
                    op,
                } => {
                    pc_increment = self.exec_csel(rd, rn, rm, cond, op)?.apply(pc_increment);
                }
                Instruction::BranchCond { cond, offset } => {
                    pc_increment = self.exec_branch_cond(cond, offset)?.apply(pc_increment);
                }
                Instruction::Bx { rm } => {
                    pc_increment = self.exec_bx(bus, rm)?.apply(pc_increment);
                }
                Instruction::BlxReg { rm } => {
                    pc_increment = self.exec_blx_reg(bus, rm)?.apply(pc_increment);
                }
                Instruction::Barrier => {
                    pc_increment = self.exec_barrier()?.apply(pc_increment);
                }
                Instruction::Mrs { rd, sysm } => {
                    pc_increment = self.exec_mrs(rd, sysm)?.apply(pc_increment);
                }
                Instruction::Tt { rd, rn, t, a } => {
                    pc_increment = self.exec_tt(rd, rn, t, a)?.apply(pc_increment);
                }
                Instruction::Msr { sysm, rn } => {
                    pc_increment = self.exec_msr(sysm, rn)?.apply(pc_increment);
                }
                Instruction::Smull {
                    rd_lo,
                    rd_hi,
                    rn,
                    rm,
                } => {
                    pc_increment = self.exec_smull(rd_lo, rd_hi, rn, rm)?.apply(pc_increment);
                }
                Instruction::Umull {
                    rd_lo,
                    rd_hi,
                    rn,
                    rm,
                } => {
                    pc_increment = self.exec_umull(rd_lo, rd_hi, rn, rm)?.apply(pc_increment);
                }
                Instruction::Smlal {
                    rd_lo,
                    rd_hi,
                    rn,
                    rm,
                } => {
                    pc_increment = self.exec_smlal(rd_lo, rd_hi, rn, rm)?.apply(pc_increment);
                }
                Instruction::Umlal {
                    rd_lo,
                    rd_hi,
                    rn,
                    rm,
                } => {
                    pc_increment = self.exec_umlal(rd_lo, rd_hi, rn, rm)?.apply(pc_increment);
                }
                Instruction::Umaal {
                    rd_lo,
                    rd_hi,
                    rn,
                    rm,
                } => {
                    pc_increment = self.exec_umaal(rd_lo, rd_hi, rn, rm)?.apply(pc_increment);
                }
                Instruction::Mla { rd, rn, rm, ra } => {
                    pc_increment = self.exec_mla(rd, rn, rm, ra)?.apply(pc_increment);
                }
                Instruction::Mls { rd, rn, rm, ra } => {
                    pc_increment = self.exec_mls(rd, rn, rm, ra)?.apply(pc_increment);
                }
                Instruction::SmlaXy {
                    rd,
                    rn,
                    rm,
                    ra,
                    n_top,
                    m_top,
                    accumulate,
                } => {
                    pc_increment = self
                        .exec_smla_xy(rd, rn, rm, ra, n_top, m_top, accumulate)?
                        .apply(pc_increment);
                }
                instruction @ (Instruction::WordHalfwordMul { .. }
                | Instruction::DualMul { .. }
                | Instruction::TopWordMul { .. }
                | Instruction::SmlalXy { .. }
                | Instruction::SmlaldSld { .. }) => {
                    pc_increment = self.exec_dsp_multiply(instruction)?.apply(pc_increment);
                }
                Instruction::Vldr { sd, rn, imm, add } => {
                    pc_increment = self.exec_vldr(bus, sd, rn, imm, add)?.apply(pc_increment);
                }
                Instruction::Vstr { sd, rn, imm, add } => {
                    pc_increment = self.exec_vstr(bus, sd, rn, imm, add)?.apply(pc_increment);
                }
                Instruction::VmulF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vmul_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VaddF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vadd_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VsubF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vsub_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VdivF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vdiv_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VfmaF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vfma_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VfmsF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vfms_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VfnmaF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vfnma_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VfnmsF32 { sd, sn, sm } => {
                    pc_increment = self.exec_vfnms_f32(sd, sn, sm)?.apply(pc_increment);
                }
                Instruction::VmovSnRt { sn, rt } => {
                    pc_increment = self.exec_vmov_sn_rt(sn, rt)?.apply(pc_increment);
                }
                Instruction::VmovRtSn { rt, sn } => {
                    pc_increment = self.exec_vmov_rt_sn(rt, sn)?.apply(pc_increment);
                }
                Instruction::VmovF32Reg { sd, sm } => {
                    pc_increment = self.exec_vmov_f32_reg(sd, sm)?.apply(pc_increment);
                }
                Instruction::VmovF32Imm { sd, imm_bits } => {
                    pc_increment = self.exec_vmov_f32_imm(sd, imm_bits)?.apply(pc_increment);
                }
                Instruction::VcvtF32FromInt {
                    sd,
                    sm,
                    signed,
                    fbits,
                } => {
                    pc_increment = self
                        .exec_vcvt_f32_from_int(sd, sm, signed, fbits)?
                        .apply(pc_increment);
                }
                Instruction::VcvtIntFromF32 {
                    sd,
                    sm,
                    signed,
                    fbits,
                } => {
                    pc_increment = self
                        .exec_vcvt_int_from_f32(sd, sm, signed, fbits)?
                        .apply(pc_increment);
                }
                Instruction::VfpStoreMultiple {
                    rn,
                    s_first,
                    count,
                    add,
                    wback,
                } => {
                    pc_increment = self
                        .exec_vfp_store_multiple(bus, rn, s_first, count, add, wback)?
                        .apply(pc_increment);
                }
                Instruction::VfpLoadMultiple {
                    rn,
                    s_first,
                    count,
                    add,
                    wback,
                } => {
                    pc_increment = self
                        .exec_vfp_load_multiple(bus, rn, s_first, count, add, wback)?
                        .apply(pc_increment);
                }
                Instruction::Vldr64 { dd, rn, imm, add } => {
                    pc_increment = self.exec_vldr64(bus, dd, rn, imm, add)?.apply(pc_increment);
                }
                Instruction::Vstr64 { dd, rn, imm, add } => {
                    pc_increment = self.exec_vstr64(bus, dd, rn, imm, add)?.apply(pc_increment);
                }
                Instruction::VmovF64Reg { dd, dm } => {
                    pc_increment = self.exec_vmov_f64_reg(dd, dm)?.apply(pc_increment);
                }
                Instruction::VmovDRtRt2 { dm, rt, rt2 } => {
                    pc_increment = self.exec_vmov_d_rt_rt2(dm, rt, rt2)?.apply(pc_increment);
                }
                Instruction::VmovRtRt2D { rt, rt2, dm } => {
                    pc_increment = self.exec_vmov_rt_rt2_d(rt, rt2, dm)?.apply(pc_increment);
                }
                Instruction::VaddF64 { dd, dn, dm } => {
                    pc_increment = self.exec_vadd_f64(dd, dn, dm)?.apply(pc_increment);
                }
                Instruction::VsubF64 { dd, dn, dm } => {
                    pc_increment = self.exec_vsub_f64(dd, dn, dm)?.apply(pc_increment);
                }
                Instruction::VmulF64 { dd, dn, dm } => {
                    pc_increment = self.exec_vmul_f64(dd, dn, dm)?.apply(pc_increment);
                }
                Instruction::VdivF64 { dd, dn, dm } => {
                    pc_increment = self.exec_vdiv_f64(dd, dn, dm)?.apply(pc_increment);
                }
                Instruction::Unknown(op) => {
                    pc_increment = self.exec_unknown(op)?.apply(pc_increment);
                }
            }
        }

        // `it_state_restored`: an exception return in this instruction reloaded
        // ITSTATE for the interrupted code, so it must not advance.
        if it_block_instruction && self.it_state != 0 && !self.it_state_restored {
            // ITSTATEUpdate(): advance the low 5 bits, preserving only firstcond[3:1].
            // Bit 4 of the low field becomes cond[0] for the next instruction, so the full
            // 5-bit field must shift, not just the low nibble. This is what flips THEN/ELSE
            // instructions inside blocks such as `ITTEE`.
            self.it_state = (self.it_state & 0xE0) | (((self.it_state & 0x1F) << 1) & 0x1F);
            if (self.it_state & 0x0F) == 0 {
                self.it_state = 0;
            }
        }

        self.pc = self.pc.wrapping_add(pc_increment);

        // Building the register snapshot is pure waste when nothing observes it,
        // and this runs on every instruction. Gate it on having observers, the
        // same way on_step_start above is gated.
        if !_observers.is_empty() {
            let mut registers = [0u32; 19];
            for (i, reg) in registers.iter_mut().enumerate().take(16) {
                *reg = self.get_register(i as u8);
            }
            registers[16] = self.xpsr;
            // Standard trailer (see `SimulationObserver`): SP then PC. Both
            // already live in the arch block (r13/r15); repeating them here is
            // what lets an arch-agnostic consumer find them.
            registers[17] = self.get_register(13);
            registers[18] = self.pc;

            crate::emit_trace_event(
                _observers,
                labwired_hw_trace::TraceEvent::InstructionRetired {
                    pc: retired_pc,
                    opcode,
                },
            );
            for obs in _observers {
                obs.on_step_end(_cycles, &registers);
            }
        }

        Ok(())
    }
}

// Thumb expand immediate - implements ARM's modified immediate constant expansion
fn thumb_expand_imm(imm12: u32) -> u32 {
    let i = (imm12 >> 11) & 1;
    let imm3 = (imm12 >> 8) & 7;
    let imm8 = imm12 & 0xFF;

    if i == 0 && (imm3 >> 2) == 0 {
        // i:imm3 is 0000, 0001, 0010, 0011.
        // Match repetition patterns:
        match imm3 {
            0 => imm8,                       // 00000000 00000000 00000000 abcdefgh
            1 => (imm8 << 16) | imm8,        // 00000000 abcdefgh 00000000 abcdefgh
            2 => (imm8 << 24) | (imm8 << 8), // abcdefgh 00000000 abcdefgh 00000000
            3 => (imm8 << 24) | (imm8 << 16) | (imm8 << 8) | imm8, // abcdefgh abcdefgh abcdefgh abcdefgh
            _ => unreachable!(),
        }
    } else {
        // Rotated immediate
        // The value to rotate is '1' concatenated with bits 6:0 of imm8.
        let val = 0x80 | (imm8 & 0x7F);
        // The rotation amount 'n' is i:imm3:imm8[7]
        let n = (i << 4) | (imm3 << 1) | (imm8 >> 7);
        val.rotate_right(n)
    }
}

fn add_with_flags(op1: u32, op2: u32) -> (u32, bool, bool) {
    let (res, overflow1) = op1.overflowing_add(op2);
    let carry = overflow1;
    let neg_op1 = (op1 as i32) < 0;
    let neg_op2 = (op2 as i32) < 0;
    let neg_res = (res as i32) < 0;
    let overflow = (neg_op1 == neg_op2) && (neg_res != neg_op1);
    (res, carry, overflow)
}

fn adc_with_flags(op1: u32, op2: u32, carry_in: u32) -> (u32, bool, bool) {
    let (res1, c1) = op1.overflowing_add(op2);
    let (res, c2) = res1.overflowing_add(carry_in);
    let carry = c1 || c2;

    // Overflow: operands have same sign AND result has different sign
    // Effectively (op1 + op2 + carry) overflowed signed range.
    // Approximate check:
    let neg_op1 = (op1 as i32) < 0;
    let neg_op2 = (op2 as i32) < 0;
    let neg_res = (res as i32) < 0;
    // Overflow if inputs same sign, output different
    // Note: Carry_in 0 or 1 usually doesn't change sign logic much, but rigorous check:
    // Sign of (op1 + op2 + carry). It's simpler to rely on basic sign logic or specific algo.
    // ARM ref: Overflow = (op1<31> == op2<31>) && (res<31> != op1<31>)
    // Wait, carry_in effectively adds small value.
    // If op1=MAX, op2=1, c=0 -> overflow pos to neg.
    // Standard V flag logic:
    let overflow = (neg_op1 == neg_op2) && (neg_res != neg_op1);
    (res, carry, overflow)
}

fn sub_with_flags(op1: u32, op2: u32) -> (u32, bool, bool) {
    let (res, borrow) = op1.overflowing_sub(op2);
    let carry = !borrow;
    let neg_op1 = (op1 as i32) < 0;
    let neg_op2 = (op2 as i32) < 0;
    let neg_res = (res as i32) < 0;
    let overflow = (neg_op1 != neg_op2) && (neg_res != neg_op1);
    (res, carry, overflow)
}

fn sbc_with_flags(op1: u32, op2: u32, carry_in: u32) -> (u32, bool, bool) {
    // SBC: op1 - op2 - NOT(carry) = op1 - op2 - (1 - carry)
    let borrow_in = 1 - carry_in;
    let (res1, b1) = op1.overflowing_sub(op2);
    let (res, b2) = res1.overflowing_sub(borrow_in);
    let borrow = b1 || b2;
    let carry = !borrow;

    let neg_op1 = (op1 as i32) < 0;
    let neg_op2 = (op2 as i32) < 0;
    let neg_res = (res as i32) < 0;
    let overflow = (neg_op1 != neg_op2) && (neg_res != neg_op1);
    (res, carry, overflow)
}

#[cfg(test)]
#[path = "cortex_m_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cortex_m/t16_discovery_tests.rs"]
mod t16_discovery_tests;

#[cfg(test)]
#[path = "cortex_m/t16_countdown_tests.rs"]
mod t16_countdown_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "cortex_m/jit_fp_context_tests.rs"]
mod jit_fp_context_tests;
