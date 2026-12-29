// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Xtensa LX7 CPU backend. Glues AR file, PS, SR file with the fetch loop
//! and `Cpu` trait.
//!
//! D1: ALU reg-reg (ADD/SUB/AND/OR/XOR/NEG/ABS/ADDX*/SUBX*), MOVI, NOP/fences, BREAK.
//! D2: Shift exec (SLL/SRL/SRA/SRC/SLLI/SRLI/SRAI) + SAR-setup (SSL/SSR/SSAI/SSA8L/SSA8B).
//! Remaining instruction classes in progress.

use crate::cpu::xtensa_regs::{ArFile, Ps};
use crate::cpu::xtensa_sr::{
    XtensaSrFile, EPC1, EPC2, EPC3, EPC4, EPC5, EPC6, EPC7, EPS2, EPS3, EPS4, EPS5, EPS6, EPS7,
    EXCCAUSE, INTENABLE, INTERRUPT, PS as PS_SR, VECBASE, WINDOWBASE, WINDOWSTART,
};
use crate::decoder::{xtensa, xtensa_length, xtensa_narrow};

/// Decode-cache slot count (direct-mapped by `(pc >> 1) & MASK`). Power of two.
const DECODE_CACHE_SIZE: usize = 8192;
const DECODE_CACHE_MASK: usize = DECODE_CACHE_SIZE - 1;
use crate::snapshot::{CpuSnapshot, XtensaLx7CpuSnapshot};
use crate::{Bus, Cpu, SimResult, SimulationError, SimulationObserver};
use std::sync::Arc;

/// True when executing `ins` provably cannot reach the bus: its `execute` arm
/// dispatches to an `exec_*` helper that takes the bus as `_bus` and never
/// touches it. The IRQ memo (`XtensaLx7::bus_irq_memo`) survives only these;
/// every other instruction -- loads, stores, `L32R`, `RSR`, the `RF*` returns,
/// `BREAK`, and anything not listed, `Unknown` included -- drops it.
///
/// A whitelist, so the unsafe direction is only an entry that should not be
/// here. `bus_free_matches_the_helpers_that_ignore_the_bus` re-derives the list
/// from the source and fails if a listed variant's helper starts using the
/// bus or a new helper-less arm appears.
#[inline]
fn bus_free(ins: &xtensa::Instruction) -> bool {
    use xtensa::Instruction::*;
    matches!(
        ins,
        Abs { .. }
            | AbsS { .. }
            | Add { .. }
            | AddS { .. }
            | Addi { .. }
            | Addmi { .. }
            | Addx2 { .. }
            | Addx4 { .. }
            | Addx8 { .. }
            | And { .. }
            | Ball { .. }
            | Bany { .. }
            | Bbc { .. }
            | Bbci { .. }
            | Bbs { .. }
            | Bbsi { .. }
            | Beq { .. }
            | Beqi { .. }
            | Beqz { .. }
            | Bf { .. }
            | Bge { .. }
            | Bgei { .. }
            | Bgeu { .. }
            | Bgeui { .. }
            | Bgez { .. }
            | Blt { .. }
            | Blti { .. }
            | Bltu { .. }
            | Bltui { .. }
            | Bltz { .. }
            | Bnall { .. }
            | Bne { .. }
            | Bnei { .. }
            | Bnez { .. }
            | Bnone { .. }
            | Bt { .. }
            | Call0 { .. }
            | Call12 { .. }
            | Call4 { .. }
            | Call8 { .. }
            | Callx0 { .. }
            | Callx12 { .. }
            | Callx4 { .. }
            | Callx8 { .. }
            | CeilS { .. }
            | ConstS { .. }
            | Clamps { .. }
            | CmpS { .. }
            | Dsync
            | DivnS { .. }
            | Entry { .. }
            | Esync
            | Extui { .. }
            | Extw
            | FloatS { .. }
            | FloorS { .. }
            | FpAssist { .. }
            | Ill
            | Isync
            | J { .. }
            | Jx { .. }
            | Loop { .. }
            | Loopgtz { .. }
            | Loopnez { .. }
            | MaddS { .. }
            | MaddnS { .. }
            | Max { .. }
            | Maxu { .. }
            | Memw
            | Min { .. }
            | Minu { .. }
            | MovS { .. }
            | Moveqz { .. }
            | MoveqzS { .. }
            | MovfS { .. }
            | Movf { .. }
            | Movgez { .. }
            | MovgezS { .. }
            | Movi { .. }
            | Movltz { .. }
            | MovltzS { .. }
            | Movnez { .. }
            | MovnezS { .. }
            | Movsp { .. }
            | Movt { .. }
            | MovtS { .. }
            | MsubS { .. }
            | Mul16s { .. }
            | Mul16u { .. }
            | MulS { .. }
            | Mull { .. }
            | Mulsh { .. }
            | Muluh { .. }
            | Neg { .. }
            | NegS { .. }
            | Nop
            | Nsa { .. }
            | Nsau { .. }
            | Or { .. }
            | Quos { .. }
            | Quou { .. }
            | Rems { .. }
            | Remu { .. }
            | Rer { .. }
            | Ret
            | Retw
            | Rfr { .. }
            | Rfwo
            | Rfwu
            | Rotw { .. }
            | RoundS { .. }
            | Rsil { .. }
            | Rsync
            | Rur { .. }
            | Salt { .. }
            | Saltu { .. }
            | Sext { .. }
            | Sll { .. }
            | Slli { .. }
            | Sra { .. }
            | Srai { .. }
            | Src { .. }
            | Srl { .. }
            | Srli { .. }
            | Ssa8b { .. }
            | Ssa8l { .. }
            | Ssai { .. }
            | Ssl { .. }
            | Ssr { .. }
            | Sub { .. }
            | SubS { .. }
            | Subx2 { .. }
            | Subx4 { .. }
            | Subx8 { .. }
            | Syscall
            | TruncS { .. }
            | UfloatS { .. }
            | UtruncS { .. }
            | Waiti { .. }
            | Wer { .. }
            | Wfr { .. }
            | Wsr { .. }
            | Wur { .. }
            | Xor { .. }
            | Xsr { .. }
    )
}

/// `execute`'s instruction match arm bodies, one method per arm, grouped by
/// instruction class. The single dispatch `match ins` stays in `execute`; each
/// non-trivial arm calls one `exec_*` method. `#[path]` keeps the submodules
/// inside this file's directory without moving the crate path.
#[path = "xtensa_lx7/exec/mod.rs"]
mod exec;

/// Divide / square-root assist semantics (`div0.s`, `maddn.s`, `divn.s`, …).
#[path = "xtensa_lx7/fp_assist.rs"]
pub(crate) mod fp_assist;

/// CCOUNT time-poll loop fast-forward (see the module doc).
#[path = "xtensa_lx7/poll_loop.rs"]
mod poll_loop;

/// Per-core exception/interrupt configuration (ESP32 vs ESP8266 LX106).
#[path = "xtensa_lx7/core_profile.rs"]
pub mod core_profile;
pub use core_profile::XtensaCoreProfile;

/// Offset of _KernelExceptionVector relative to VECBASE on ESP32-S3 LX7.
///
/// Verified against Zephyr soc/xtensa/esp32s3/linker.ld:
///   `. = 0x300; KEEP(*(.KernelExceptionVector.text));`
/// and the ESP-IDF / FreeRTOS ABI which reads PS and EPC1 directly via RSR
/// for level-1 general exceptions (no EPS1 exists in the ESP32-S3 LX7 config).
const KERNEL_VECTOR_OFFSET: u32 = 0x300;

// ── Interrupt vector offsets (VECBASE-relative) ───────────────────────────────
//
// Verified against:
//   ~/.platformio/packages/toolchain-xtensa-esp32s3/xtensa-esp32s3-elf/
//     sys-include/xtensa/config/core-isa.h
// Constants: XCHAL_INTLEVEL{n}_VECOFS, XCHAL_KERNEL_VECOFS, XCHAL_NMI_VECOFS.
//
// Level 1: uses _KernelExceptionVector (XCHAL_KERNEL_VECOFS = 0x300).
//   Level-1 interrupts share the kernel exception vector; EXCCAUSE=4 (Level1Interrupt)
//   distinguishes them from synchronous exceptions in the handler.
// Level 2: XCHAL_INTLEVEL2_VECOFS = 0x180
// Level 3: XCHAL_INTLEVEL3_VECOFS = 0x1C0
// Level 4: XCHAL_INTLEVEL4_VECOFS = 0x200
// Level 5: XCHAL_INTLEVEL5_VECOFS = 0x240
// Level 6: XCHAL_INTLEVEL6_VECOFS = 0x280  (also Debug vector)
// Level 7: XCHAL_NMI_VECOFS       = 0x2C0  (NMI)
const IRQ_VECTOR_OFFSETS: [u32; 8] = [
    0x000, // level 0: unused (placeholder)
    0x300, // level 1: XCHAL_KERNEL_VECOFS
    0x180, // level 2: XCHAL_INTLEVEL2_VECOFS
    0x1C0, // level 3: XCHAL_INTLEVEL3_VECOFS
    0x200, // level 4: XCHAL_INTLEVEL4_VECOFS
    0x240, // level 5: XCHAL_INTLEVEL5_VECOFS
    0x280, // level 6: XCHAL_INTLEVEL6_VECOFS (Debug)
    0x2C0, // level 7: XCHAL_NMI_VECOFS
];

// ── IRQ priority table ────────────────────────────────────────────────────────
//
// Fixed interrupt priority levels for the 32 CPU interrupt bits on ESP32-S3 LX7.
//
// Verified against:
//   ~/.platformio/packages/toolchain-xtensa-esp32s3/xtensa-esp32s3-elf/
//     sys-include/xtensa/config/core-isa.h
// Constants: XCHAL_INT{n}_LEVEL for n = 0..31.
//
// Bits 0-10: level 1; bit 11: level 3; bit 12-13: level 1; bit 14: level 7 (NMI);
// bit 15: level 3; bit 16: level 5; bits 17-18: level 1; bits 19-21: level 2;
// bits 22-23: level 3; bit 24: level 4; bit 25: level 4; bit 26: level 5;
// bit 27: level 3; bit 28: level 4; bit 29: level 3; bit 30: level 4; bit 31: level 5.
//
// XCHAL_EXCM_LEVEL = 3: PS.EXCM masks interrupt delivery for levels 1..3.
// Levels 4..7 are "high-priority" and are NOT blocked by EXCM.
pub const IRQ_LEVELS: [u8; 32] = [
    1, 1, 1, 1, 1, 1, 1, 1, // 0-7
    1, 1, 1, 3, 1, 1, 7, 3, // 8-15
    5, 1, 1, 2, 2, 2, 3, 3, // 16-23
    4, 4, 5, 3, 4, 3, 4, 5, // 24-31
];

/// EXCCAUSE value for Level-1 interrupt entry (ISA RM §4.4.1.5).
const EXCCAUSE_LEVEL1_INTERRUPT: u8 = 4;

/// XCHAL_EXCM_LEVEL: PS.EXCM blocks delivery of interrupts at levels <= this.
/// Verified from core-isa.h: XCHAL_EXCM_LEVEL = 3.
#[allow(dead_code, reason = "reserved for level-gated interrupt arbitration")]
const EXCM_LEVEL: u8 = 3;

/// Round an `f32` to the nearest integer, ties to even (IEEE-754
/// round-to-nearest-even). Rust's `f32::round` rounds half *away* from zero,
/// so we implement banker's rounding explicitly to match `round.s`, which uses
/// the FPU's default rounding mode.
#[inline]
fn round_half_even(v: f32) -> f32 {
    let floor = v.floor();
    let diff = v - floor;
    if diff < 0.5 {
        floor
    } else if diff > 0.5 {
        floor + 1.0
    } else if (floor as i64) % 2 == 0 {
        floor
    } else {
        floor + 1.0
    }
}

/// One decode-cache slot. `generation == 0` is empty (`cur_decode_gen` is never 0);
/// `bus_free` is [`bus_free`] of `ins`, computed once when the slot is filled.
///
/// `align(32)` pads the 28-byte slot to 32 so the per-instruction lookup
/// indexes with a shift instead of a three-instruction multiply by 28, and no
/// slot straddles a cache line. The table grows from 224 to 256 KiB.
#[derive(Clone, Copy, Debug)]
#[repr(align(32))]
struct DecodeEntry {
    tag: u32,
    generation: u32,
    len: u32,
    bus_free: bool,
    ins: crate::decoder::xtensa::Instruction,
}

// Holds the 32 in `DecodeEntry`'s doc: a variant that grows `Instruction`
// past 16 bytes would silently put the multiply back.
const _: () = assert!(std::mem::size_of::<DecodeEntry>() == 32);

impl DecodeEntry {
    const EMPTY: Self = Self {
        tag: 0,
        generation: 0,
        len: 0,
        bus_free: false,
        ins: crate::decoder::xtensa::Instruction::Nop,
    };
}

/// Per-TCB parked hybrid CALL preserve panes (shadow-window mode).
type TaskPreserveMap = std::collections::HashMap<u32, Vec<Vec<(u8, [u32; 4])>>>;

/// Per-machine entry intercepts for read-only images. Unlike patching a
/// BREAK into the image these leave SPI reads and XIP data loads unchanged.
pub(crate) type EntryHook =
    Arc<dyn Fn(&mut XtensaLx7, &mut dyn Bus) -> SimResult<()> + Send + Sync>;

pub struct XtensaLx7 {
    /// Only the primary CPU of an Arduino-ESP32 World node owns a snapshot.
    pub(crate) world_session:
        Option<crate::peripherals::esp_xtensa_common::rom_thunks::Esp32SessionState>,
    pub(crate) entry_hooks: Vec<(u32, EntryHook)>,
    pub regs: ArFile,
    pub ps: Ps,
    pub sr: XtensaSrFile,
    /// User-Register file (URs accessed via RUR/WUR). 256 entries; the
    /// commonly-used IDs are THREADPTR (231), FCR (232), FSR (233). FCR holds
    /// the FP rounding mode + exception enables; FSR holds the sticky FP
    /// exception flags. We default FCR to round-to-nearest and treat both as
    /// plain storage — the executor never traps on FP exceptions (the GCC
    /// soft-float-free path expected here never enables them).
    pub ur: [u32; 256],
    /// Single-precision FP register file f0..f15, stored as raw u32 bit
    /// patterns so NaN payloads and signed zeros round-trip losslessly through
    /// rfr/wfr and lsi/ssi. The Xtensa LX7 FPU is single-precision only.
    pub fp: [u32; 16],
    /// Exact value of an FR written by `mkdadj.s` / `mksadj.s` / `addexp.s` /
    /// `addexpm.s` when it lies outside f32 (the register holds its IEEE
    /// rounding). Valid only while `fp[i]` still holds the recorded bits; read
    /// back by the next assist op (`divn.s`), so a quotient that overflows or
    /// is subnormal is rounded once. See `fp_assist`.
    fp_wide: [Option<(u32, f64)>; 16],
    /// Boolean registers b0..b15 (Boolean Option), packed one per bit. FP
    /// compares (oeq.s/olt.s/…) write a result bit here; movf.s/movt.s and the
    /// BT/BF branches read it.
    pub br: u16,
    pub pc: u32,
    /// Set by the branch helper when a conditional branch's predicate
    /// fires. Read by the ZOL post-step check to distinguish a branch
    /// that happened to land at LEND (exit, no loop-back) from natural
    /// fall-through to LEND from the last body instruction (loop-back).
    /// Cleared at the start of every step.
    pub branched: bool,
    /// When true, `Cpu::step` is a no-op for this instance — used by
    /// dual-core configs to keep APP_CPU parked until PRO_CPU writes the
    /// app-cpu boot address (mirrors real silicon's reset-hold). Default
    /// false; ESP32 dual-core setup sets it on cpu_secondary at boot.
    pub halted: bool,
    /// Set when the last retired instruction was `WAITI` (PC does not
    /// advance). Subsequent steps take a cheap CCOUNT/IRQ path until a
    /// wake-capable interrupt arrives — important for dual-core APP_CPU
    /// FreeRTOS idle (`vApplicationIdleHook` / idle task Waiti loop).
    waiti_parked: bool,
    /// Vector offsets, interrupt levels and edge-type lines of this core
    /// build. [`XtensaCoreProfile::ESP32`] unless built by [`Self::new_lx106`].
    pub profile: XtensaCoreProfile,
    /// Last sampled level of the bus lines in `profile.edge_irq_mask`, for
    /// rising-edge detection. Always 0 on a profile without edge lines.
    edge_irq_seen: u32,
    /// Faithful windowed-register mode. When true, the CPU uses the REAL
    /// Xtensa window machinery — per-access window-overflow checks that vector
    /// to the firmware's OF{4,8,12} handlers (which spill to the stack save
    /// chain), and RETW underflow to the UF handlers — with NO sim-level
    /// "shadow" spill stack. Requires firmware that installs the window vectors
    /// and builds a proper save chain (i.e. --rom-boot from a real reset).
    /// Default false: fast-boot jumps mid-execution without a primed chain, so
    /// it relies on the shadow mechanism instead.
    pub faithful_windows: bool,
    /// True for the ESP32 APP_CPU (core 1). On real silicon a core's PRID
    /// is fixed hardware (PRO_CPU 0xCDCD → core 0, APP_CPU 0xABAB → core 1)
    /// and survives reset. We remember it so `reset()` restores the right
    /// PRID — otherwise a reset re-news the SR to 0xCDCD, APP_CPU reads
    /// core_id 0, and it corrupts PRO_CPU's per-core FreeRTOS state.
    /// (SMP core identity itself is derived from PRID via `core_id()`.)
    pub app_cpu: bool,
    /// Authoritative per-CALL preserve snapshots (slot, a0..a3). RETW restores
    /// these exactly so outer a4..a7 survive deep wrap; per-slot LIFO remains
    /// for displace/WS only (classic early-boot behavior). NOT mixed into the
    /// per-slot shadow LIFO — that mixing caused steal of outer CALL8 a5 after
    /// the 16-slot window wraps (`esp_intr_alloc` fault).
    pub(crate) call_preserve_stack: Vec<Vec<(u8, [u32; 4])>>,
    /// Windowed register state saved across interrupt entry (dispatch_irq)
    /// and restored on RFE/RFI. Real silicon does not auto-save WB/ARs, but
    /// FreeRTOS Xtensa ports assume balanced windowed CALL/RETW in ISRs; any
    /// imbalance (or our shadow/call_preserve divergence) otherwise returns
    /// to the interrupted frame with the wrong WindowBase (seen: ExitCritical
    /// WB=13 → after timer ISR WB≠13 → NotifyTake a6=&xKernelLock becomes 1).
    irq_window_stack: Vec<IrqWindowFrame>,
    /// Per-TCB hybrid preserve parked when a task is switched out (shadow mode).
    /// Keyed by FreeRTOS TCB address from `pxCurrentTCBs[core]`. Restored on
    /// RFE when that TCB is current again so CALL8 a4..a7 survive NotifyTake
    /// block/wake (ipc_task a5/a6 → flash IPC).
    task_preserve_by_tcb: TaskPreserveMap,
    /// After a windowed ROM thunk returns (CALL+no ENTRY), the caller still
    /// needs to RETW. If we deliver an IRQ in that gap (e.g. ExitCritical
    /// just restored INTLEVEL via `_xtos_set_intlevel`), the ISR can leave
    /// WindowBase wrong. Defer IRQs until the next RETW closes the windowed
    /// call. Cleared on RETW / reset.
    defer_irq_until_retw: bool,
    /// IRAM/flash instruction-fetch slice cache (#119 Phase 1.2).
    fetch_cache: Option<(u64, u64, usize)>,
    /// Decode cache (#124 follow-on): direct-mapped PC → (tag, len, decoded
    /// `Instruction`). The fetch_cache removes the bus dispatch but every
    /// instruction is still re-decoded; the demos' tight busy-loops decode the
    /// same handful of PCs millions of times. Each slot carries the
    /// `cur_decode_gen` it was filled under; any fetch-cache invalidation
    /// (write into a cached code range, IRQ dispatch, snapshot restore) bumps
    /// the generation, lazily voiding every entry without a clear pass.
    /// One fixed-size array of [`DecodeEntry`] (plan step 4): the index is
    /// masked, so the compiler proves it in range and a hit is one bounds-
    /// check-free load of one entry. It was two `Vec`s -- the entries and a
    /// parallel generation array -- with a runtime bounds check on each.
    decode_cache: Box<[DecodeEntry; DECODE_CACHE_SIZE]>,
    /// Never 0: generation 0 marks an empty entry. See [`Self::bump_decode_gen`].
    cur_decode_gen: u32,
    /// `Bus::pending_cpu_irqs` for this core, remembered across instructions
    /// while `in_step_batch` (plan step 2,
    /// `docs/performance/2026-09-24-xtensa-step-loop-plan.md`). `None` = poll.
    ///
    /// Sound only inside `step_batch`: there, nothing but this CPU's own
    /// `step` runs (ticks, the scheduler drain and the other core all run
    /// between batches), so the bus-side IRQ word can change only through this
    /// CPU's own bus accesses. Every one of those drops the memo: an
    /// instruction off the [`bus_free`] whitelist, `dispatch_irq`, a slow-path
    /// fetch, a task-preserve TCB read, a JIT block. Standalone `step` (which
    /// `boundary.rs` calls between peripheral ticks) never uses it.
    bus_irq_memo: Option<u32>,
    in_step_batch: bool,
    /// Last `RSR CCOUNT` seen, for the time-poll loop skip.
    poll: poll_loop::PollTracker,
    /// The skip the last `poll_loop_skip_budget` proved, until applied.
    poll_plan: Option<poll_loop::PollPlan>,
    /// JIT cache (Phase 3.2 pilot — issue #124).
    #[cfg(feature = "jit")]
    pub jit: Option<Box<crate::cpu::xtensa_jit::JitCache>>,
    /// Runtime knob to fully disable the JIT fast-path even when the
    /// `jit` feature is compiled in. Lets the lockstep harness force the
    /// pure-interpreter pass to actually be pure-interpreter, while the
    /// JIT pass shares the same binary. Default `true` (JIT enabled).
    #[cfg(feature = "jit")]
    pub jit_enabled: bool,
}

/// Window control saved at interrupt entry (see `irq_window_stack`).
#[derive(Clone, Debug)]
struct IrqWindowFrame {
    /// Full preserve stack of the interrupted task (pre-spill snapshot).
    /// ISR CALL/RETW can pop live preserve; on same-task RFE we restore this
    /// so RETW can use hybrid preserve for a4..a7 without relying solely on UF.
    call_preserve_stack: Vec<Vec<(u8, [u32; 4])>>,
    /// Logical a1 (SP) at interrupt entry. FreeRTOS may switch tasks inside
    /// the ISR (`_frxt_dispatch`); on RFE the SP then belongs to a different
    /// task and restoring this frame's preserve would graft the old task's
    /// window chain onto the new one (seen: ipc1 running on IDLE1's stack).
    sp_at_entry: u32,
    /// WindowStart before IRQ-entry spill. Spill sets WS=1<<WB so a later
    /// task-switch RETW underflows into the *new* stack; same-task RFE must
    /// put the original WS back or CALL8 a4..a7 (e.g. ipc_task's a5/a6
    /// pointer locals) are lost after NotifyTake returns.
    windowstart_at_entry: u16,
}

impl XtensaLx7 {
    pub fn new() -> Self {
        Self {
            regs: ArFile::new(),
            // HW-verified: PS reset = 0x1F (EXCM=1, INTLEVEL=0xF).
            // Confirmed via OpenOCD `reset halt` on real S3-Zero: ps = 0x0000001f.
            ps: Ps::from_raw(0x1F),
            sr: XtensaSrFile::new(),
            ur: [0u32; 256],
            fp: [0u32; 16],
            fp_wide: [None; 16],
            br: 0,
            pc: 0x4000_0400,
            branched: false,
            halted: false,
            waiti_parked: false,
            world_session: None,
            entry_hooks: Vec::new(),
            profile: XtensaCoreProfile::ESP32,
            edge_irq_seen: 0,
            faithful_windows: false,
            app_cpu: false,
            call_preserve_stack: Vec::new(),
            irq_window_stack: Vec::new(),
            task_preserve_by_tcb: std::collections::HashMap::new(),
            defer_irq_until_retw: false,
            fetch_cache: None,
            // Built through a Vec so the 8192 entries never sit on the stack.
            decode_cache: vec![DecodeEntry::EMPTY; DECODE_CACHE_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("DECODE_CACHE_SIZE entries"),
            cur_decode_gen: 1,
            bus_irq_memo: None,
            in_step_batch: false,
            poll: poll_loop::PollTracker::default(),
            poll_plan: None,
            #[cfg(feature = "jit")]
            jit: None,
            #[cfg(feature = "jit")]
            jit_enabled: true,
        }
    }

    /// Read FP register `f` as an `f32` (decoded from its stored bit pattern).
    #[inline]
    fn fget(&self, f: u8) -> f32 {
        f32::from_bits(self.fp[(f & 0xF) as usize])
    }

    /// Write an `f32` into FP register `f`, storing its raw bit pattern.
    #[inline]
    fn fset(&mut self, f: u8, v: f32) {
        self.fp[(f & 0xF) as usize] = v.to_bits();
    }

    /// Read FP register `f` with the extended range of the divide/sqrt
    /// assist path (see `fp_wide`).
    #[inline]
    fn fget_wide(&self, f: u8) -> f64 {
        let i = (f & 0xF) as usize;
        match self.fp_wide[i] {
            Some((bits, v)) if bits == self.fp[i] => v,
            _ => f32::from_bits(self.fp[i]) as f64,
        }
    }

    /// Write `v` to FP register `f`: its IEEE f32 rounding, plus the exact
    /// value when that rounding is inexact (see `fp_wide`).
    #[inline]
    fn fset_wide(&mut self, f: u8, v: f64) {
        let i = (f & 0xF) as usize;
        let bits = fp_assist::to_f32_bits(v);
        self.fp[i] = bits;
        self.fp_wide[i] = (v.is_finite() && f32::from_bits(bits) as f64 != v).then_some((bits, v));
    }

    /// Void every decode-cache entry lazily. Skips 0 on wrap: generation 0
    /// is what an empty [`DecodeEntry`] carries, so it must never be current.
    #[inline]
    fn bump_decode_gen(&mut self) {
        self.cur_decode_gen = self.cur_decode_gen.wrapping_add(1).max(1);
    }

    /// Drop the IRAM/flash fetch slice cache. Call when the cached
    /// peripheral's contents may have changed (bus write into the
    /// cached range, runtime snapshot restore, IRQ dispatch).
    #[inline]
    fn invalidate_fetch_cache(&mut self) {
        self.fetch_cache = None;
        // Decode cache shares the fetch cache's invalidation conditions: bump
        // the generation so every cached decode is lazily voided (no clear).
        self.bump_decode_gen();
    }

    /// Invalidate the fetch cache iff `addr` (the start byte of an
    /// in-flight bus write) falls inside the cached range. Conservative:
    /// we don't try to be clever about write size — any write into the
    /// cached PC range drops the cache.
    #[inline]
    fn maybe_invalidate_for_write(&mut self, addr: u32) {
        if let Some((start, end, _)) = self.fetch_cache {
            let a = addr as u64;
            if a >= start && a < end {
                self.fetch_cache = None;
            }
        }
        // Decode-cache SMC safety: a store into Xtensa instruction space
        // (>= 0x4000_0000 — IRAM/flash/ROM; DRAM lives below) may rewrite code
        // we've cached the *decoded* form of. The fetch_cache reads live bytes
        // so it's self-healing, but the decode cache isn't — so any code-space
        // write voids the whole decode cache. Data stores (DRAM) skip this, so
        // the cache doesn't thrash on the common path.
        if addr >= 0x4000_0000 {
            self.bump_decode_gen();
        }
    }

    /// Public hook for out-of-band data writes — JIT blocks commit their
    /// stores through the `Bus` without going through [`Self::execute`]'s
    /// `S8i`/`S32i` arms, so the caller must run the same self-modifying-
    /// code invalidation those arms perform. Exposed (rather than making
    /// the JIT callers re-derive the address rule) so the interpreter
    /// stays the single source of truth for when caches go stale.
    #[inline]
    pub fn invalidate_for_data_write(&mut self, addr: u32) {
        self.maybe_invalidate_for_write(addr);
    }

    /// Construct an ESP8266EX LX106 core: [`XtensaCoreProfile::LX106`] vectors,
    /// levels and edge lines, and no register windows.
    ///
    /// LX106 has no windowed-register option (`XCHAL_HAVE_WINDOWED = 0`), so
    /// compiled code is CALL0-only, `PS.WOE` stays 0 and `PS.CALLINC` stays 0
    /// (which is what makes [`RomThunkBank::return_with`] take its CALL0
    /// path). `faithful_windows` turns off the shadow-window bookkeeping that
    /// fast-booted ESP32 images need around interrupts; with no windowed calls
    /// there is nothing for it to track.
    ///
    /// [`RomThunkBank::return_with`]: crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkBank::return_with
    pub fn new_lx106() -> Self {
        let mut cpu = Self::new();
        cpu.profile = XtensaCoreProfile::LX106;
        cpu.sr.write(VECBASE, 0x4010_0000);
        cpu.faithful_windows = true;
        cpu
    }

    /// Construct an APP_CPU instance: PRID reads as 0xABAB (so
    /// `xPortGetCoreID()` returns 1) and the CPU starts halted —
    /// waiting for PRO_CPU to release it via `ets_set_appcpu_boot_addr`.
    pub fn new_app_cpu() -> Self {
        let mut cpu = Self::new();
        cpu.sr = XtensaSrFile::new_app_cpu();
        cpu.halted = true;
        // PRID was set to 0xABAB by new_app_cpu() above, so core_id() == 1.
        // app_cpu is what reset() reads to restore that PRID across a reset.
        cpu.app_cpu = true;
        cpu
    }

    /// Raw instruction encoding at `pc`, for trace observers only.
    ///
    /// Xtensa instructions are 2, 3 or 4 bytes and the decode cache means a
    /// hot step may never touch the bytes at all, so the trace has to go get
    /// them. Widths mirror the fetch path exactly (u16 for narrow, u32
    /// otherwise) so observing a run cannot change which addresses it reads.
    /// A read that fails yields 0 rather than an error: losing one trace word
    /// must never turn into a simulation fault.
    fn raw_word_for_trace(&self, bus: &mut dyn Bus, pc: u32, len: u32) -> u32 {
        let addr = pc as u64;
        if let Some((start, end, ptr_addr)) = self.fetch_cache {
            if addr >= start && addr + 4 <= end {
                let off = (addr - start) as usize;
                // SAFETY: identical invariant to the fetch fast path in
                // `step` — the pointer comes from `Bus::fetch_slice` into a
                // fixed-size RAM backing buffer, the cache is invalidated on
                // any write into the cached range, and `addr + 4 <= end` is
                // bounds-checked above.
                unsafe {
                    let p = (ptr_addr as *const u8).add(off);
                    let w = u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]);
                    return if len == 2 { w & 0xFFFF } else { w };
                }
            }
        }
        if len == 2 {
            bus.read_u16(addr).map(u32::from).unwrap_or(0)
        } else {
            bus.read_u32(addr).unwrap_or(0)
        }
    }

    /// Phase 3.2 pilot (issue #124): attempt to dispatch the current PC to
    /// a JIT-compiled block. Returns `Ok(Some(instr_count))` if the JIT
    /// handled the step (with PC, registers, and CCOUNT already updated),
    /// `Ok(None)` if the PC isn't JIT-compilable and the caller should
    /// proceed with the interpreter, or `Err` if the JIT entered a state
    /// that should propagate as a sim error.
    ///
    /// The caller has already bumped CCOUNT by 1 for this step (see the
    /// pre-fetch block in `step`). When the JIT executes N>1 instructions
    /// we add the remaining `N - 1` cycles here to keep CCOUNT honest.
    #[cfg(feature = "jit")]
    fn try_jit_step(&mut self, bus: &mut dyn Bus) -> SimResult<Option<u32>> {
        use crate::cpu::xtensa_jit::{
            JitCache, FILL_SCREEN_BLOCK_END, FILL_SCREEN_BLOCK_INSTR_COUNT, FILL_SCREEN_BLOCK_PC,
            HOT_BB_PC, LOOPV_CALL8_PC,
        };
        let pc = self.pc;
        if !crate::cpu::xtensa_jit::matches_live_code(bus, pc) {
            return Ok(None);
        }
        if pc == LOOPV_CALL8_PC {
            return self.try_jit_windowed_call(bus);
        }
        if pc == HOT_BB_PC {
            return self.try_jit_multi_op(bus);
        }
        debug_assert_eq!(pc, FILL_SCREEN_BLOCK_PC);
        // Lazy-init the cache the first time we see a JIT-able PC.
        if self.jit.is_none() {
            self.jit = Some(Box::new(JitCache::new()));
        }
        let cache = self.jit.as_mut().expect("jit cache init above");
        let block = match cache.lookup_or_install(pc) {
            Some(b) => b,
            None => return Ok(None),
        };

        // Marshal register state. The fillScreen block uses a2/a3/a8/a9/a10
        // and writes back a2/a3/a11 plus zero–two bytes of memory.
        let a2 = self.regs.read_logical(2);
        let a3 = self.regs.read_logical(3);
        let a8 = self.regs.read_logical(8);
        let a9 = self.regs.read_logical(9);
        let a10 = self.regs.read_logical(10);

        let (exit, a2_n, a3_n, a11_n, pending) = block
            .run(a8, a9, a2, a3, a10)
            .map_err(|e| SimulationError::NotImplemented(format!("xtensa JIT call: {e:#}")))?;

        match exit {
            0 | 1 => {
                // Fall-through OR branch-taken: commit stores, write back regs.
                for (addr, val) in pending {
                    bus.write_u8(addr as u64, val)?;
                }
                self.regs.write_logical(2, a2_n);
                self.regs.write_logical(3, a3_n);
                self.regs.write_logical(11, a11_n);
                self.pc = if exit == 0 {
                    FILL_SCREEN_BLOCK_END
                } else {
                    FILL_SCREEN_BLOCK_PC
                };
                // We executed `FILL_SCREEN_BLOCK_INSTR_COUNT` Xtensa
                // instructions; the outer `step` already counted one, so
                // bump CCOUNT by the remainder. The CCOMPARE0 edge check
                // re-runs implicitly via the same logic the next time
                // `step` is entered (we don't repeat the check here —
                // CCOUNT advancing across a compare value will fire the
                // timer interrupt on the very next outer step's pre-fetch).
                if FILL_SCREEN_BLOCK_INSTR_COUNT > 1 {
                    use crate::cpu::xtensa_sr::CCOUNT;
                    let cc = self.sr.read(CCOUNT);
                    self.sr
                        .write(CCOUNT, cc.wrapping_add(FILL_SCREEN_BLOCK_INSTR_COUNT - 1));
                }
                self.branched = exit == 1;
                Ok(Some(FILL_SCREEN_BLOCK_INSTR_COUNT))
            }
            3 => {
                // Out-of-range bus address: leave state untouched and let
                // the interpreter retry the block from the top so the real
                // bus error surfaces with full fidelity.
                Ok(None)
            }
            other => Err(SimulationError::NotImplemented(format!(
                "xtensa JIT returned unknown side-exit code {other}"
            ))),
        }
    }

    /// Phase 3.6.2 (issue #124): JIT'd windowed CALL8 dispatch for the
    /// `_Z4loopv` call at PC 0x400d4a99 — the dominant hot block (~92%
    /// of all dispatches per Phase 3.0 data).
    ///
    /// # Semantics (must match the [`xtensa::Instruction::Call8`] arm
    /// of [`Self::execute`] byte-for-byte)
    ///
    /// 1. `ret_pc = ((PC + 3) & 0x3FFFFFFF) | (CALLINC << 30)`  (CALLINC=2)
    /// 2. `target = ((PC + 4) & ~3) + offset`
    /// 3. `spill_shadow_on_call(2)` — preserve caller's a0..a7 across the
    ///    upcoming window rotation, and conditionally shadow-save the
    ///    callee's a0..a3 slot if it's already live.
    /// 4. `write_logical(8, ret_pc)` — store return address in caller's a8
    ///    (becomes callee's a0 after ENTRY's rotation).
    /// 5. `PS.CALLINC := 2`
    /// 6. `PC := target`
    ///
    /// Steps 1+2+6 are computed inside the wasm module (all constants for
    /// the LOOPV PC) and returned as `(ret_pc_encoded, target_pc, callinc)`.
    /// Steps 3+4+5 happen here on the Rust side — replicating them inside
    /// wasm would require exposing the full 64-entry AR file plus per-slot
    /// shadow stacks to the wasm sandbox, with no perf upside.
    ///
    /// Returns:
    /// * `Ok(Some(1))` — JIT handled the step (one Xtensa instr executed,
    ///   matching the outer step's already-incremented CCOUNT).
    /// * `Ok(None)` — JIT refused (window-overflow guard or PC drift);
    ///   caller proceeds to interpreter.
    /// * `Err` — wasmtime error or unknown exit code.
    #[cfg(feature = "jit")]
    fn try_jit_windowed_call(&mut self, _bus: &mut dyn Bus) -> SimResult<Option<u32>> {
        use crate::cpu::xtensa_jit::{
            JitCache, EXIT_WINDOWED_REFUSE, LOOPV_CALL8_INSTR_COUNT, WINDOWED_EXIT_TAKEN,
        };
        let pc = self.pc;
        if self.jit.is_none() {
            self.jit = Some(Box::new(JitCache::new()));
        }
        let cache = self.jit.as_mut().expect("jit cache init above");
        let block = match cache.lookup_or_install_windowed(pc) {
            Some(b) => b,
            None => return Ok(None),
        };

        let result = block
            .run(pc, self.regs.windowstart(), self.regs.windowbase())
            .map_err(|e| {
                SimulationError::NotImplemented(format!("xtensa JIT windowed call: {e:#}"))
            })?;

        match result.exit_code {
            x if x == WINDOWED_EXIT_TAKEN => {
                // Apply the architectural side-effects in the same order
                // as the Call8 interpreter arm.
                self.spill_shadow_on_call(result.callinc);
                self.regs.write_logical(8, result.ret_pc_encoded);
                self.ps.set_callinc(result.callinc);
                self.pc = result.target_pc;
                self.branched = true;
                // CCOUNT: one Xtensa instr executed; outer step already
                // bumped CCOUNT by 1, so no further adjustment needed.
                debug_assert_eq!(LOOPV_CALL8_INSTR_COUNT, 1);
                Ok(Some(LOOPV_CALL8_INSTR_COUNT))
            }
            x if x == EXIT_WINDOWED_REFUSE => {
                cache.windowed_refusals += 1;
                Ok(None)
            }
            other => Err(SimulationError::NotImplemented(format!(
                "xtensa windowed-call JIT returned unknown side-exit code {other}"
            ))),
        }
    }

    /// Phase 3.6.3 (issue #124): multi-op BB dispatch for the
    /// `call_start_cpu0` delay loop at PC 0x400829cc.
    ///
    /// The compiled wasm body executes 8 instructions:
    /// `or a10,a5,a5 ; memw ; l8ui a6,a3,0 ; memw ; l8ui a2,a3,1 ;
    /// extui a2,a2,0,8 ; and a2,a2,a6 ; l32r a8,...` and exits with
    /// PC at 0x400829e4 (the `callx8` terminator). The host pre-reads
    /// the two byte values (`mem8[a3+0]` and `mem8[a3+1]`) through the
    /// live `Bus` before invoking wasm, and pre-resolves the L32R
    /// literal once (then re-uses it — the literal pool is read-only).
    ///
    /// Returns:
    /// * `Ok(Some(HOT_BB_INSTR_COUNT))` — JIT handled the block;
    ///   regs + PC updated.
    /// * `Ok(None)` — JIT refused (host bus error during pre-read,
    ///   or wasm signalled bus error); caller proceeds to interpreter.
    /// * `Err` — unrecoverable wasmtime / sim error.
    #[cfg(feature = "jit")]
    fn try_jit_multi_op(&mut self, bus: &mut dyn Bus) -> SimResult<Option<u32>> {
        use crate::cpu::xtensa_jit::{
            JitCache, HOT_BB_END, HOT_BB_INSTR_COUNT, HOT_BB_L32R_ADDR, MULTI_EXIT_FALL_THROUGH,
            MULTI_EXIT_HOST_BUS_ERROR,
        };
        let pc = self.pc;
        if self.jit.is_none() {
            self.jit = Some(Box::new(JitCache::new()));
        }

        // Pre-read both L8UI bytes through the live bus. If either
        // errors we refuse the JIT path entirely so the interpreter can
        // raise the genuine fault with full context.
        let a3 = self.regs.read_logical(3);
        let a5 = self.regs.read_logical(5);
        let b0 = match bus.read_u8(a3 as u64) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        let b1 = match bus.read_u8((a3.wrapping_add(1)) as u64) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        // L32R literal: pre-resolved address is constant for this BB.
        // The literal-pool memory is immutable for our purposes; we
        // re-read it once per call (still cheap; the slow path is at
        // worst the same as the interpreter would do).
        let l32r_val = bus.read_u32(HOT_BB_L32R_ADDR as u64)?;

        let cache = self.jit.as_mut().expect("jit cache init above");
        let block = match cache.lookup_or_install_multi_op(pc) {
            Some(b) => b,
            None => return Ok(None),
        };
        block.stage_loads(&[b0, b1]);
        let result = block
            .run(a3, a5, l32r_val)
            .map_err(|e| SimulationError::NotImplemented(format!("xtensa multi-op JIT: {e:#}")))?;

        match result.exit_code {
            x if x == MULTI_EXIT_FALL_THROUGH => {
                // Commit registers in the same order the interpreter
                // would have produced them.
                self.regs.write_logical(10, result.a10);
                self.regs.write_logical(6, result.a6);
                self.regs.write_logical(2, result.a2);
                self.regs.write_logical(8, result.a8);
                self.pc = HOT_BB_END;
                // CCOUNT: outer step has already counted one; bump
                // CCOUNT by the remaining (HOT_BB_INSTR_COUNT - 1).
                if HOT_BB_INSTR_COUNT > 1 {
                    use crate::cpu::xtensa_sr::CCOUNT;
                    let cc = self.sr.read(CCOUNT);
                    self.sr
                        .write(CCOUNT, cc.wrapping_add(HOT_BB_INSTR_COUNT - 1));
                }
                self.branched = false;
                Ok(Some(HOT_BB_INSTR_COUNT))
            }
            x if x == MULTI_EXIT_HOST_BUS_ERROR => {
                if let Some(c) = self.jit.as_mut() {
                    c.multi_op_refusals += 1;
                }
                Ok(None)
            }
            other => Err(SimulationError::NotImplemented(format!(
                "xtensa multi-op JIT returned unknown side-exit code {other}"
            ))),
        }
    }

    /// Read an SR by ID, with special routing for PS / WINDOWBASE / WINDOWSTART
    /// (which live outside `XtensaSrFile`).
    fn read_sr(&self, sr_id: u16) -> u32 {
        match sr_id {
            x if x == PS_SR => self.ps.as_raw(),
            x if x == WINDOWBASE => self.regs.windowbase() as u32,
            x if x == WINDOWSTART => self.regs.windowstart() as u32,
            _ => self.sr.read(sr_id),
        }
    }

    /// Write an SR by ID, with special routing for PS / WINDOWBASE / WINDOWSTART.
    fn write_sr(&mut self, sr_id: u16, val: u32) {
        match sr_id {
            x if x == PS_SR => {
                self.ps = Ps::from_raw(val);
                if self.profile == XtensaCoreProfile::LX106 {
                    self.ps.set_woe(false);
                    self.ps.set_callinc(0);
                }
            }
            x if x == WINDOWBASE => {
                if self.profile != XtensaCoreProfile::LX106 {
                    self.regs.set_windowbase(val as u8);
                }
            }
            x if x == WINDOWSTART => {
                self.regs.set_windowstart(val as u16);
            }
            _ => self.sr.write(sr_id, val),
        }
    }

    /// Sim-level transparent spill on CALL{n}. Before CALL{n} writes the
    /// return address into the caller's logical a{n*4}, the AR slot we'd
    /// land on (the future callee's a0..a3) may already hold a live frame's
    /// registers — this happens when the call chain wraps around the 64-AR
    /// file (8 CALL8s, 16 CALL4s, etc). Real silicon raises WindowOverflow
    /// and runs OF8/OF12 handlers that spill to a stack save chain — but
    /// that chain isn't primed on a cold first wrap, so the canonical
    /// `l32e a0, a1, -12` reads garbage. We sidestep by pushing the
    /// displaced frame's a0..a3 to a per-WB shadow stack here, and popping
    /// it back in RETW. WS bits remain consistent: the displaced frame's
    /// WS bit stays set (its data is just temporarily shadowed); on RETW
    /// from the callee we restore those four ARs.
    ///
    /// Note: leaving WS set while physical ARs are shadowed means a firmware
    /// `xthal_window_spill` walk can see a clobbered a1 and store to
    /// `0xfffffff0`. Fast-boot paths install `xthal_window_spill_thunk` to
    /// spill from the shadow; a future WS clear/restore must not break RETW
    /// underflow checks (see FIDELITY.md Batch D).
    fn spill_shadow_on_call(&mut self, callinc: u8) {
        // Faithful mode uses the real OF/UF handlers (stack save chain), not
        // the sim shadow stack.
        if self.faithful_windows {
            return;
        }
        if callinc == 0 {
            return;
        }
        let wb_old = self.regs.windowbase();
        let wb_new = wb_old.wrapping_add(callinc) & 0x0F;

        // Authoritative preserve for caller's a0..a{callinc*4-1}. Kept ONLY on
        // call_preserve_stack — never on the per-slot LIFO — so a later RETW's
        // displace sweep cannot steal an outer CALL8's a4..a7 after wrap.
        let mut preserve = Vec::with_capacity(callinc as usize);
        for k in 0..callinc {
            let slot = wb_old.wrapping_add(k) & 0x0F;
            let base = (slot as usize) * 4;
            let regs = [
                self.regs.physical(base),
                self.regs.physical(base + 1),
                self.regs.physical(base + 2),
                self.regs.physical(base + 3),
            ];
            preserve.push((slot, regs));
        }
        self.call_preserve_stack.push(preserve);

        // Displaced live slots — classic per-slot LIFO for WS re-set on RETW.
        for k in 0..4u8 {
            let slot = wb_new.wrapping_add(k) & 0x0F;
            if self.regs.windowstart_bit(slot) {
                self.regs.push_shadow(slot);
            }
        }
    }

    /// Pop one CALL's preserve snapshot and write it into the physical AR file.
    /// Used by RETW and ROM thunks that skip RETW.
    pub(crate) fn restore_call_preserve(&mut self) {
        if let Some(preserve) = self.call_preserve_stack.pop() {
            // Place panes relative to the *current* WindowBase (caller's window
            // after RETW), not the absolute slot numbers captured at CALL time.
            // After FreeRTOS task switch WB may not match the original layout,
            // so absolute slots write a0..a7 into the wrong logical registers
            // (seen: ipc_task a5/a6 landed in a9/a10 under WB=7).
            let wb = self.regs.windowbase();
            for (i, (_slot, regs)) in preserve.iter().enumerate() {
                let slot = wb.wrapping_add(i as u8) & 0x0F;
                let base = (slot as usize) * 4;
                self.regs.set_physical(base, regs[0]);
                self.regs.set_physical(base + 1, regs[1]);
                self.regs.set_physical(base + 2, regs[2]);
                self.regs.set_physical(base + 3, regs[3]);
            }
        }
    }

    /// Spill sim-only `call_preserve_stack` frames to the task stack using the
    /// Xtensa OF/UF save layout, then set `WINDOWSTART = 1<<WB`.
    ///
    /// Real silicon has already written these save areas via WindowOverflow as
    /// the call chain grew. Shadow mode keeps outer frames only in
    /// `call_preserve_stack`, so FreeRTOS interrupt-path task switches (no
    /// `xthal_window_spill`) would lose them — and RFE would re-apply the old
    /// task's preserve onto the new task. Spilling here makes the stack the
    /// authority (ROM-accurate) before any switch can happen.
    ///
    /// Does **not** modify PC (caller handles RET for the spill thunk).
    ///
    /// Returns `Err(MemoryViolation)` if a save-area store lands on an address
    /// the bus does not map. These stores used to be `let _ = bus.write_u32(..)`,
    /// so an unmapped save area made the spill silently vanish and the run
    /// carried on with registers that were never saved — a later
    /// WindowUnderflow then reloaded whatever happened to be there. Real
    /// silicon's `s32e` in `_WindowOverflow{4,8}` faults instead. Both callers
    /// already return `SimResult<()>`, so the violation reaches the machine and
    /// stops the run. (On that path the spill is left half-applied — WINDOWSTART
    /// is not collapsed to `1<<WB` — which is fine: the run is over.)
    pub(crate) fn spill_call_preserve_to_stack(&mut self, bus: &mut dyn Bus) -> SimResult<()> {
        // Hybrid CALL preserve → stack OF save areas for IRQ / xthal spill.
        //
        // WindowOverflow4/8 (window_vectors.S):
        //   a0..a3 @ callee_sp - 16
        //   a4..a7 @ parent_sp - 32  (parent = call[j-1].a1)
        //
        // NVS PageManager::load free-list clobber (diag FREE-LIST SLOT CLOBBER):
        // a preserve/WS pane had a1=0x3ffc4484 (= load_sp+36, a data pointer from
        // `addi a5, a1, 36`, not a real SP). Spilling a0..a3 at a1-16 wrote
        // through [load_sp+20, +36) and replaced the free-list ptr at sp+24.
        // Real windowed SPs are always 16-byte aligned (ENTRY imm12 multiple of
        // 8 and ABI keeps a1 16B-aligned). Reject any base that is not.
        //
        // a0..a3 always go to callee OF (spill_sp-16). a4..a7 for CALL8 go to
        // parent_sp-32 **only** when parent_sp is a real, stackish SP strictly
        // above this frame (WindowOverflow8 layout). We still park preserve
        // under the FreeRTOS TCB for same-IRQ RFE, but FreeRTOS task-switch
        // restores windows from the **stack** — without a4..a7 OF, xQueueReceive
        // loses a5 (= mux = queue+84) after GiveFromISR yield and re-enters
        // EnterCritical with garbage (S3 L2 RGB/RMT fault @ 0x20406a).
        //
        // Classic ESP32 DRAM is 0x3FF8_0000..0x4000_0000; ESP32-S3 internal
        // SRAM is 0x3FC8_8000..0x3FD0_0000 (chip yaml 512 KiB / model 480 KiB).
        let dram_sp = |sp: u32| {
            (0x3FF8_0000..0x4000_0000).contains(&sp) // classic ESP32
                || (0x3FC8_8000..0x3FD0_0000).contains(&sp) // ESP32-S3 SRAM
        };
        // Windowed ABI: a1 is always 16-byte aligned after ENTRY.
        let valid_sp = |sp: u32| dram_sp(sp) && (sp & 0xF) == 0;
        let current_a1 = self.regs.read_logical(1);
        let stackish = |sp: u32, ref_sp: u32| {
            if !valid_sp(sp) || !dram_sp(ref_sp) {
                return false;
            }
            let above = sp.wrapping_sub(ref_sp);
            let below = ref_sp.wrapping_sub(sp);
            (sp >= ref_sp && above < 0x1000) || (sp < ref_sp && below < 0x100)
        };
        // Declining to place a record (the three early returns) is a decision,
        // not a dropped fault — those are `Ok(())`. Once we have committed to a
        // save area, a bus refusal is a real memory violation and propagates.
        let write4 = |bus: &mut dyn Bus,
                      base_sp: u32,
                      off: u32,
                      r0: u32,
                      r1: u32,
                      r2: u32,
                      r3: u32|
         -> SimResult<()> {
            if !valid_sp(base_sp) || !stackish(base_sp, current_a1) {
                return Ok(());
            }
            if (base_sp as u64) < (off as u64) + 16 {
                return Ok(());
            }
            let b = base_sp.wrapping_sub(off);
            // a0..a3 OF is strictly below base_sp (ENTRY locals live at/above).
            if b >= base_sp {
                return Ok(());
            }
            bus.write_u32(b as u64, r0)?;
            bus.write_u32(b as u64 + 4, r1)?;
            bus.write_u32(b as u64 + 8, r2)?;
            bus.write_u32(b as u64 + 12, r3)?;
            Ok(())
        };

        let frames: Vec<Vec<u32>> = self
            .call_preserve_stack
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| {
                let mut regs = Vec::with_capacity(p.len() * 4);
                for &(_slot, r) in p.iter() {
                    regs.extend_from_slice(&r);
                }
                regs
            })
            .collect();
        let mut frame_sps: Vec<u32> = frames
            .iter()
            .filter(|r| r.len() >= 2)
            .map(|r| r[1])
            .filter(|&s| valid_sp(s))
            .collect();
        if valid_sp(current_a1) {
            frame_sps.push(current_a1);
        }
        frame_sps.sort_unstable();
        frame_sps.dedup();

        self.call_preserve_stack.clear();
        for i in 0..frames.len() {
            let regs = &frames[i];
            if regs.len() < 4 {
                continue;
            }
            let frame_a1 = regs[1];
            if !valid_sp(frame_a1) {
                continue; // data pointer in a1 — not a real frame
            }
            let callee_sp = if i + 1 < frames.len() {
                frames[i + 1][1]
            } else {
                current_a1
            };
            let spill_sp = if valid_sp(callee_sp)
                && callee_sp <= frame_a1.wrapping_add(8)
                && (stackish(callee_sp, current_a1) || stackish(callee_sp, frame_a1))
            {
                callee_sp
            } else if stackish(frame_a1, current_a1) {
                frame_a1
            } else {
                0
            };
            if spill_sp != 0 {
                write4(bus, spill_sp, 16, regs[0], regs[1], regs[2], regs[3])?;
            }
            // CALL8/CALL12: a4..a7 live in the parent OF (parent_sp - 32).
            // Parent SP is the previous preserve frame's a1 (strictly higher).
            if regs.len() >= 8 && i > 0 {
                let parent_a1 = frames[i - 1][1];
                if valid_sp(parent_a1)
                    && parent_a1 > frame_a1
                    && stackish(parent_a1, current_a1)
                    && parent_a1.wrapping_sub(frame_a1) < 0x1000
                {
                    write4(bus, parent_a1, 32, regs[4], regs[5], regs[6], regs[7])?;
                }
            }
        }

        // Leftover WS panes: CALL4 a0..a3 only for 16B-aligned known frame SPs.
        let ws = self.regs.windowstart();
        let wb = self.regs.windowbase();

        // Gather the panes first: the OF base for a pane is its *callee's* SP,
        // which we can only pick once every frame SP in this window is known.
        let mut panes: Vec<(u32, u32, u32, u32)> = Vec::new();
        for slot in 0..16u8 {
            if (ws >> slot) & 1 == 0 {
                continue;
            }
            let dist = slot.wrapping_sub(wb) & 0x0F;
            if dist < 4 {
                continue;
            }
            let base = (slot as usize) * 4;
            let (a0, a1, a2, a3) = if let Some(snap) = self.regs.shadow_top_regs(slot) {
                (snap[0], snap[1], snap[2], snap[3])
            } else {
                (
                    self.regs.physical(base),
                    self.regs.physical(base + 1),
                    self.regs.physical(base + 2),
                    self.regs.physical(base + 3),
                )
            };
            if !valid_sp(a1) {
                continue;
            }
            panes.push((a0, a1, a2, a3));
        }

        // Every SP we know about in this call chain, ascending. The stack grows
        // down, so a frame's callee is the next SP *below* it.
        let mut all_sps = frame_sps.clone();
        all_sps.extend(panes.iter().map(|&(_, a1, _, _)| a1));
        all_sps.sort_unstable();
        all_sps.dedup();

        for &(a0, a1, a2, a3) in &panes {
            let a1_ok = frame_sps.contains(&a1)
                || frame_sps
                    .iter()
                    .any(|&f| a1 < f && f.wrapping_sub(a1) < 0x80);
            if !a1_ok || !stackish(a1, current_a1) {
                continue;
            }
            // WindowOverflow4 (window_vectors.S) saves a0..a3 at `call[j+1]`'s
            // stack frame — the CALLEE's sp − 16, never the frame's own sp.
            // Using the frame's own sp lands the record in the callee's save
            // area and destroys what the callee legitimately stored there:
            // graphicstest_featherwing overwrote a correct a1=0x3ffb2240 at
            // 0x3ffb2214 with 0x3ffb2220, so the firmware's WindowUnderflow
            // restored a bogus frame and RETW'd to pc=0. There is no safe
            // fallback: with no known callee we cannot place the record, and
            // guessing is what corrupted the stack, so skip the pane instead.
            //
            // When the pane IS a preserve-chain frame, its callee is the next
            // chain SP below it. Only fall back to every known SP (which also
            // holds the a1 of stale panes left by frames that have since
            // returned) when the chain cannot answer: a stale a1 between a
            // frame and its real callee points the record into the callee's
            // live locals. grow.ino: readSensors (sp 0x..2200) -> printf (sp
            // 0x..2160) with a dead pane at 0x..21e0 put a3 on printf's
            // stack canary at 0x..21dc, and the next RETW panicked with
            // "Stack smashing protect failure!".
            let chain_callee = if frame_sps.contains(&a1) {
                frame_sps.iter().rev().find(|&&s| s < a1)
            } else {
                None
            };
            let Some(&callee_sp) = chain_callee.or_else(|| all_sps.iter().rev().find(|&&s| s < a1))
            else {
                continue;
            };
            write4(bus, callee_sp, 16, a0, a1, a2, a3)?;
        }

        self.regs.set_windowstart(1u16 << (wb & 0x0F));
        self.regs.set_shadow_stacks(Default::default());
        Ok(())
    }

    fn push_irq_window_frame(&mut self, bus: &dyn Bus) {
        let preserve = self.call_preserve_stack.clone();
        // Park preserve under the current FreeRTOS TCB so a later resume of
        // this task can restore CALL8 a4..a7 after a task switch.
        if let Some(tcb) = self.px_current_tcb(bus) {
            if tcb != 0 {
                self.task_preserve_by_tcb.insert(tcb, preserve.clone());
            }
        }
        self.irq_window_stack.push(IrqWindowFrame {
            call_preserve_stack: preserve,
            sp_at_entry: self.regs.read_logical(1),
            windowstart_at_entry: self.regs.windowstart(),
        });
    }

    fn pop_irq_window_frame(&mut self, bus: &dyn Bus) {
        let frame = self.irq_window_stack.pop();
        let cur_sp = self.regs.read_logical(1);
        if let Some(frame) = frame {
            if cur_sp == frame.sp_at_entry {
                // Same task — restore pre-spill preserve + WS.
                self.call_preserve_stack = frame.call_preserve_stack;
                self.regs.set_windowstart(frame.windowstart_at_entry);
                if let Some(tcb) = self.px_current_tcb(bus) {
                    self.task_preserve_by_tcb.remove(&tcb);
                }
                return;
            }
        }
        // Task switch: restore the resumed task's parked preserve if any.
        if let Some(tcb) = self.px_current_tcb(bus) {
            if let Some(preserve) = self.task_preserve_by_tcb.remove(&tcb) {
                // Re-apply outer preserve panes into physical ARs (skip the
                // live window — context_restore just wrote a0..a15 there).
                // Set WS bits for those panes so RETW takes the live path;
                // restore_call_preserve then places a0..a7 relative to WB.
                let wb = self.regs.windowbase();
                let mut ws = 1u16 << (wb & 0x0F);
                for entry in preserve.iter() {
                    for &(slot, regs) in entry.iter() {
                        let slot = slot & 0x0F;
                        let dist = slot.wrapping_sub(wb) & 0x0F;
                        if dist < 4 {
                            continue; // live window
                        }
                        let base = (slot as usize) * 4;
                        self.regs.set_physical(base, regs[0]);
                        self.regs.set_physical(base + 1, regs[1]);
                        self.regs.set_physical(base + 2, regs[2]);
                        self.regs.set_physical(base + 3, regs[3]);
                        ws |= 1u16 << slot;
                    }
                }
                self.regs.set_windowstart(ws);
                self.call_preserve_stack = preserve;
                return;
            }
        }
        self.call_preserve_stack.clear();
        self.regs.set_shadow_stacks(Default::default());
    }

    /// Re-apply hybrid CALL preserve parked under the current FreeRTOS TCB
    /// when `call_preserve_stack` is empty. Needed because FreeRTOS may resume
    /// a task via `_xt_context_restore` (stack) without going through our IRQ
    /// RFE path that normally restores `task_preserve_by_tcb`. Without this,
    /// CALL8 a4..a7 (e.g. xQueueReceive's a5 = mux) are lost after
    /// `GiveFromISR` + yield (ESP32-S3 RMT / RGB L2).
    // The presence test is the caller's side (handover rule 2): this runs on
    // every instruction, and almost always returns at the first line. Left to
    // the heuristic, the whole function went out of line once `step_body` was
    // inlined into both `step` and the batch loop (plan step 3), costing +9
    // Ir/step on Xtensa step mode (+1 call/step, profile 36092145183 vs
    // 36092139763). The body, which reads the bus, stays out of line.
    #[inline(always)]
    fn maybe_restore_task_preserve(&mut self, bus: &dyn Bus) {
        if self.faithful_windows
            || !self.call_preserve_stack.is_empty()
            || self.task_preserve_by_tcb.is_empty()
        {
            return;
        }
        self.restore_task_preserve_cold(bus);
    }

    #[inline(never)]
    fn restore_task_preserve_cold(&mut self, bus: &dyn Bus) {
        // A bus read follows: conservatively stale for the IRQ memo.
        self.bus_irq_memo = None;
        let Some(tcb) = self.px_current_tcb(bus) else {
            return;
        };
        if tcb == 0 {
            return;
        }
        // Keep the entry so subsequent RETWs still see it; only remove on
        // same-task RFE (pop_irq_window_frame) when the live stack is again
        // the authority.
        let Some(preserve) = self.task_preserve_by_tcb.get(&tcb).cloned() else {
            return;
        };
        if preserve.is_empty() {
            return;
        }
        let wb = self.regs.windowbase();
        let mut ws = self.regs.windowstart();
        // Ensure live window bit stays set.
        ws |= 1u16 << (wb & 0x0F);
        for entry in preserve.iter() {
            for &(slot, regs) in entry.iter() {
                let slot = slot & 0x0F;
                let dist = slot.wrapping_sub(wb) & 0x0F;
                if dist < 4 {
                    continue;
                }
                let base = (slot as usize) * 4;
                self.regs.set_physical(base, regs[0]);
                self.regs.set_physical(base + 1, regs[1]);
                self.regs.set_physical(base + 2, regs[2]);
                self.regs.set_physical(base + 3, regs[3]);
                ws |= 1u16 << slot;
            }
        }
        self.regs.set_windowstart(ws);
        self.call_preserve_stack = preserve;
    }

    /// Read `pxCurrentTCBs[core_id]` for the running ESP32 dual-core firmware.
    ///
    /// Address is firmware-specific (`.dram0.bss`). Classic Arduino-ESP32 L0
    /// places the dual-core array at `0x3FFC_27C8`; ESP32-S3 at `0x3FC9_B2B4`.
    /// Hardcoding only classic made S3 hybrid preserve never park under the
    /// real TCB → after `vTaskDelay` task-switch RFE, CALL8 a4..a7 / WS were
    /// lost → APP hung in `_WindowUnderflow8` re-executing RETW forever.
    ///
    /// Prefer the ELF-resolved base in [`rom_thunks::PX_CURRENT_TCB_ADDR`]
    /// (CLI / diag set this from `pxCurrentTCBs`); otherwise auto-discover by
    /// probing known BSS locations for a live DRAM TCB pointer.
    fn px_current_tcb(&self, bus: &dyn Bus) -> Option<u32> {
        use crate::peripherals::esp_xtensa_common::rom_thunks::PX_CURRENT_TCB_ADDR;
        let core = self.core_id() as u32;
        let read_at =
            |base: u32| -> Option<u32> { bus.read_u32((base.wrapping_add(core * 4)) as u64).ok() };
        let looks_like_tcb = |p: u32| {
            p != 0
                && ((0x3FF8_0000..0x4000_0000).contains(&p) // classic internal DRAM
                    || (0x3FC8_8000..0x3FD0_0000).contains(&p)) // ESP32-S3 SRAM
        };

        if let Some(base) = PX_CURRENT_TCB_ADDR.with(|s| s.get()) {
            return read_at(base);
        }

        // Known Arduino-ESP32 L0 layouts (nm `pxCurrentTCBs`).
        const CANDIDATES: [u32; 2] = [
            0x3FFC_27C8, // classic ESP32
            0x3FC9_B2B4, // ESP32-S3
        ];
        for &base in &CANDIDATES {
            if let Some(tcb) = read_at(base) {
                if looks_like_tcb(tcb) {
                    return Some(tcb);
                }
            }
        }
        None
    }

    /// Drop IRQ window snapshots (context-switch / spill). See `irq_window_stack`.
    pub(crate) fn clear_irq_window_stack(&mut self) {
        self.irq_window_stack.clear();
    }

    /// See `defer_irq_until_retw`.
    pub(crate) fn set_defer_irq_until_retw(&mut self, v: bool) {
        self.defer_irq_until_retw = v;
    }

    /// The F5 window-overflow check at the top of `execute`, shared with the
    /// inline fast path in `execute_hot`. Vectors to the overflow handler and
    /// returns true when it fires; otherwise changes nothing, so running it
    /// twice (fast path, then `execute` on a miss) is the same as once.
    #[inline(always)]
    fn window_overflow_vectored(&mut self, ins: &xtensa::Instruction) -> bool {
        use xtensa::Instruction::Entry;
        if self.faithful_windows
            && self.ps.woe()
            && !self.ps.excm()
            && !matches!(*ins, Entry { .. })
        {
            let max_reg = ins.max_logical_reg();
            if max_reg >= 4 {
                let w = (max_reg / 4) as u32; // slots ahead that need to be free
                let wb_old = self.regs.windowbase();
                let ws_full = self.regs.windowstart() as u32;
                let ws_replicated = ws_full | (ws_full << 16);
                let ws_ahead = ws_replicated >> ((wb_old as u32) + 1);
                let trailing = ws_ahead.trailing_zeros();
                if trailing < w {
                    let n = trailing + 1;
                    let wb_handler = wb_old.wrapping_add(n as u8) & 0x0F;
                    let secondary = (ws_ahead >> n).trailing_zeros();
                    let vec_ofs = match secondary {
                        0 => 0x000_u32,
                        1 => 0x080_u32,
                        _ => 0x100_u32,
                    };
                    let vecbase = self.sr.read(VECBASE);
                    self.sr.write(EPC1, self.pc);
                    self.ps.set_owb(wb_old);
                    self.regs.set_windowbase(wb_handler);
                    self.ps.set_excm(true);
                    self.pc = vecbase.wrapping_add(vec_ofs);
                    return true;
                }
            }
        }
        false
    }

    #[inline(never)]
    fn execute(&mut self, ins: xtensa::Instruction, bus: &mut dyn Bus, len: u32) -> SimResult<()> {
        use xtensa::Instruction::*;
        // F5: Per-instruction Window Overflow check (Xtensa LX ISA RM §4.7).
        //
        // Hardware fires a Window Overflow exception when an instruction
        // accesses a logical AR that aliases to a phys reg owned by a
        // different live frame. The check is: for the highest logical reg `R`
        // touched by the instruction, w = (R / 4) + 1 slots ahead of WB must
        // be free. If `WindowStart[(WB + 1)..(WB + w)]` has any set bit, fire
        // overflow with cause based on the rotation distance n (= position of
        // first set bit + 1).
        //
        // Skipped under PS.EXCM (handlers run with EXCM=1 and use S32E/L32E
        // for windowed access without further overflow checks). ENTRY has its
        // own check inside the instruction body. WOE=0 disables windowing.
        // F5 per-instruction overflow check disabled: our sim-level shadow
        // spill on CALL{n} already preserves caller's a0..a{n*4-1} across
        // window wrap-around, so vectoring to the firmware's OF handler
        // here just causes a double-fault (the handler's `l32e a0, a1, -12`
        // reads uninitialized stack with a1=0 on freshly-created task
        // frames). Leaving WOE+EXCM check gated to `false` skips the vector.
        // F5 per-instruction window-overflow check intentionally disabled
        // — see Plan 3 case study and the design comment above. Kept here
        // (#[cfg(any())] gated) for future reference if we ever revisit the
        // canonical OF-vector firmware handler path.
        // F5: per-access window-overflow check — faithful mode only. In
        // shadow mode this stays off (the shadow spill on CALL handles wraps;
        // vectoring here would double-fault on an unprimed save chain).
        if self.window_overflow_vectored(&ins) {
            return Ok(());
        }

        match ins {
            Add { ar, as_, at } => self.exec_add(bus, len, ar, as_, at),
            Sub { ar, as_, at } => self.exec_sub(bus, len, ar, as_, at),
            And { ar, as_, at } => self.exec_and(bus, len, ar, as_, at),
            Or { ar, as_, at } => self.exec_or(bus, len, ar, as_, at),
            Xor { ar, as_, at } => self.exec_xor(bus, len, ar, as_, at),
            Neg { ar, at } => self.exec_neg(bus, len, ar, at),
            Abs { ar, at } => self.exec_abs(bus, len, ar, at),
            Addx2 { ar, as_, at } => self.exec_addx2(bus, len, ar, as_, at),
            Addx4 { ar, as_, at } => self.exec_addx4(bus, len, ar, as_, at),
            Addx8 { ar, as_, at } => self.exec_addx8(bus, len, ar, as_, at),
            Subx2 { ar, as_, at } => self.exec_subx2(bus, len, ar, as_, at),
            Subx4 { ar, as_, at } => self.exec_subx4(bus, len, ar, as_, at),
            Subx8 { ar, as_, at } => self.exec_subx8(bus, len, ar, as_, at),
            Movi { at, imm } => self.exec_movi(bus, len, at, imm),
            Break { imm_s, imm_t } => self.exec_break(bus, len, imm_s, imm_t),
            Nop | Memw | Extw | Isync | Rsync | Esync | Dsync => self.exec_nop_fence(bus, len),
            Moveqz { ar, as_, at } => self.exec_moveqz(bus, len, ar, as_, at),
            Movnez { ar, as_, at } => self.exec_movnez(bus, len, ar, as_, at),
            Movltz { ar, as_, at } => self.exec_movltz(bus, len, ar, as_, at),
            Movgez { ar, as_, at } => self.exec_movgez(bus, len, ar, as_, at),
            Movf { ar, as_, bt } => self.exec_movbool(bus, len, ar, as_, bt, false),
            Movt { ar, as_, bt } => self.exec_movbool(bus, len, ar, as_, bt, true),
            Waiti { level } => self.exec_waiti(bus, len, level),
            // Xtensa Zero Overhead Loops (LOOP / LOOPNEZ / LOOPGTZ).
            // ISA RM §4.3.2: LCOUNT = as_ - 1, LBEG = PC + 3 (after LOOP),
            // LEND = PC + 3 + offset. After each instruction at PC=LEND-N
            // (last instruction in the loop body), CPU implicitly checks
            // LCOUNT > 0 and branches back to LBEG. We don't have a
            // post-instruction LEND hook today, so this implementation
            // unrolls the loop iteratively here: pre-decrement LCOUNT and
            // jump out when zero, otherwise just fall through and let the
            // body execute. The body's natural fall-through hits PC=LEND
            // which is the instruction AFTER the loop — at that point our
            // ZOL post-PC check below (see step()) re-enters the body.
            Loop { as_, offset } | Loopnez { as_, offset } | Loopgtz { as_, offset } => {
                self.exec_loop(bus, len, ins, as_, offset)
            }

            // ── D2: SAR-setup instructions ───────────────────────────────────
            // SSL as_: SAR = 32 - (as_ & 0x1F).
            // When as_ & 0x1F == 0, SAR = 32 — valid 6-bit value per ISA RM §8.
            Ssl { as_ } => self.exec_ssl(bus, len, as_),
            // SSR as_: SAR = as_ & 0x1F.
            Ssr { as_ } => self.exec_ssr(bus, len, as_),
            // SSAI shamt: SAR = shamt & 0x1F (decoder already bounds shamt to 5 bits).
            Ssai { shamt } => self.exec_ssai(bus, len, shamt),
            // RER — Read External Register: AT = ext_read(AS). The ESP32-S3
            // "external register" space (RF/PHY/config, accessed via a side
            // bus) is not modeled; the boot path only probes config/feature
            // bits here, for which the silicon default reads as 0. Returning 0
            // keeps those checks on their default (feature-off) branch.
            Rer { at, as_ } => self.exec_rer(bus, len, at, as_),
            // WER — Write External Register: ext_write(AS, AT). Unmodeled
            // external space — accept and drop, as a benign config write.
            Wer { .. } => self.exec_wer(bus, len),
            // SSA8L as_: SAR = (as_ & 3) * 8. (little-endian byte-select; ISA RM §4.3.7)
            Ssa8l { as_ } => self.exec_ssa8l(bus, len, as_),
            // SSA8B as_: SAR = 32 - (as_ & 3) * 8. (big-endian byte-select; ISA RM §4.3.7)
            // When as_ & 3 == 0, SAR = 32 — valid 6-bit value (SAR accommodates 0..=63).
            Ssa8b { as_ } => self.exec_ssa8b(bus, len, as_),

            // ── D2: Shift register instructions ──────────────────────────────
            // SLL ar, as_: ar = as_ << (32 - SAR).
            // When SAR=0, shift count = 32. Use u64 cast to avoid Rust UB
            // (u64 shifts are defined for counts 0..=63 per Rust reference).
            // (as_ as u64) << 32 = 0 for any as_, which matches ISA RM §8.
            Sll { ar, as_ } => self.exec_sll(bus, len, ar, as_),
            // SRL ar, at: ar = at >> SAR (unsigned). SAR is 0..=31.
            // For SAR >= 32 (possible if set via WSR), result is 0 per ISA RM §8.
            Srl { ar, at } => self.exec_srl(bus, len, ar, at),
            // SRA ar, at: ar = (at as i32) >> SAR (arithmetic). SAR is 0..=31.
            // For SAR >= 32 result is all sign bits: 0xFFFFFFFF or 0x00000000.
            Sra { ar, at } => self.exec_sra(bus, len, ar, at),
            // SRC ar, as_, at: ar = low32((as_ : at) >> SAR).
            // Concatenate as_ (upper 32b) and at (lower 32b) into 64b, shift right by SAR.
            // SAR is 0..=63; u64 shifts for counts 0..=63 are safe in Rust.
            Src { ar, as_, at } => self.exec_src(bus, len, ar, as_, at),

            // ── D2: Shift immediate instructions ─────────────────────────────
            // SLLI ar, as_, shamt: ar = as_ << shamt. shamt is 1..=31 (decoder
            // computes shamt = 32 - raw, so it's the actual count, never 0 or 32).
            Slli { ar, as_, shamt } => self.exec_slli(bus, len, ar, as_, shamt),
            // SRLI ar, at, shamt: ar = at >> shamt (unsigned). shamt 0..=15 from decoder.
            // Note: `at` is the t field (= shamt & 0xF per ISA encoding).
            Srli { ar, at, shamt } => self.exec_srli(bus, len, ar, at, shamt),
            // SRAI ar, at, shamt: ar = (at as i32) >> shamt (arithmetic). shamt 0..=31.
            // shamt < 32 always here (decoder range), so no need for SAR-guard.
            Srai { ar, at, shamt } => self.exec_srai(bus, len, ar, at, shamt),

            // ── D3: Arithmetic immediate instructions ──────────────────────────────
            // ADDI at, as_, imm8: at = as_ + sext8(imm8). Two's complement addition.
            Addi { at, as_, imm8 } => self.exec_addi(bus, len, at, as_, imm8),
            // ADDMI at, as_, imm: at = as_ + imm, where imm = sext8(raw) << 8.
            // Decoder pre-shifts, so imm is already the full immediate value.
            Addmi { at, as_, imm } => self.exec_addmi(bus, len, at, as_, imm),

            // ── D4: Load instructions ──────────────────────────────────────────

            // L8UI at, as_, imm: at = zero_extend(mem[as_ + imm]).
            // imm is the raw byte offset (0..=255); no alignment requirement.
            L8ui { at, as_, imm } => self.exec_l8ui(bus, len, at, as_, imm),

            // L16UI at, as_, imm: at = zero_extend(mem16[as_ + imm]).
            // Decoder pre-shifts imm by 1 (imm = raw_imm8 << 1), so imm is already
            // the byte offset. Requires 2-byte alignment; alignment check deferred to Phase G.
            L16ui { at, as_, imm } => self.exec_l16ui(bus, len, at, as_, imm),

            // L16SI at, as_, imm: at = sign_extend(mem16[as_ + imm]).
            // Decoder pre-shifts imm by 1. Sign-extend 16-bit to 32-bit.
            // Alignment check deferred to Phase G.
            L16si { at, as_, imm } => self.exec_l16si(bus, len, at, as_, imm),

            // L32I at, as_, imm: at = mem32[as_ + imm].
            // Decoder pre-shifts imm by 2 (imm = raw_imm8 << 2). Requires 4-byte alignment;
            // alignment check deferred to Phase G.
            L32i { at, as_, imm } => self.exec_l32i(bus, len, at, as_, imm),

            // L32R at, pc_rel_byte_offset:
            //   EA = ((pc + 3) & !3) + pc_rel_byte_offset
            // Decoder sign-extends imm16 as a word count and multiplies by 4 to
            // produce pc_rel_byte_offset (always negative in real code; literal pool
            // precedes the instruction). The resulting EA is always 4-byte aligned
            // (both the aligned base and the offset are multiples of 4).
            L32r {
                at,
                pc_rel_byte_offset,
            } => self.exec_l32r(bus, len, at, pc_rel_byte_offset),

            // ── D5: Store instructions ──────────────────────────────────────
            // S8I at, as_, imm: EA = as_ + imm; mem8[EA] = at[0:7].
            // imm is the raw byte offset (0..=255); no alignment requirement.
            S8i { at, as_, imm } => self.exec_s8i(bus, len, at, as_, imm),

            // S16I at, as_, imm: EA = as_ + imm; mem16[EA] = at[0:15].
            // Decoder pre-shifts imm by 1. Requires 2-byte alignment;
            // alignment check deferred to Phase G.
            S16i { at, as_, imm } => self.exec_s16i(bus, len, at, as_, imm),

            // S32I at, as_, imm: EA = as_ + imm; mem32[EA] = at.
            // Decoder pre-shifts imm by 2. Requires 4-byte alignment;
            // alignment check deferred to Phase G.
            S32i { at, as_, imm } => self.exec_s32i(bus, len, at, as_, imm),

            // ── D6: Branch instructions ───────────────────────────────────
            // Decoder pre-bakes +4 into all branch offsets, so:
            //   taken:     self.pc = self.pc.wrapping_add(offset as u32)
            //   not-taken: self.pc = self.pc.wrapping_add(len)

            // BEQ: taken if as_ == at
            Beq { as_, at, offset } => self.exec_beq(bus, len, as_, at, offset),
            // BNE: taken if as_ != at
            Bne { as_, at, offset } => self.exec_bne(bus, len, as_, at, offset),
            // BLT: taken if (as_ as i32) < (at as i32)
            Blt { as_, at, offset } => self.exec_blt(bus, len, as_, at, offset),
            // BGE: taken if (as_ as i32) >= (at as i32)
            Bge { as_, at, offset } => self.exec_bge(bus, len, as_, at, offset),
            // BLTU: taken if as_ < at (unsigned)
            Bltu { as_, at, offset } => self.exec_bltu(bus, len, as_, at, offset),
            // BGEU: taken if as_ >= at (unsigned)
            Bgeu { as_, at, offset } => self.exec_bgeu(bus, len, as_, at, offset),

            // ── D7: Jumps and calls ───────────────────────────────────────────

            // J offset: unconditional jump; decoder pre-bakes +4 into offset.
            // pc = pc + offset  (offset = sign_extend18(imm18) + 4)
            J { offset } => self.exec_j(bus, len, offset),

            // JX as_: register-indirect unconditional jump.
            // pc = a[as_]
            Jx { as_ } => self.exec_jx(bus, len, as_),

            // CALL0 offset: save return address in a0, jump to target.
            // a0 = pc + 3  (return address: byte after this 3-byte instruction)
            // target = ((pc + 4) & !3) + offset  (ISA RM §4.4; decoder: offset = sext18 * 4)
            //
            // HW-oracle (xtensa-esp-elf-as + objdump):
            //   PC=0, `call0 0x4` → bytes 0x000005 (imm18=0); HW jumps to 0x4.
            //   Formula must give: ((0+4)&!3) + 0 = 4. ✓
            //   Earlier (PC+3)&!3 was used and gave 0+0 = 0 — silently off by 4
            //   for every 4-aligned PC, which broke real ESP32-S3 firmware.
            Call0 { offset } => self.exec_call0(bus, len, offset),

            // CALLX0 as_: register-indirect CALL0.
            // a0 = pc + 3, pc = a[as_]
            Callx0 { as_ } => self.exec_callx0(bus, len, as_),

            // CALL4/8/12 offset: windowed call.
            // a[N] = (pc + 3 low-30) | (N << 30)
            //   The return address encodes the call type in bits[31:30] so that
            //   RETW can recover N = a0[31:30] after the window rotation.
            //   ISA RM §8 CALL4: "upper two bits of the return address are set to 01".
            // PS.CALLINC = N / 4  (1, 2, or 3 for CALL4, CALL8, CALL12)
            // target = ((pc + 4) & !3) + offset  (ISA RM §4.4)
            //
            // See `Call0` above for the HW-oracle proof of the (pc+4) base.
            Call4 { offset } => self.exec_call4(bus, len, offset),
            Call8 { offset } => self.exec_call8(bus, len, offset),
            Call12 { offset } => self.exec_call12(bus, len, offset),

            // CALLX4/8/12 as_: register-indirect windowed calls.
            // Same semantics as CALL4/8/12 but target = a[as_] (before we overwrite a[N]).
            Callx4 { as_ } => self.exec_callx4(bus, len, as_),
            Callx8 { as_ } => self.exec_callx8(bus, len, as_),
            Callx12 { as_ } => self.exec_callx12(bus, len, as_),

            // RET: CALL0 return. pc = a0.
            Ret => self.exec_ret(bus, len),

            // ── F1: ENTRY / RETW — windowed call prologue / epilogue ──────────

            // ENTRY as_, imm: windowed call prologue with window overflow check (F3).
            //
            // ISA RM §8 ENTRY semantics:
            //   1. WB_new = (WB_old + PS.CALLINC) mod 16
            //   F3: If WindowStart[(WB_new + 1) mod 16] == 1 → WindowOverflow exception:
            //       - EPC1 = PC (the faulting ENTRY's PC)
            //       - PS.EXCM = 1
            //       - PC = VECBASE + window_vector_offset (OF4/OF8/OF12)
            //       - WindowBase NOT rotated, WindowStart NOT modified, CALLINC NOT cleared
            //       - Return immediately (vector handler will deal with the overflow)
            //   2. WindowStart[WB_new] = 1
            //   3. PS.CALLINC = 0
            //   4. a[as_] -= imm * 8   (in the NEW window; as_ is the stack pointer)
            //   5. PC += len  (instruction is 3 bytes)
            //
            // Note: the rotation happens HERE (on ENTRY), not on CALL*. CALL* only
            // sets PS.CALLINC and stores the return address in a[N] of the OLD frame.
            // After rotation, the callee's a0 maps to the same physical reg as the
            // caller's a[CALLINC*4], which holds the return address written by CALL*.
            //
            // Window vector table (per Xtensa LX ISA RM §5.6, confirmed by Zephyr
            // arch/xtensa/core/window_vectors.S .org directives):
            //   CALLINC=1 (OF4):  VECBASE + 0x000
            //   CALLINC=2 (OF8):  VECBASE + 0x080
            //   CALLINC=3 (OF12): VECBASE + 0x100
            //
            // EXCCAUSE: window overflow exceptions do NOT use EXCCAUSE. They vector
            // independently via dedicated vector slots (not the general exception path).
            // EXCCAUSE values 5/6/7 mean AllocaCause/IntDivByZero/PrivilegedCause.
            Entry { as_, imm } => self.exec_entry(bus, len, as_, imm),

            // RETW: windowed return with window underflow check (F4).
            //
            // ISA RM §8 RETW semantics:
            //   1. N = a0[31:30]  (1→CALL4, 2→CALL8, 3→CALL12)
            //   2. wb_dest = (WB_current - N) mod 16
            //   F4: If WindowStart[wb_dest] == 0 → WindowUnderflow exception:
            //       - EPC1 = PC (the faulting RETW's PC)
            //       - PS.EXCM = 1
            //       - PC = VECBASE + window_vector_offset (UF4/UF8/UF12)
            //       - WindowBase NOT rotated, WindowStart NOT modified
            //       - Return immediately (vector handler reloads the spilled frame)
            //   3. target_pc = (a[0] & 0x3FFF_FFFF) | (PC & 0xC000_0000)
            //   4. WindowStart[WB_current] = 0
            //   5. WB = wb_dest
            //   6. PC = target_pc
            //
            // Window underflow vector offsets (Xtensa LX ISA RM §5.6):
            //   N=1 (UF4):  VECBASE + 0x040
            //   N=2 (UF8):  VECBASE + 0x0C0
            //   N=3 (UF12): VECBASE + 0x140
            //
            // EXCCAUSE: window underflow exceptions do NOT use EXCCAUSE. They vector
            // independently via dedicated slots (not the general exception path).
            //
            // N=0 note: RETW with a0[31:30]=0 would indicate a CALL0 return address
            // (which should use RET, not RETW). The wildcard arm in the UF vector
            // match covers N=3; N=0 is treated as N=3 by the same arm, which is
            // benign since CALL0 toolchains never emit RETW. If strict enforcement is
            // needed, add an explicit N=0 → illegal-instruction error here.
            Retw => self.exec_retw(bus, len),

            // BANY: taken if (as_ & at) != 0
            Bany { as_, at, offset } => self.exec_bany(bus, len, as_, at, offset),
            // BALL: taken if (as_ & at) == at  (all bits of at set in as_)
            Ball { as_, at, offset } => self.exec_ball(bus, len, as_, at, offset),
            // BNONE: taken if (as_ & at) == 0
            Bnone { as_, at, offset } => self.exec_bnone(bus, len, as_, at, offset),
            // BNALL: taken if (as_ & at) != at  (at least one bit of at missing in as_)
            Bnall { as_, at, offset } => self.exec_bnall(bus, len, as_, at, offset),
            // BBC: taken if bit (at & 0x1F) of as_ is CLEAR
            Bbc { as_, at, offset } => self.exec_bbc(bus, len, as_, at, offset),
            // BBS: taken if bit (at & 0x1F) of as_ is SET
            Bbs { as_, at, offset } => self.exec_bbs(bus, len, as_, at, offset),
            // BBCI: taken if bit `bit` (0..=31) of as_ is CLEAR
            Bbci { as_, bit, offset } => self.exec_bbci(bus, len, as_, bit, offset),
            // BBSI: taken if bit `bit` (0..=31) of as_ is SET
            Bbsi { as_, bit, offset } => self.exec_bbsi(bus, len, as_, bit, offset),
            // BEQZ: taken if as_ == 0
            Beqz { as_, offset } => self.exec_beqz(bus, len, as_, offset),
            // BNEZ: taken if as_ != 0
            Bnez { as_, offset } => self.exec_bnez(bus, len, as_, offset),
            // BLTZ: taken if (as_ as i32) < 0
            Bltz { as_, offset } => self.exec_bltz(bus, len, as_, offset),
            // BGEZ: taken if (as_ as i32) >= 0
            Bgez { as_, offset } => self.exec_bgez(bus, len, as_, offset),
            // BT bs: taken if boolean register BR[bs] == 1 (Boolean Option).
            Bt { bs, offset } => self.exec_bt(bus, len, bs, offset),
            // BF bs: taken if boolean register BR[bs] == 0 (Boolean Option).
            Bf { bs, offset } => self.exec_bf(bus, len, bs, offset),
            // BEQI: taken if as_ == imm  (decoder resolved B4CONST[r] into imm: i32)
            Beqi { as_, imm, offset } => self.exec_beqi(bus, len, as_, imm, offset),
            // BNEI: taken if as_ != imm
            Bnei { as_, imm, offset } => self.exec_bnei(bus, len, as_, imm, offset),
            // BLTI: taken if (as_ as i32) < imm  (signed)
            Blti { as_, imm, offset } => self.exec_blti(bus, len, as_, imm, offset),
            // BGEI: taken if (as_ as i32) >= imm  (signed)
            Bgei { as_, imm, offset } => self.exec_bgei(bus, len, as_, imm, offset),
            // BLTUI: taken if as_ < imm  (unsigned; decoder resolved B4CONSTU[r] into imm: u32)
            Bltui { as_, imm, offset } => self.exec_bltui(bus, len, as_, imm, offset),
            // BGEUI: taken if as_ >= imm  (unsigned)
            Bgeui { as_, imm, offset } => self.exec_bgeui(bus, len, as_, imm, offset),

            // ── MUL family ────────────────────────────────────────────────────────
            // MULL: low 32 bits of unsigned 32×32 product (same bits as signed).
            // SALT: AR[r] = (AR[s] < AR[t]) signed ? 1 : 0.
            Salt { ar, as_, at } => self.exec_salt(bus, len, ar, as_, at),
            // SALTU: AR[r] = (AR[s] < AR[t]) unsigned ? 1 : 0.
            Saltu { ar, as_, at } => self.exec_saltu(bus, len, ar, as_, at),
            Mull { ar, as_, at } => self.exec_mull(bus, len, ar, as_, at),
            // MULUH: upper 32 bits of unsigned 64-bit product.
            Muluh { ar, as_, at } => self.exec_muluh(bus, len, ar, as_, at),
            // MULSH: upper 32 bits of signed 64-bit product.
            Mulsh { ar, as_, at } => self.exec_mulsh(bus, len, ar, as_, at),
            // MUL16U: unsigned 16×16 → 32 product; only low 16 bits of each source used.
            Mul16u { ar, as_, at } => self.exec_mul16u(bus, len, ar, as_, at),
            // MUL16S: signed 16×16 → 32 product; low 16 sign-extended before multiply.
            Mul16s { ar, as_, at } => self.exec_mul16s(bus, len, ar, as_, at),
            // MAC16 AA: 16×16 into the 40-bit ACCHI:ACCLO accumulator.
            Mac16Aa { as_, at, half, op } => self.exec_mac16_aa(bus, len, as_, at, half, op),

            // ── DIV family ────────────────────────────────────────────────────
            // Divide-by-zero: set EXCCAUSE=6 (IntegerDivideByZeroCause) and
            // return Err(ExceptionRaised). Full vector dispatch deferred to Phase G.

            // QUOS ar, as_, at: signed quotient as_ / at.
            // i32::MIN / -1 wraps to i32::MIN per ISA RM §8 (saturating result).
            Quos { ar, as_, at } => self.exec_quos(bus, len, ar, as_, at),

            // QUOU ar, as_, at: unsigned quotient as_ / at.
            Quou { ar, as_, at } => self.exec_quou(bus, len, ar, as_, at),

            // REMS ar, as_, at: signed remainder as_ % at. Sign follows dividend (Rust `%` semantics).
            // i32::MIN % -1 = 0 (overflow corner; wrapping_rem handles this).
            Rems { ar, as_, at } => self.exec_rems(bus, len, ar, as_, at),

            // REMU ar, as_, at: unsigned remainder as_ % at.
            Remu { ar, as_, at } => self.exec_remu(bus, len, ar, as_, at),

            // ── E3: Bit-manip instructions ────────────────────────────────────

            // NSA ar, as_: Number of Sign bits minus 1.
            // Result = clz(if as_ >= 0 then as_ else !as_) - 1.
            // For as_>=0: counts leading 0 bits minus 1 (result range 0..=31).
            // For as_<0:  counts leading 1 bits minus 1 (same range).
            // NSA(0) = 31 (clz(0)=32, 32-1=31). NSA(-1) = 31 (clz(!0xFFFF)=32, -1=31).
            Nsa { ar, as_ } => self.exec_nsa(bus, len, ar, as_),

            // NSAU ar, as_: Number of leading zeros, Unsigned.
            // Result = clz(as_) for unsigned as_. NSAU(0) = 32.
            Nsau { ar, as_ } => self.exec_nsau(bus, len, ar, as_),

            // MIN ar, as_, at: ar = signed min(as_, at).
            Min { ar, as_, at } => self.exec_min(bus, len, ar, as_, at),

            // MAX ar, as_, at: ar = signed max(as_, at).
            Max { ar, as_, at } => self.exec_max(bus, len, ar, as_, at),

            // MINU ar, as_, at: ar = unsigned min(as_, at).
            Minu { ar, as_, at } => self.exec_minu(bus, len, ar, as_, at),

            // MAXU ar, as_, at: ar = unsigned max(as_, at).
            Maxu { ar, as_, at } => self.exec_maxu(bus, len, ar, as_, at),

            // SEXT ar, as_, t: sign-extend as_ from bit position t downward.
            // Decoder stores sa (7..=22) in the `t` field of the Instruction.
            // Bit[sa] of as_ is the sign bit; bits[sa-1:0] are preserved;
            // bits[31:sa] are filled with the value of bit[sa].
            // Equivalently: ((as_ as i32) << (31 - sa)) >> (31 - sa)
            Sext { ar, as_, t: sa } => self.exec_sext(bus, len, ar, as_, sa),

            // CLAMPS ar, as_, t: saturate signed as_ into (sa+1)-bit signed range.
            // Decoder stores sa (7..=22) in the `t` field of the Instruction.
            // Range: [-(2^sa), 2^sa - 1].  For sa=7: [-128, 127].
            Clamps { ar, as_, t: sa } => self.exec_clamps(bus, len, ar, as_, sa),

            // ── E4: Atomic memory instructions ───────────────────────────────

            // S32C1I at, as_, imm: Compare-and-swap.
            //
            // Semantic (ISA RM §8):
            //   EA = as_ + imm  (decoder pre-shifts imm by 2, so EA = as_ + imm directly)
            //   mem32 = bus.read_u32(EA)
            //   if mem32 == SCOMPARE1: bus.write_u32(EA, at)
            //   at = mem32  (old value always written back to at)
            //
            // Order: read mem first, compare, conditionally write, then update at.
            // For Plan 1 RAM there are no bus read/write side effects, so the order
            // only matters semantically. SCOMPARE1 is read via the SR dispatcher.
            S32c1i { at, as_, imm } => self.exec_s32c1i(bus, len, at, as_, imm),

            // L32AI at, as_, imm: Load Acquire Implicit.
            //
            // In Plan 1 (single-core, no SMP) this is identical to L32I.
            // The acquire barrier is a no-op; SMP ordering is deferred to Plan 4.
            // EA = as_ + imm  (decoder pre-shifts imm by 2).
            L32ai { at, as_, imm } => self.exec_l32ai(bus, len, at, as_, imm),

            // S32RI at, as_, imm: Store Release Implicit.
            //
            // In Plan 1 (single-core, no SMP) this is identical to S32I.
            // The release barrier is a no-op; SMP ordering is deferred to Plan 4.
            // EA = as_ + imm  (decoder pre-shifts imm by 2).
            S32ri { at, as_, imm } => self.exec_s32ri(bus, len, at, as_, imm),

            // ── F5: S32E / L32E — windowed exception store/load ──────────────
            //
            // These instructions are only valid when PS.EXCM == 1 (i.e. the CPU
            // is executing inside an exception/interrupt vector). Outside that
            // context they raise an IllegalInstruction exception (EXCCAUSE = 0).
            //
            // EA = as_ + imm  (imm is a pre-computed negative byte offset,
            // stored as two's-complement u32 by the decoder; range -64..-4).
            // Full vector dispatch for the exception path is deferred to Phase G;
            // for now we follow the E2 div-by-zero pattern and return
            // Err(ExceptionRaised { cause: 0 }).

            // S32E at, as_, imm: store at to [as_ + imm], privileged.
            //
            // The Xtensa LX ISA RM specifies S32E/L32E as privileged window-
            // spill helpers: legal when PS.EXCM=1 OR PS.RING=0 (kernel mode).
            // ESP-IDF's `_xt_lowint1` interrupt prologue runs with EXCM=0
            // (explicit PS write to 0x40021) but RING=0, then uses S32E to
            // mirror caller-save registers into the spill area below SP.
            // An EXCM-only check incorrectly faulted that path.
            S32e { at, as_, imm } => self.exec_s32e(bus, len, at, as_, imm),

            // L32E at, as_, imm: load [as_ + imm] into at, privileged.
            // Same EXCM=1 OR RING=0 gate as S32E.
            L32e { at, as_, imm } => self.exec_l32e(bus, len, at, as_, imm),

            // ── F6: MOVSP / ROTW ─────────────────────────────────────────────

            // MOVSP at, as_: move stack pointer between adjacent windowed frames.
            //
            // ISA RM §8 MOVSP semantics (Plan 1 safe-path-only implementation):
            //
            //   The instruction checks whether the *next* windowed frame (WindowBase+1)
            //   is currently live. If WindowStart[(WB+1) & 0xF] == 0 (frame not in use),
            //   this is the safe path: a[at] = a[as_], PC += len.
            //
            //   If the next frame IS in use (WS bit set), the hardware must spill/reload
            //   registers between frames before moving the SP. In Plan 1 we do not model
            //   the spill-to-memory ABI (that belongs in Phase G with full exception
            //   handler emulation). Instead, we raise EXCCAUSE=5 (AllocaCause), which is
            //   the documented exception that MOVSP triggers when it detects a live
            //   adjacent frame (per ISA RM §5.5.4: "MOVSP Window Overflow/Underflow").
            //
            // TODO(plan2): implement the full spill path: when WS[(WB+1)&0xF] is set,
            //   save a[(WB+1)*4 .. (WB+1)*4+3] to memory at [a[at]-16..a[at]-4], then
            //   perform the move, then restore from the new SP. This matches the
            //   __window_spill / alloca vector handler ABI used by GCC/ESP-IDF.
            Movsp { at, as_ } => self.exec_movsp(bus, len, at, as_),

            // ROTW n: rotate WindowBase by n (4-bit signed, range -8..=+7).
            //
            // ISA RM §8 ROTW semantics:
            //   WindowBase = (WindowBase + n) mod 16
            //   WindowStart is NOT modified.
            //
            // Privileged note: ROTW is a privileged instruction (valid only when
            // PS.RING == 0). Plan 1 does not model PS.RING (we always run at ring 0),
            // so the ring check is skipped.
            //
            // TODO(plan-priv): when PS.RING modelling is added, add a check here:
            //   if ps.ring() != 0 { raise PrivilegedCause (EXCCAUSE=8) }
            Rotw { n } => self.exec_rotw(bus, len, n),

            // ── G2: Exception / interrupt return instructions ─────────────────

            // RFE — Return From (level-1 general) Exception.
            //
            // ESP32-S3 LX7 ISA RM §4.4.2 / §8:
            //   PS.EXCM ← 0
            //   PS.INTLEVEL is left unchanged (not reset).
            //   PC ← EPC[1]
            //
            // Note: EPS1 does NOT exist on LX7 (the assembler rejects `rsr.eps1`).
            // Level-1 exceptions save PS in-place; the handler reads/modifies PS
            // directly via RSR/WSR. Only EXCM is cleared by RFE — INTLEVEL is left
            // to the handler to restore explicitly.
            // SYSCALL: raise the Syscall exception (EXCCAUSE=1, SyscallCause).
            // Per Xtensa ISA RM §4.6.5 it vectors to the (user/kernel) general
            // exception handler exactly like a synchronous exception, with
            // EPC1 pointing at the SYSCALL instruction. The firmware's
            // `_xt_to_syscall_exc` handler (window-spill for setjmp/longjmp,
            // libc) does the work and advances EPC1 past the instruction
            // before RFE. Newlib/Unity reach here during the test run.
            Syscall => self.exec_syscall(bus, len),

            Rfe => self.exec_rfe(bus, len),

            // RFDE — Return From Debug Exception. Handled same as RFE for Plan 1:
            // clear PS.EXCM, jump to EPC1. Full DEPC/debug-exception semantics are
            // deferred to a later plan.
            Rfde => self.exec_rfde(bus, len),

            // RFI n — Return From Interrupt at level n (n = 2..7 on LX7).
            //
            // ISA RM §4.4.3 / §8 RFI:
            //   PS ← EPS[n]   (restore full PS from saved copy)
            //   PC ← EPC[n]
            //
            // LX7 EPC/EPS SR IDs (hardware-verified, C2 table):
            //   EPC2..EPC7 = SR IDs 178..183
            //   EPS2..EPS7 = SR IDs 194..199
            //
            // Level 1 uses RFE (no EPS1 on LX7). Levels 2..7 use RFI. Level 0
            // and 1 are not valid targets for RFI on LX7; we silently treat them
            // as no-ops (stay at current PC, no state change) since privileged
            // firmware is the only caller and should not issue invalid RFI levels.
            Rfi { level } => self.exec_rfi(bus, len, level),

            // RFWO — Return From Window Overflow handler.
            //
            // Per QEMU `target/xtensa/translate.c::translate_rfw(par=true)`:
            //   1. PS.EXCM ← 0
            //   2. WindowStart[WindowBase] ← 0  (clear the spilled frame's bit;
            //      handler is currently in that frame's window after the entry
            //      rotation)
            //   3. WindowBase ← PS.OWB          (restore via `restore_owb`)
            //   4. PC ← EPC1                    (re-execute the faulting ENTRY)
            //
            // After RFWO, the re-executed ENTRY succeeds because WS at the
            // (previously conflicting) position is now 0, and ENTRY itself
            // sets WS[wb_new] for the new frame.
            Rfwo => self.exec_rfwo(bus, len),

            // RFWU — Return From Window Underflow handler.
            //
            // Per QEMU `translate_rfw(par=false)`:
            //   1. PS.EXCM ← 0
            //   2. WindowStart[WindowBase] ← 1  (mark the reloaded frame live;
            //      handler is currently in that frame's window after the entry
            //      rotation)
            //   3. WindowBase ← PS.OWB          (restore via `restore_owb`)
            //   4. PC ← EPC1                    (re-execute the faulting RETW)
            //
            // The re-executed RETW succeeds because WS[wb_dest] is now set.
            Rfwu => self.exec_rfwu(bus, len),

            // ── G3: Special-Register / User-Register access ──────────────────
            //
            // RSR at, sr / WSR at, sr / XSR at, sr — atomic read/write/swap of
            // an SR. The SR file holds most SRs; PS, WINDOWBASE, WINDOWSTART
            // live elsewhere on the CPU and route through `read_sr`/`write_sr`.
            //
            // Per ISA RM §5.5, RSR/WSR for unimplemented SRs raise an
            // IllegalInstructionCause exception. We follow Plan 1 policy of
            // permissive-zero for unknown SRs (read returns 0; write is a NOP)
            // because most ESP-IDF / esp-hal startup code reads/writes SRs that
            // we model only as storage (no behavioural side-effects). Genuine
            // privilege checks (PS.RING) are not enforced here because all
            // firmware we simulate runs in ring 0.
            Rsr { at, sr } => self.exec_rsr(bus, len, at, sr),
            Wsr { at, sr } => self.exec_wsr(bus, len, at, sr),
            Xsr { at, sr } => self.exec_xsr(bus, len, at, sr),
            // RUR ar, ur / WUR at, ur — User-Register read/write. URs are a
            // separate 8-bit-ID space from SRs; we model them as a simple
            // [u32; 256] storage array. The commonly-used URs are THREADPTR
            // (231), FCR (232), FSR (233). Floating-point semantics of FCR/FSR
            // are not modeled; they roundtrip as plain storage.
            Rur { ar, ur } => self.exec_rur(bus, len, ar, ur),
            Wur { at, ur } => self.exec_wur(bus, len, at, ur),

            // EXTUI ar, at, shift, bits: ar = (at >> shift) & ((1<<bits)-1).
            // bits ∈ 1..=16, shift ∈ 0..=31. The mask wraps cleanly because
            // `1u32 << 16` is well-defined; for bits=16 we use 0xFFFF.
            Extui {
                ar,
                at,
                shift,
                bits,
            } => self.exec_extui(bus, len, ar, at, shift, bits),

            // RSIL at, level: atomic { at = PS; PS.INTLEVEL = level; }.
            //
            // Used by esp-hal critical sections to mask interrupts up to a
            // given priority, returning the previous PS so a later WSR.PS
            // can restore it. Per ISA RM the only PS bits modified are
            // INTLEVEL[3:0]; EXCM/UM/CALLINC/etc. are preserved.
            Rsil { at, level } => self.exec_rsil(bus, len, at, level),

            // ILL / ILL.N — illegal instruction (intentional trap).
            //
            // Xtensa ISA RM §3.5.7 "ILL.N" and §3.5.6 "ILL": these encodings
            // are defined to raise an IllegalInstructionCause exception
            // (EXCCAUSE=0, vector = VECBASE+0x300). They're emitted by the
            // toolchain as "should never reach here" safety nets — most
            // commonly the `memw; ill.n` sequence that follows a write to a
            // RTC_CNTL reset register, where on real silicon the chip resets
            // before the ILL.N is fetched. Without this arm, the simulator's
            // executor falls through to NotImplemented and reports
            // "exec: Ill", which masks the fact that the firmware reached
            // the trap deliberately.
            //
            // Encoding (HW-oracle verified, see decoder/xtensa_narrow.rs):
            //   ILL.N  → 16-bit `6d f0` (op0=0xD, r=0xF, t-field=6, s=0)
            //   ILL    → 24-bit `00 00 00` (routed via Unknown today; same
            //             EXCCAUSE=0 semantics, so leaving the alias).
            Ill => self.exec_ill(bus, len),

            // ── Single-precision FPU (Xtensa LX7 hardware FPU) ──────────────
            // The FR file is `self.fp` (raw u32 bit patterns); arithmetic goes
            // through Rust `f32`, which gives IEEE-754 round-to-nearest and
            // correct NaN/inf/signed-zero handling for free. FCR rounding-mode
            // overrides are not modeled (firmware leaves it at the default).
            AddS { fr, fs, ft } => self.exec_add_s(bus, len, fr, fs, ft),
            SubS { fr, fs, ft } => self.exec_sub_s(bus, len, fr, fs, ft),
            MulS { fr, fs, ft } => self.exec_mul_s(bus, len, fr, fs, ft),
            // madd.s: fr = fr + fs*ft. f32::mul_add would give a fused (single-
            // rounding) result; the Xtensa FPU rounds the product and the sum
            // separately, so use discrete ops to match the hardware bit-for-bit.
            MaddS { fr, fs, ft } => self.exec_madd_s(bus, len, fr, fs, ft),
            MsubS { fr, fs, ft } => self.exec_msub_s(bus, len, fr, fs, ft),
            // Divide / square-root assists (FP option, ROM/libgcc `__divsf3`,
            // `sqrtf`): semantics in `fp_assist`.
            MaddnS { fr, fs, ft } => self.exec_maddn_s(bus, len, fr, fs, ft),
            DivnS { fr, fs, ft } => self.exec_divn_s(bus, len, fr, fs, ft),
            ConstS { fr, imm } => self.exec_const_s(bus, len, fr, imm),
            FpAssist { fr, fs, op } => self.exec_fp_assist(bus, len, fr, fs, op),
            // abs.s / neg.s operate on the sign bit only (preserve NaN payload).
            AbsS { fr, fs } => self.exec_abs_s(bus, len, fr, fs),
            NegS { fr, fs } => self.exec_neg_s(bus, len, fr, fs),
            MovS { fr, fs } => self.exec_mov_s(bus, len, fr, fs),
            // rfr ar, fs : AR[ar] = raw bits of f[fs] (move FR → AR, no convert).
            Rfr { ar, fs } => self.exec_rfr(bus, len, ar, fs),
            // wfr fr, as_ : f[fr] = raw bits of AR[as_] (move AR → FR, no convert).
            Wfr { fr, as_ } => self.exec_wfr(bus, len, fr, as_),
            // float.s fr, as_, imm : f[fr] = (f32)(i32)AR[as_] * 2^-imm.
            FloatS { fr, as_, imm } => self.exec_float_s(bus, len, fr, as_, imm),
            UfloatS { fr, as_, imm } => self.exec_ufloat_s(bus, len, fr, as_, imm),
            // trunc.s / utrunc.s : scale by 2^imm then round toward zero.
            // round.s / ceil.s / floor.s : round to nearest / up / down.
            // Out-of-range / NaN saturate the way Rust's `as` cast does, which
            // matches the FPU's saturating overflow behaviour closely enough
            // for the firmware paths we care about.
            TruncS { ar, fs, imm } => self.exec_trunc_s(bus, len, ar, fs, imm),
            UtruncS { ar, fs, imm } => self.exec_utrunc_s(bus, len, ar, fs, imm),
            RoundS { ar, fs, imm } => self.exec_round_s(bus, len, ar, fs, imm),
            CeilS { ar, fs, imm } => self.exec_ceil_s(bus, len, ar, fs, imm),
            FloorS { ar, fs, imm } => self.exec_floor_s(bus, len, ar, fs, imm),
            // FP conditional moves: predicate on an AR register, copy FR→FR.
            MoveqzS { fr, fs, at } => self.exec_moveqz_s(bus, len, fr, fs, at),
            MovnezS { fr, fs, at } => self.exec_movnez_s(bus, len, fr, fs, at),
            MovltzS { fr, fs, at } => self.exec_movltz_s(bus, len, fr, fs, at),
            MovgezS { fr, fs, at } => self.exec_movgez_s(bus, len, fr, fs, at),
            // movf.s / movt.s: predicate on boolean register BR[bt].
            MovfS { fr, fs, bt } => self.exec_movf_s(bus, len, fr, fs, bt),
            MovtS { fr, fs, bt } => self.exec_movt_s(bus, len, fr, fs, bt),
            // FP compare → boolean register BR[br]. Ordered predicates are
            // false when either operand is NaN; unordered are true on NaN.
            CmpS { br, fs, ft, kind } => self.exec_cmp_s(bus, len, br, fs, ft, kind),
            // FP loads/stores. The FR file holds raw 32-bit patterns, and the
            // bus moves 4 bytes verbatim, so memory round-trips the bit pattern.
            Lsi { ft, as_, imm } => self.exec_lsi(bus, len, ft, as_, imm),
            Lsiu { ft, as_, imm } => self.exec_lsiu(bus, len, ft, as_, imm),
            Ssi { ft, as_, imm } => self.exec_ssi(bus, len, ft, as_, imm),
            Ssiu { ft, as_, imm } => self.exec_ssiu(bus, len, ft, as_, imm),
            // Indexed FP loads/stores: EA = AR[as_] + AR[at]. The *U (xp)
            // forms write the computed address back into AR[as_].
            Lsx { fr, as_, at } => self.exec_lsx(bus, len, fr, as_, at),
            Lsxu { fr, as_, at } => self.exec_lsxu(bus, len, fr, as_, at),
            Ssx { fr, as_, at } => self.exec_ssx(bus, len, fr, as_, at),
            Ssxu { fr, as_, at } => self.exec_ssxu(bus, len, fr, as_, at),

            // Unknown opcode: raise IllegalInstruction (EXCCAUSE=0).
            //
            // Xtensa LX7 ISA RM §5.2: executing an instruction not defined in the
            // ISA raises a general exception with EXCCAUSE=0 (IllegalInstruction).
            // This is the Plan-1 digital-twin guarantee: any byte pattern decoded
            // as Unknown by the decode layer faithfully raises EXCCAUSE=0, matching
            // real ESP32-S3 hardware behaviour.
            Unknown(_) => self.raise_general_exception(0),

            // Defensive guard for any instruction variant not yet wired into
            // the executor. Currently unreachable (every variant is handled),
            // but kept so adding a decoder variant fails loudly at runtime
            // rather than silently mis-executing.
            #[allow(unreachable_patterns)]
            _ => Err(SimulationError::NotImplemented(format!("exec: {:?}", ins))),
        }
    }

    /// `execute` for the step loop. The common ALU, load/store and branch
    /// variants run inline here; everything else goes to `execute`, which is
    /// kept out of line. `execute` is one big function with a six-register
    /// prologue, a 0x88-byte frame and its result returned through memory, so
    /// calling it for an `addi` cost ~22 Ir of entry/exit per instruction.
    #[inline(always)]
    fn execute_hot(
        &mut self,
        ins: xtensa::Instruction,
        bus: &mut dyn Bus,
        len: u32,
    ) -> SimResult<()> {
        use xtensa::Instruction::*;
        if self.window_overflow_vectored(&ins) {
            return Ok(());
        }
        match ins {
            Add { ar, as_, at } => self.exec_add(bus, len, ar, as_, at),
            Sub { ar, as_, at } => self.exec_sub(bus, len, ar, as_, at),
            And { ar, as_, at } => self.exec_and(bus, len, ar, as_, at),
            Or { ar, as_, at } => self.exec_or(bus, len, ar, as_, at),
            Movi { at, imm } => self.exec_movi(bus, len, at, imm),
            Addi { at, as_, imm8 } => self.exec_addi(bus, len, at, as_, imm8),
            Addmi { at, as_, imm } => self.exec_addmi(bus, len, at, as_, imm),
            Slli { ar, as_, shamt } => self.exec_slli(bus, len, ar, as_, shamt),
            Srli { ar, at, shamt } => self.exec_srli(bus, len, ar, at, shamt),
            Extui {
                ar,
                at,
                shift,
                bits,
            } => self.exec_extui(bus, len, ar, at, shift, bits),
            L32i { at, as_, imm } => self.exec_l32i(bus, len, at, as_, imm),
            L32r {
                at,
                pc_rel_byte_offset,
            } => self.exec_l32r(bus, len, at, pc_rel_byte_offset),
            S32i { at, as_, imm } => self.exec_s32i(bus, len, at, as_, imm),
            L8ui { at, as_, imm } => self.exec_l8ui(bus, len, at, as_, imm),
            J { offset } => self.exec_j(bus, len, offset),
            Beqz { as_, offset } => self.exec_beqz(bus, len, as_, offset),
            Bnez { as_, offset } => self.exec_bnez(bus, len, as_, offset),
            Beq { as_, at, offset } => self.exec_beq(bus, len, as_, at, offset),
            Bne { as_, at, offset } => self.exec_bne(bus, len, as_, at, offset),
            Beqi { as_, imm, offset } => self.exec_beqi(bus, len, as_, imm, offset),
            Bnei { as_, imm, offset } => self.exec_bnei(bus, len, as_, imm, offset),
            Bltu { as_, at, offset } => self.exec_bltu(bus, len, as_, at, offset),
            Bgeu { as_, at, offset } => self.exec_bgeu(bus, len, as_, at, offset),
            Bbci { as_, bit, offset } => self.exec_bbci(bus, len, as_, bit, offset),
            _ => self.execute(ins, bus, len),
        }
    }

    /// Apply branch condition: if taken, jump to `pc + offset` (offset pre-baked with +4);
    /// otherwise advance by `len` bytes.
    #[inline]
    fn branch(&mut self, offset: i32, len: u32, cond: bool) {
        if cond {
            self.pc = self.pc.wrapping_add(offset as u32);
            self.branched = true;
        } else {
            self.pc = self.pc.wrapping_add(len);
        }
    }

    // ── Interrupt dispatch helpers ────────────────────────────────────────────

    /// This CPU's core id, derived from PRID exactly as the firmware does
    /// (`xPortGetCoreID()` = `(PRID >> 13) & 1`): PRO_CPU PRID `0xCDCD` → 0,
    /// APP_CPU PRID `0xABAB` → 1.
    #[inline]
    fn core_id(&self) -> u8 {
        ((self.sr.read(crate::cpu::xtensa_sr::PRID) >> 13) & 1) as u8
    }

    /// Compute the highest priority level of any pending-and-enabled interrupt.
    ///
    /// Returns `Some(level)` if `(INTERRUPT & INTENABLE) != 0`, else `None`.
    /// The level is the maximum over all set bits in the masked-pending word,
    /// using `IRQ_LEVELS` indexed by bit position.
    fn pending_irq_level(&self, bus: &dyn Bus) -> Option<u8> {
        // Hold IRQs across the CALL→RETW gap of a windowed ROM thunk return
        // (see `defer_irq_until_retw`).
        if self.defer_irq_until_retw {
            return None;
        }
        // Plan 3: aggregate pending IRQs from two sources:
        //   1. SR-file INTERRUPT register (firmware can software-trigger via WSR).
        //   2. Bus's pending_cpu_irqs (peripheral source IDs routed through
        //      the ESP32-S3 intmatrix in tick_peripherals_with_costs).
        // Per-core routing handled by the bus: PRO_CPU takes peripheral IRQs,
        // both cores take their own cross-core FROM_CPU IPIs.
        let bus_irqs = bus.pending_cpu_irqs(self.core_id());
        // An edge line that rose since the last sample is pending too: the
        // next step latches it (see `latch_edge_irqs`).
        let rising = bus_irqs & self.profile.edge_irq_mask & !self.edge_irq_seen;
        self.irq_level_with((bus_irqs & !self.profile.edge_irq_mask) | rising)
    }

    /// Bus IRQ word for this core, through the in-batch memo (see
    /// `bus_irq_memo`).
    #[inline]
    fn bus_irqs_memo(&mut self, bus: &dyn Bus) -> u32 {
        match self.bus_irq_memo {
            Some(v) => v,
            None => {
                let v = bus.pending_cpu_irqs(self.core_id());
                if self.in_step_batch {
                    self.bus_irq_memo = Some(v);
                }
                v
            }
        }
    }

    /// Latch rising edges of the profile's edge-type lines into `INTERRUPT`,
    /// as an XEA2 core does for `XTHAL_INTTYPE_EXTERN_EDGE` inputs: the bit
    /// then stays set until firmware writes `INTCLEAR`, whatever the line does
    /// afterwards. Sampled every step, including with `PS.EXCM` set, so a
    /// pulse that rises inside a handler is not lost.
    #[inline(never)]
    fn latch_edge_irqs(&mut self, bus: &dyn Bus) {
        let lines = self.bus_irqs_memo(bus) & self.profile.edge_irq_mask;
        let rising = lines & !self.edge_irq_seen;
        self.edge_irq_seen = lines;
        if rising != 0 {
            self.sr.raise_interrupt_bits(rising);
        }
    }

    /// [`Self::pending_irq_level`] for `step`: inside `step_batch` the bus's IRQ
    /// word comes from `bus_irq_memo` (see its doc) instead of a vtable call
    /// per instruction. Same answer, by the memo's invariant; the SR half is
    /// read live every time.
    #[inline]
    fn pending_irq_level_memo(&mut self, bus: &dyn Bus) -> Option<u8> {
        if self.defer_irq_until_retw {
            return None;
        }
        // A hit needs no `in_step_batch` test: the memo is only ever FILLED
        // inside a batch, and the batch clears it on the way out.
        let bus_irqs = self.bus_irqs_memo(bus);
        self.irq_level_with(bus_irqs & !self.profile.edge_irq_mask)
    }

    /// The SR half of the IRQ check: the highest level among the bits set in
    /// `(INTERRUPT | bus_irqs) & INTENABLE`.
    ///
    /// The step loop asks this before every instruction and the answer is
    /// almost always "nothing pending", so the zero test is inline and the
    /// level search is out of line: as one `#[inline]` function LLVM kept it
    /// out of line whole, and the call cost 6 Ir per instruction.
    ///
    /// Edge-type lines (`profile.edge_irq_mask`) count only once latched into
    /// `INTERRUPT`; the raw bus level of such a line is not a request.
    #[inline(always)]
    fn irq_level_with(&self, bus_irqs: u32) -> Option<u8> {
        let pending = (self.sr.read(INTERRUPT) | bus_irqs) & self.sr.read(INTENABLE);
        if pending == 0 {
            return None;
        }
        self.highest_irq_level(pending)
    }

    #[inline(never)]
    fn highest_irq_level(&self, pending: u32) -> Option<u8> {
        self.profile.highest_level(pending)
    }

    /// One instruction: [`Cpu::step`]'s body. `inline(always)` so
    /// `step_batch` can inline it into the batch loop (plan step 3); `Cpu::step`
    /// is a one-line out-of-line wrapper around it for every other caller.
    #[inline(always)]
    fn step_body(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
    ) -> SimResult<()> {
        // Instruction tracing is the same contract every other core honours
        // (`on_step_start` / `InstructionRetired` / `on_step_end`); see
        // `tests/cpu_trace_conformance.rs`, which fails if a core stops
        // emitting it. Building the register view costs real time, so every
        // trace-only path below is gated on somebody actually observing.
        let observed = !observers.is_empty();
        // Dual-core: a halted CPU contributes nothing — skip the entire
        // step (no CCOUNT advance, no fetch, no IRQ dispatch). Real
        // silicon's APP_CPU sits in reset until PRO_CPU releases it; we
        // model that by leaving `halted=true` until the boot-addr thunk
        // captures the entry point and unhalts the secondary CPU.
        if self.halted {
            return Ok(());
        }
        // FreeRTOS may have switched tasks via stack context restore without
        // our RFE; re-bind CALL8 preserve for the current TCB if needed.
        // Skip when WAITI-parked: idle task is not mid-context-switch.
        if !self.waiti_parked {
            self.maybe_restore_task_preserve(bus);
        }
        // ── Pre-fetch interrupt check ─────────────────────────────────────────
        // Per Xtensa ISA RM §4.4.1: check for pending interrupts before fetching
        // the next instruction.
        //
        // Dispatch conditions (all must be true):
        //   1. PS.EXCM == 0  (if EXCM=1, even high-priority ints are blocked for
        //                     medium levels; for high-priority levels EXCM is set
        //                     to 0 on entry, but we still gate on it here to avoid
        //                     re-entry from within a level-1 handler).
        //   2. (INTERRUPT & INTENABLE) != 0
        //   3. highest_pending_level > PS.INTLEVEL
        //
        // Note: INTENABLE defaults to 0 at reset, so existing tests are unaffected.
        // Advance CCOUNT one cycle per executed instruction (rough but
        // monotonic). When CCOUNT crosses CCOMPARE0, raise the timer-0
        // interrupt (bit 6 in INTERRUPT SR = ESP32 internal timer 0, level 1).
        // FreeRTOS-on-Xtensa uses this as its tick source via `_xt_int6`.
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT};
        let ccount_before = self.sr.read(CCOUNT);
        let ccount_after = ccount_before.wrapping_add(1);
        self.sr.write(CCOUNT, ccount_after);
        // CCOMPARE0 is 0 from reset until firmware arms the tick. The armed
        // flag is updated by every store of that register, so the unarmed
        // step does not read it. The crossing test is unchanged.
        if self.sr.ccompare0_armed() {
            let ccompare0 = self.sr.read(CCOMPARE0);
            if ccount_before < ccompare0 && ccount_after >= ccompare0 {
                // Edge-triggered: raise pending bit 6 in INTERRUPT. Use the
                // engine-facing helper because WSR.INTERRUPT writes are ignored
                // (the SR is hardware-latched — INTSET/INTCLEAR is the SW path).
                self.sr.raise_interrupt_bits(1 << 6);
            }
        }

        if self.profile.edge_irq_mask != 0 {
            self.latch_edge_irqs(bus);
        }

        if !self.ps.excm() {
            if let Some(irq_level) = self.pending_irq_level_memo(bus) {
                if irq_level > self.ps.intlevel() {
                    self.waiti_parked = false;
                    return self.dispatch_irq(irq_level, bus);
                }
            }
        }

        // WAITI park: stay at the same PC without re-fetching/decoding.
        // Dual-core APP_CPU spends most cycles here after FreeRTOS idle starts;
        // skipping fetch/decode is the highest-ROI dual-core idle win that
        // still advances CCOUNT (and therefore CCOMPARE0 tick edges).
        if self.waiti_parked {
            return Ok(());
        }

        // ── Phase 3.2 JIT fast-path (issue #124) ──────────────────────────────
        // If the JIT cache holds a compiled block at this PC, run it in lieu
        // of the per-instruction fetch/decode/execute. The compiled block
        // covers one full pass of the basic block; control returns here with
        // an exit code that says where to continue.
        #[cfg(feature = "jit")]
        {
            // A compiled block retires many instructions without passing
            // through the fetch/decode path, so it cannot emit the per-step
            // trace. Fall back to the interpreter whenever anyone is
            // observing — an empty trace is worse than a slow one.
            if self.jit_enabled && !observed {
                if let Some(_n) = self.try_jit_step(bus)? {
                    // A compiled block may have loaded or stored anything.
                    self.bus_irq_memo = None;
                    return Ok(());
                }
            }
        }

        let pc = self.pc;

        // Fast path: serve the fetch out of the cached IRAM/flash slice
        // pointer if PC still falls inside the cached peripheral AND we
        // have enough bytes for the worst-case 4-byte body read. This
        // dodges the bus dispatcher (peripheral lookup + virtual
        // `read_u32` + `RefCell::borrow`) entirely for hot loops
        // (#119 Phase 1.2).
        let pc_u64 = pc as u64;

        // Decode cache: a hit skips fetch AND decode entirely. Direct-mapped
        // by `(pc >> 1)`; `tag == pc` guards aliasing; the generation guards
        // staleness (bumped on every fetch-cache invalidation).
        let dc_idx = (pc as usize >> 1) & DECODE_CACHE_MASK;
        let entry = &self.decode_cache[dc_idx];
        let dc_hit = if entry.generation == self.cur_decode_gen && entry.tag == pc {
            Some((entry.len, entry.ins, entry.bus_free))
        } else {
            None
        };

        let (len, ins, free) = if let Some((l, i, f)) = dc_hit {
            (l, i, f)
        } else {
            // Installed before the first fetch. Intercepts never populate a
            // decode slot, so ordinary cache hits need no lookup.
            if let Some((_, hook)) = self.entry_hooks.iter().find(|(addr, _)| *addr == pc) {
                self.bus_irq_memo = None;
                return hook.clone()(self, bus);
            }
            let cache_hit = match self.fetch_cache {
                Some((start, end, ptr_addr)) if pc_u64 >= start && pc_u64 + 4 <= end => {
                    Some((start, ptr_addr))
                }
                _ => None,
            };

            let (b0, len, ins) = if let Some((start, ptr_addr)) = cache_hit {
                // SAFETY: cache was populated by `Bus::fetch_slice`, which
                // returns a pointer into a `RamPeripheral` backing buffer.
                // The buffer is fixed-size for the peripheral's lifetime
                // (see `system::xtensa::RamPeripheral` INVARIANT) and the
                // CPU invalidates the cache on any bus write that lands in
                // the cached range, on IRQ dispatch, and on snapshot
                // restore. We've already bounds-checked `pc + 4 <= end`.
                let off = (pc_u64 - start) as usize;
                unsafe {
                    let p = (ptr_addr as *const u8).add(off);
                    let b0 = *p;
                    let len = xtensa_length::instruction_length(b0);
                    let ins = if len == 2 {
                        let hw = u16::from_le_bytes([*p, *p.add(1)]);
                        xtensa_narrow::decode_narrow(hw)
                    } else {
                        let w = u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]);
                        xtensa::decode(w)
                    };
                    (b0, len, ins)
                }
            } else {
                // Slow path: ask the bus, then try to populate the cache
                // for next time. Non-RAM peripherals (RomThunkBank, GPIO,
                // declarative regs, …) keep returning `None` from
                // `fetch_slice` and stay on the slow path forever — that's
                // intentional: side-effect-bearing reads must run through
                // the bus -- which is also why they drop the IRQ memo.
                self.bus_irq_memo = None;
                let b0 = bus.read_u8(pc_u64)?;
                let len = xtensa_length::instruction_length(b0);
                let ins = if len == 2 {
                    let hw = bus.read_u16(pc_u64)?;
                    xtensa_narrow::decode_narrow(hw)
                } else {
                    let w = bus.read_u32(pc_u64)?;
                    xtensa::decode(w)
                };
                if self.fetch_cache.is_none() {
                    if let Some((start, end, slice)) = bus.fetch_slice(pc_u64) {
                        // Stash pointer-as-usize; see `fetch_cache` doc for
                        // the Send + lifetime story.
                        self.fetch_cache = Some((start, end, slice.as_ptr() as usize));
                    }
                }
                (b0, len, ins)
            };

            // S32E/L32E are 3-byte wide instructions with op0=0 (QRST), op1=9
            // (LSC4), op2=4/0 — decoded by the standard wide path and dispatched
            // through QRST. No special predecode needed; byte0 low nibble = 0
            // (op0=0), so the length predecoder correctly returns 3.
            //
            // (An earlier draft routed S32E via op0=9, requiring a special
            // EXCM-gated predecode here. That decoder agreed with hand-crafted
            // test inputs but rejected real esp-hal firmware. See Plan 3 Task 10
            // case study.)

            let _ = b0; // retained for documentation parity with the slow path
            let free = bus_free(&ins);
            self.decode_cache[dc_idx] = DecodeEntry {
                tag: pc,
                generation: self.cur_decode_gen,
                len,
                bus_free: free,
                ins,
            };
            (len, ins, free)
        };
        // Raw encoding for the trace. Read at the same widths the fetch path
        // uses so an observed run touches exactly the bytes an unobserved one
        // does — a trace that perturbs the run it is measuring is useless.
        let raw = if observed {
            self.bus_irq_memo = None;
            self.raw_word_for_trace(bus, pc, len)
        } else {
            0
        };
        if observed {
            for obs in observers {
                obs.on_step_start(pc, raw);
            }
        }

        self.branched = false;
        let fall_through_pc = pc.wrapping_add(len);
        // Dropped BEFORE the instruction runs, not after: nothing reads the
        // memo until the next step, so the effect is the same, and nothing
        // has to stay live across the `execute` call (keeping `ins` alive for
        // an after-the-fact `bus_free(&ins)` cost 6 Ir/step at this call on
        // the first cut of this change).
        if !free {
            self.bus_irq_memo = None;
        }
        self.execute_hot(ins, bus, len)?;

        // Zero Overhead Loop post-instruction check (ISA RM §7.4.3 "Loop
        // and Branch Interaction"): the implicit branch back to LBEG
        // fires when the PREVIOUS instruction's natural fall-through path
        // reaches LEND. A taken branch that happens to land at LEND from
        // inside the body must NOT trigger loop-back — strlen relies on
        // this: it ends the loop body with `bnone …, LEND` to exit early,
        // expecting LEND to be the post-loop epilogue. The `branched` flag
        // (set inside `branch()` when a conditional branch fires) tells
        // us whether the last step took a branch or fell through.
        use crate::cpu::xtensa_sr::{LBEG, LCOUNT, LEND};
        let lcount = self.sr.read(LCOUNT);
        let lend = self.sr.read(LEND);
        if lcount > 0 && self.pc == lend && fall_through_pc == lend && !self.branched {
            self.sr.write(LCOUNT, lcount - 1);
            self.pc = self.sr.read(LBEG);
        }

        if observed {
            // a0..a15 as the window currently sees them, then PC. The window
            // view is the one that matters on Xtensa: a raw physical-file dump
            // would not line up with the disassembly a reader is holding.
            let mut registers = [0u32; 18];
            for (i, slot) in registers[..16].iter_mut().enumerate() {
                *slot = self.regs.read_logical(i as u8);
            }
            // Standard trailer (see `SimulationObserver`): SP then PC. On
            // Xtensa the stack pointer is a1 in the current window.
            registers[16] = self.regs.read_logical(1);
            registers[17] = self.pc;

            crate::emit_trace_event(
                observers,
                labwired_hw_trace::TraceEvent::InstructionRetired { pc, opcode: raw },
            );
            for obs in observers {
                obs.on_step_end(1, &registers);
            }
        }
        Ok(())
    }

    /// Dispatch an interrupt at the given priority `level`.
    ///
    /// Implements Xtensa LX ISA RM §4.4.1 "Interrupt Entry" for ESP32-S3 LX7:
    ///
    /// **Level 1** (uses kernel exception vector, shares with general exceptions):
    ///   1. EPC1     ← PC
    ///   2. EXCCAUSE ← 4 (Level1InterruptCause)
    ///   3. PS.EXCM  ← 1  (PS.INTLEVEL unchanged)
    ///   4. PC       ← VECBASE + 0x300
    ///
    /// **Levels 2..7** (dedicated high-priority interrupt vectors):
    ///   1. EPC[level] ← PC
    ///   2. EPS[level] ← PS
    ///   3. PS.INTLEVEL ← level  (PS.EXCM cleared for level > EXCM_LEVEL, unchanged otherwise)
    ///   4. PC         ← VECBASE + IRQ_VECTOR_OFFSETS[level]
    ///
    /// For levels 2..EXCM_LEVEL (2..3 on ESP32-S3), the Xtensa ISA specifies
    /// that PS.EXCM is set to 1 on entry (medium-priority interrupt entry behaves
    /// like exception entry). For levels > EXCM_LEVEL (4..7), PS.EXCM is cleared
    /// (high-priority: only INTLEVEL gates further interrupts).
    ///
    /// Returns `Ok(())` — unlike `raise_general_exception`, interrupt dispatch
    /// is not an error; the CPU simply redirects to the ISR vector.
    fn dispatch_irq(&mut self, level: u8, bus: &mut dyn Bus) -> SimResult<()> {
        // Clears and resettles bus-side pending bits, and may spill windows
        // through the bus: the IRQ memo is stale after this.
        self.bus_irq_memo = None;
        // PC is about to jump into a vector — drop the IRAM/flash
        // fetch cache so the first fetch in the handler re-resolves
        // through the bus (and re-populates the cache for the new
        // region). #119 Phase 1.2.
        self.invalidate_fetch_cache();
        // Shadow mode: outer CALL frames live only in call_preserve until
        // spilled. FreeRTOS may task-switch inside the ISR without calling
        // xthal_window_spill — snapshot preserve+WS, spill to the task stack
        // (OF/UF save areas for a possible switch), then keep the snapshot for
        // same-task RFE restore (so NotifyTake→ipc_task a5/a6 survive).
        if !self.faithful_windows {
            self.push_irq_window_frame(bus); // snapshot preserve + park under TCB
            self.spill_call_preserve_to_stack(bus)?;
        }
        let entry_pc = self.pc;
        let vecbase = self.sr.read(VECBASE);
        let vector_offset = self.profile.level_vector_offsets[level.min(7) as usize];

        if level == 1 {
            // Level-1 interrupt: vectors to the GENERAL EXCEPTION handler
            // chosen by PS.UM (user-mode bit, PS[5]):
            //   PS.UM = 0 → KernelExceptionVector at VECBASE + 0x300
            //   PS.UM = 1 → UserExceptionVector   at VECBASE + 0x340
            // Most ESP-IDF task/interrupt code runs in user mode (PS.UM = 1),
            // and only that vector has the actual dispatch logic that branches
            // to `_xt_lowint1` for EXCCAUSE=4. The kernel vector starts with a
            // `break 1,0` panic trap — using it when PS.UM=1 would deadlock.
            self.sr.write(EPC1, entry_pc);
            self.sr.write(EXCCAUSE, EXCCAUSE_LEVEL1_INTERRUPT as u32);
            self.ps.set_excm(true);
            let level1_offset = if (self.ps.as_raw() >> 5) & 1 == 1 {
                self.profile.user_vector_offset
            } else {
                self.profile.kernel_vector_offset
            };
            self.pc = vecbase.wrapping_add(level1_offset);
        } else {
            // Level 2..7: dedicated interrupt vector.
            // Save PC and PS into EPC[level]/EPS[level].
            let saved_ps = self.ps.as_raw();
            let epc_sr = [0u16, EPC1, EPC2, EPC3, EPC4, EPC5, EPC6, EPC7];
            let eps_sr = [0u16, 0u16, EPS2, EPS3, EPS4, EPS5, EPS6, EPS7];
            let l = level as usize;
            self.sr.write(epc_sr[l], entry_pc);
            self.sr.write(eps_sr[l], saved_ps);

            // Update PS: set INTLEVEL to the dispatched level. Always set
            // PS.EXCM=1 — high-priority interrupt handlers on ESP32 (e.g.,
            // `xt_highint5`) use S32E/L32E for the window-spill prologue,
            // and those instructions require PS.EXCM=1 to avoid raising a
            // GeneralException (cause 0). RFI restores the original PS so
            // this isn't load-bearing after the handler returns.
            let mut new_ps = self.ps;
            new_ps.set_intlevel(level);
            new_ps.set_excm(true);
            self.ps = new_ps;
            self.pc = vecbase.wrapping_add(vector_offset);
        }

        // Plan 3: clear the bus-side pending bits at this level so we don't
        // re-fire next tick. The firmware ISR is responsible for clearing
        // the underlying source-side pending bit (INT_CLR on the peripheral)
        // before the source re-asserts.
        //
        // Edge-type slots are skipped: their request already lives in the
        // `INTERRUPT` latch, and dropping the raw line would read as a falling
        // edge and re-latch a phantom request when the line is re-derived.
        for slot in 0..32u8 {
            if self.profile.irq_levels[slot as usize] == level
                && self.profile.edge_irq_mask & (1 << slot) == 0
            {
                bus.clear_cpu_irq_pending(self.core_id(), slot);
            }
        }
        // A cleared ROUTED bit is not a cleared SOURCE. The source is still
        // asserting until the ISR's INT_CLR, so the routed level comes straight
        // back — implicitly on a bus that aggregates every cycle, and here on
        // one that does not. Without this the ISR reads `RSR.INTERRUPT` as zero
        // for the source it was just dispatched for.
        bus.resettle_cpu_irq_levels();

        Ok(())
    }

    /// Raise a level-1 general exception (kernel vector).
    ///
    /// Implements Xtensa LX ISA RM §5.5 "General Exception" for ESP32-S3 LX7:
    ///   1. EPC1  ← PC (pre-advance; the faulting instruction's address).
    ///   2. EXCCAUSE ← cause.
    ///   3. PS.EXCM  ← 1  (masks interrupts; PS.INTLEVEL is left unchanged).
    ///   4. PC       ← VECBASE + 0x300 (_KernelExceptionVector).
    ///
    /// Note: ESP32-S3 LX7 does NOT implement EPS1 (the assembler rejects
    /// `rsr.eps1`). For level-1 exceptions, the exception handler reads PS
    /// directly via `rsr.ps` after entry. Window OF/UF exceptions do NOT use
    /// this helper — they have dedicated vector slots and different entry rules.
    ///
    /// Returns `Err(ExceptionRaised { cause, pc: EPC1 })` so callers (and tests)
    /// know a general exception was taken while the simulator state is consistent.
    fn raise_general_exception(&mut self, cause: u8) -> SimResult<()> {
        let faulting_pc = self.pc;
        self.sr.write(EPC1, faulting_pc);
        self.sr.write(EXCCAUSE, cause as u32);
        self.ps.set_excm(true);
        let vecbase = self.sr.read(VECBASE);
        self.pc = vecbase.wrapping_add(self.profile.kernel_vector_offset);
        Err(SimulationError::ExceptionRaised {
            cause,
            pc: faulting_pc,
        })
    }

    /// Vector a general exception to the firmware's handler and CONTINUE
    /// (return Ok), mirroring `dispatch_irq`. Unlike `raise_general_exception`
    /// (which aborts the run for the no-handler/fast-boot paths), this drives
    /// the real Xtensa exception flow: save EPC1/EXCCAUSE, set EXCM, and jump
    /// to the User (VECBASE+0x340, PS.UM=1) or Kernel (VECBASE+0x300) exception
    /// vector. Used for MOVSP's AllocaCause (window spill) when booting real
    /// firmware that installs the handlers.
    fn vector_exception(&mut self, cause: u8) -> SimResult<()> {
        self.invalidate_fetch_cache();
        let faulting_pc = self.pc;
        self.sr.write(EPC1, faulting_pc);
        self.sr.write(EXCCAUSE, cause as u32);
        let user_mode = (self.ps.as_raw() >> 5) & 1 == 1;
        self.ps.set_excm(true);
        let vecbase = self.sr.read(VECBASE);
        let offset = if user_mode {
            self.profile.user_vector_offset
        } else {
            self.profile.kernel_vector_offset
        };
        self.pc = vecbase.wrapping_add(offset);
        Ok(())
    }

    /// Aggregate the compiler-emitted Xtensa benchmark loop
    ///
    /// ```text
    /// s32i[.n] value, base, imm
    /// addi[.n] temp, base, 0
    /// addi[.n] value, value, delta
    /// j head
    /// ```
    ///
    /// The address-copy is a rustc `black_box` artefact. This recognizes all
    /// four entry phases because the machine quantum need not be divisible by
    /// four. It is intentionally not a general trace optimizer: code must be
    /// in the generation-tagged decode cache, the store must target an
    /// ordinary Xtensa `RamPeripheral`, and every timing, observation, or
    /// interrupt feature that could distinguish the elided instructions makes
    /// it decline.
    fn try_store_spin_window(&mut self, bus: &mut dyn Bus, budget: u32) -> SimResult<u32> {
        use crate::cpu::xtensa_sr::{CCOUNT, INTENABLE, INTERRUPT, LCOUNT};

        if budget < 8
            || self.halted
            || self.waiti_parked
            || self.sr.ccompare0_armed()
            || self.sr.read(LCOUNT) != 0
            || ((self.sr.read(INTERRUPT) | bus.pending_cpu_irqs(self.core_id()))
                & self.sr.read(INTENABLE))
                != 0
            || bus.requires_cycle_accurate()
            || bus.logic_tap().is_some_and(|tap| tap.push_armed())
            || (!self.faithful_windows
                && self.call_preserve_stack.is_empty()
                && !self.task_preserve_by_tcb.is_empty())
        {
            return Ok(0);
        }

        let current_pc = self.pc;
        let decode_at = |pc: u32| -> Option<(xtensa::Instruction, u32)> {
            let entry = &self.decode_cache[(pc as usize >> 1) & DECODE_CACHE_MASK];
            (entry.generation == self.cur_decode_gen && entry.tag == pc)
                .then_some((entry.ins, entry.len))
        };

        // Xtensa instructions are byte-aligned and two to four bytes wide.
        // Search only the maximum preceding span of this four-op block, then
        // require the current PC to be exactly one of its instruction starts.
        let mut recognized = None;
        for back in 0..=12u32 {
            let Some(head_pc) = current_pc.checked_sub(back) else {
                continue;
            };
            let Some((store, store_len)) = decode_at(head_pc) else {
                continue;
            };
            let (store_reg, base_reg, store_imm) = match store {
                xtensa::Instruction::S32i { at, as_, imm } => (at, as_, imm),
                _ => continue,
            };
            let copy_pc = head_pc.wrapping_add(store_len);
            let Some((copy, copy_len)) = decode_at(copy_pc) else {
                continue;
            };
            let (copy_reg, copy_imm) = match copy {
                xtensa::Instruction::Addi { at, as_, imm8 } if as_ == base_reg => (at, imm8),
                _ => continue,
            };
            let add_pc = copy_pc.wrapping_add(copy_len);
            let Some((add, add_len)) = decode_at(add_pc) else {
                continue;
            };
            let (add_reg, addend) = match add {
                xtensa::Instruction::Addi { at, as_, imm8 } if at == as_ => (at, imm8),
                _ => continue,
            };
            // Aliasing these destinations changes the address or the value
            // sequence within an iteration. The benchmark shape has three
            // distinct registers except that the store source is the add reg.
            if add_reg == base_reg
                || copy_reg == base_reg
                || copy_reg == add_reg
                || store_reg != add_reg
            {
                continue;
            }
            let jump_pc = add_pc.wrapping_add(add_len);
            let Some((jump, _jump_len)) = decode_at(jump_pc) else {
                continue;
            };
            let displacement = match jump {
                xtensa::Instruction::J { offset } => offset,
                _ => continue,
            };
            if jump_pc.wrapping_add(displacement as u32) != head_pc {
                continue;
            }
            let prefix = if current_pc == head_pc {
                0
            } else if current_pc == copy_pc {
                3
            } else if current_pc == add_pc {
                2
            } else if current_pc == jump_pc {
                1
            } else {
                continue;
            };
            recognized = Some((
                [head_pc, copy_pc, add_pc, jump_pc],
                base_reg,
                store_imm,
                copy_reg,
                copy_imm,
                add_reg,
                addend,
                prefix,
            ));
            break;
        }
        let Some((phases, base_reg, store_imm, copy_reg, copy_imm, add_reg, addend, prefix)) =
            recognized
        else {
            return Ok(0);
        };
        if budget < prefix + 4 {
            return Ok(0);
        }

        let base = self.regs.read_logical(base_reg);
        let addr = base.wrapping_add(store_imm);
        let remaining = budget - prefix;
        let iterations = remaining / 4;
        let tail = remaining % 4;
        let prefix_adds = u32::from(prefix >= 2);
        // After the complete iterations, a partial iteration can still
        // store, copy and increment, in that order. Include it in the
        // coalesced window so a rotated batch does not enter the interpreter
        // to repeat the address check and issue a second real write.
        let stores = iterations + u32::from(tail != 0);
        let adds = prefix_adds + iterations + u32::from(tail == 3);
        let initial = self.regs.read_logical(add_reg);
        let final_store =
            initial.wrapping_add(addend.wrapping_mul((prefix_adds + stores - 1) as i32) as u32);
        // One real write preserves routing and the final backing value; the
        // bus accounts for the otherwise elided plain-memory accesses. A
        // refusal has written nothing.
        if !bus.commit_plain_memory_store_spin(addr, final_store, u64::from(stores - 1))? {
            return Ok(0);
        }
        self.regs.write_logical(
            add_reg,
            initial.wrapping_add(addend.wrapping_mul(adds as i32) as u32),
        );
        self.regs
            .write_logical(copy_reg, base.wrapping_add(copy_imm as u32));
        self.pc = phases[tail as usize];
        self.branched = false;
        let ccount = self.sr.read(CCOUNT);
        self.sr.write(CCOUNT, ccount.wrapping_add(budget));
        self.bus_irq_memo = None;
        Ok(budget)
    }
}

impl Default for XtensaLx7 {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu for XtensaLx7 {
    fn swap_world_session(&mut self) {
        if let Some(session) = self.world_session.as_mut() {
            session.swap();
        }
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn reset(&mut self, _bus: &mut dyn Bus) -> SimResult<()> {
        let was_halted = self.halted;
        self.regs = ArFile::new();
        self.call_preserve_stack.clear();
        self.irq_window_stack.clear();
        self.task_preserve_by_tcb.clear();
        self.defer_irq_until_retw = false;
        // HW-verified: PS reset = 0x1F (EXCM=1, INTLEVEL=0xF — all ints masked).
        // Confirmed via OpenOCD `reset halt` on real S3-Zero: ps = 0x0000001f.
        self.ps = Ps::from_raw(0x1F);
        // VECBASE=0x40000000; PRID is fixed hardware per core and survives
        // reset — restore APP_CPU's 0xABAB so it keeps core_id 1.
        self.sr = if self.app_cpu {
            XtensaSrFile::new_app_cpu()
        } else {
            XtensaSrFile::new()
        };
        self.pc = 0x4000_0400;
        // Preserve halted state across reset — a CPU configured as
        // APP_CPU (halted at construction) must stay halted through the
        // Machine::load_firmware reset, otherwise it'd race PRO_CPU
        // through the firmware entry point.
        self.halted = was_halted;
        self.waiti_parked = false;
        self.edge_irq_seen = 0;
        if self.profile == XtensaCoreProfile::LX106 {
            self.sr.write(VECBASE, 0x4010_0000);
            self.ur.fill(0);
            self.poll = Default::default();
            self.poll_plan = None;
            self.bus_irq_memo = None;
        }
        Ok(())
    }

    fn halt(&mut self) {
        self.halted = true;
        self.waiti_parked = false;
    }
    fn unhalt(&mut self) {
        self.halted = false;
    }
    fn intlevel(&self) -> u8 {
        self.ps.intlevel()
    }

    fn poll_loop_anchor_ready(&self) -> bool {
        self.poll_anchor_ready()
    }

    fn poll_loop_skip_budget(&mut self, bus: &dyn Bus, limit: u64) -> Option<(u64, u64)> {
        self.poll_loop_budget(bus, limit)
    }

    fn fast_forward_poll_loop(&mut self, cycles: u64) -> Option<u64> {
        self.apply_poll_loop_skip(cycles)
    }

    fn poll_loop_defer_changed(&self, bus: &dyn Bus) -> bool {
        self.poll_defer_changed(bus)
    }

    fn poll_loop_watch(&self, out: &mut Vec<(u64, u64)>) {
        self.poll_watch(out)
    }

    fn poll_loop_catch_up(&mut self, bus: &dyn Bus, cycles: u64) -> bool {
        self.poll_catch_up(bus, cycles)
    }

    fn is_parked_idle(&self) -> bool {
        // Not halted: reset-hold still needs lockstep so PRO can release APP.
        self.waiti_parked && !self.halted
    }

    fn secondary_execution_state(&self) -> crate::SecondaryExecutionState {
        if self.halted {
            crate::SecondaryExecutionState::ResetHeld
        } else if self.waiti_parked {
            crate::SecondaryExecutionState::ParkedIdle
        } else {
            crate::SecondaryExecutionState::Active
        }
    }

    fn idle_fast_forward_budget(&self, bus: &dyn Bus) -> Option<u64> {
        // Architectural WAITI park (FreeRTOS idle / vTaskDelay sleep). Only
        // offer a budget while no wake-capable interrupt is already visible.
        if !self.waiti_parked || self.halted {
            return None;
        }
        // A masked edge still changes the latch. A falling line also has
        // to be sampled before a subsequent rising edge can be recognized.
        let mask = self.profile.edge_irq_mask;
        if mask != 0 && bus.pending_cpu_irqs(self.core_id()) & mask != self.edge_irq_seen {
            return None;
        }
        if !self.ps.excm() {
            if let Some(irq_level) = self.pending_irq_level(bus) {
                if irq_level > self.ps.intlevel() {
                    return None;
                }
            }
        }
        // step increments CCOUNT before dispatching. Leave the compare
        // cycle itself for step, including when the counter wraps.
        match self.parked_wake_deadline_cycles() {
            Some(0 | 1) => None,
            Some(n) => Some(n - 1),
            None => Some(u64::MAX),
        }
    }

    /// Cycles until CCOUNT reaches CCOMPARE0 under the per-step model in
    /// `step` (`before < ccompare0 && after >= ccompare0`, CCOUNT +1 per
    /// step). A coalesced dual-idle window clamped to this ends with the
    /// one real `step` the parked path always retires landing exactly on the
    /// edge, so timer-0 is raised at the same machine cycle a quantum-1 run
    /// raises it. Past the compare value the edge is only reachable after a
    /// CCOUNT wrap, which is what the per-step model does too.
    fn parked_wake_deadline_cycles(&self) -> Option<u64> {
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT};
        if !self.sr.ccompare0_armed() {
            return None;
        }
        let ccompare0 = self.sr.read(CCOMPARE0);
        let ccount = self.sr.read(CCOUNT);
        Some(if ccount < ccompare0 {
            u64::from(ccompare0 - ccount)
        } else {
            (u64::from(u32::MAX) - u64::from(ccount)) + u64::from(ccompare0) + 1
        })
    }

    fn fast_forward_idle_cycles(&mut self, cycles: u64) {
        // Keep CCOUNT coherent with machine total_cycles so CCOMPARE0 edges
        // still fire after an idle skip (FreeRTOS tick source on classic ESP).
        if cycles == 0 {
            return;
        }
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT};
        let before = self.sr.read(CCOUNT);
        let after = before.wrapping_add(cycles as u32);
        self.sr.write(CCOUNT, after);
        if self.sr.ccompare0_armed() {
            let ccompare0 = self.sr.read(CCOMPARE0);
            // Raise timer-0 if the skipped window crossed CCOMPARE0.
            let crossed = if after >= before {
                ccompare0 > before && ccompare0 <= after
            } else {
                // wrap
                ccompare0 > before || ccompare0 <= after
            };
            if crossed {
                self.sr.raise_interrupt_bits(1 << 6);
            }
        }
    }

    /// The default batch loop, bracketed so `step` may keep the bus's IRQ word
    /// across instructions (`bus_irq_memo`). Entry starts from an empty memo,
    /// and the exit clears it on every path -- error included -- so a later
    /// standalone `step` never sees a value from inside a batch.
    fn step_batch(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        config: &crate::SimulationConfig,
        max_count: u32,
    ) -> SimResult<u32> {
        self.bus_irq_memo = None;
        self.in_step_batch = true;
        let fast = if observers.is_empty() {
            match self.try_store_spin_window(bus, max_count) {
                Ok(retired) => retired,
                Err(error) => {
                    self.in_step_batch = false;
                    self.bus_irq_memo = None;
                    return Err(error);
                }
            }
        } else {
            0
        };
        // `step_body` is `inline(always)`: handing it to the shared loop puts the
        // whole instruction path inside the loop, so the batch pays `step`'s
        // entry/exit and the loop-to-`step` call once per batch rather than per
        // instruction (plan step 3). `Cpu::step` -- which `boundary.rs` calls
        // between peripheral ticks -- stays an ordinary out-of-line call.
        let r = if fast == max_count {
            Ok(fast)
        } else {
            crate::default_step_batch_with(
                self,
                bus,
                observers,
                config,
                max_count - fast,
                |c, b, o, _| c.step_body(b, o),
            )
            .map(|tail| fast + tail)
        };
        self.in_step_batch = false;
        self.bus_irq_memo = None;
        r
    }

    fn step(
        &mut self,
        bus: &mut dyn Bus,
        observers: &[Arc<dyn SimulationObserver>],
        _config: &crate::SimulationConfig,
    ) -> SimResult<()> {
        self.step_body(bus, observers)
    }

    fn set_pc(&mut self, val: u32) {
        // External PC override (debug GDB jump, test harness, halt-state
        // reset): conservatively drop the fetch cache so we don't read
        // stale bytes if the new PC lives outside the previously cached
        // range. The PC range check would catch that anyway on the next
        // step, but doing it here means the cached pointer never points
        // past a peripheral that was simultaneously freed.
        self.invalidate_fetch_cache();
        self.pc = val;
    }

    fn get_pc(&self) -> u32 {
        self.pc
    }

    fn set_sp(&mut self, val: u32) {
        // a1 is the stack pointer in the Xtensa windowed ABI.
        self.regs.write_logical(1, val);
    }

    fn set_exception_pending(&mut self, _exception_num: u32) {
        // Phase G implements interrupt dispatch; for Plan 1 this is a no-op.
    }

    fn raise_interrupt_bits(&mut self, mask: u32) {
        self.sr.raise_interrupt_bits(mask);
    }

    fn get_register(&self, id: u8) -> u32 {
        if id < 16 {
            self.regs.read_logical(id)
        } else {
            0
        }
    }

    fn invalidate_code_caches(&mut self) {
        self.invalidate_fetch_cache();
    }

    fn set_register(&mut self, id: u8, val: u32) {
        if id < 16 {
            self.regs.write_logical(id, val);
        }
    }

    fn snapshot(&self) -> CpuSnapshot {
        CpuSnapshot::XtensaLx7(XtensaLx7CpuSnapshot {
            registers: (0u8..16).map(|i| self.regs.read_logical(i)).collect(),
            pc: self.pc,
            ps: self.ps.as_raw(),
            window_base: self.regs.windowbase(),
            window_start: self.regs.windowstart(),
            vecbase: self.sr.read(VECBASE),
        })
    }

    fn apply_snapshot(&mut self, snapshot: &CpuSnapshot) {
        if let CpuSnapshot::XtensaLx7(s) = snapshot {
            // Memory may be wholesale-replaced underneath us by the
            // surrounding restore path — drop the fetch cache so the
            // next step re-resolves through the bus. #119 Phase 1.2.
            self.invalidate_fetch_cache();
            self.pc = s.pc;
            self.ps = Ps::from_raw(s.ps);
            self.regs.set_windowbase(s.window_base);
            self.regs.set_windowstart(s.window_start);
            for (i, &v) in s.registers.iter().enumerate().take(16) {
                self.regs.write_logical(i as u8, v);
            }
            self.sr.set_raw(VECBASE, s.vecbase);
        }
    }

    fn runtime_snapshot(&self) -> Option<(crate::runtime_snapshot::CpuKind, Vec<u8>)> {
        use crate::runtime_snapshot::XtensaLx7RuntimeSnapshot;
        let snap = XtensaLx7RuntimeSnapshot {
            pc: self.pc,
            ps_raw: self.ps.as_raw(),
            phys: self.regs.phys_slice().to_vec(),
            window_base: self.regs.windowbase(),
            window_start: self.regs.windowstart(),
            shadow: self.regs.shadow_stacks().to_vec(),
            sr: self.sr.raw_storage().to_vec(),
        };
        let bytes = bincode::serialize(&snap).expect("bincode serialize XtensaLx7RuntimeSnapshot");
        Some((crate::runtime_snapshot::CpuKind::XtensaLx7, bytes))
    }

    fn apply_runtime_snapshot(
        &mut self,
        kind: crate::runtime_snapshot::CpuKind,
        bytes: &[u8],
    ) -> SimResult<()> {
        use crate::runtime_snapshot::{CpuKind, XtensaLx7RuntimeSnapshot};
        if kind != CpuKind::XtensaLx7 {
            return Err(SimulationError::NotImplemented(format!(
                "apply_runtime_snapshot: kind {kind:?} given to XtensaLx7"
            )));
        }
        let snap: XtensaLx7RuntimeSnapshot = bincode::deserialize(bytes).map_err(|e| {
            SimulationError::NotImplemented(format!("XtensaLx7 snapshot decode: {e}"))
        })?;
        if snap.phys.len() != 64 {
            return Err(SimulationError::NotImplemented(
                "XtensaLx7 snapshot phys must be 64 entries".into(),
            ));
        }
        if snap.sr.len() != 256 {
            return Err(SimulationError::NotImplemented(
                "XtensaLx7 snapshot sr must be 256 entries".into(),
            ));
        }
        if snap.shadow.len() != 16 {
            return Err(SimulationError::NotImplemented(
                "XtensaLx7 snapshot shadow must be 16 slots".into(),
            ));
        }
        // Runtime snapshot may swap memory contents underneath us;
        // drop the fetch cache so the next step re-resolves. #119
        // Phase 1.2.
        self.invalidate_fetch_cache();
        self.pc = snap.pc;
        self.ps = Ps::from_raw(snap.ps_raw);
        // Restore order: phys + WB/WS BEFORE shadow stacks so anything that
        // peeks at logical regs during the rest of the call sees coherent
        // state. shadow_stacks::set takes a fixed-size array — collect.
        let mut phys = [0u32; 64];
        phys.copy_from_slice(&snap.phys);
        self.regs.set_phys(phys);
        self.regs.set_windowbase(snap.window_base);
        self.regs.set_windowstart(snap.window_start);
        // Convert Vec<Vec<[u32;4]>> back to [Vec<[u32;4]>; 16].
        let shadow: [Vec<[u32; 4]>; 16] = {
            let mut arr: [Vec<[u32; 4]>; 16] = Default::default();
            for (i, stack) in snap.shadow.into_iter().enumerate().take(16) {
                arr[i] = stack;
            }
            arr
        };
        self.regs.set_shadow_stacks(shadow);
        self.call_preserve_stack.clear();
        let mut sr = [0u32; 256];
        sr.copy_from_slice(&snap.sr);
        self.sr.set_raw_storage(sr);
        Ok(())
    }

    fn get_register_names(&self) -> Vec<String> {
        (0..16).map(|i| format!("a{}", i)).collect()
    }

    fn index_of_register(&self, name: &str) -> Option<u8> {
        // Xtensa AR registers are a0..a15.
        if let Some(rest) = name.strip_prefix('a') {
            let idx: u8 = rest.parse().ok()?;
            if idx < 16 {
                return Some(idx);
            }
        }
        None
    }

    #[cfg(feature = "jit")]
    fn jit_hit_count(&self) -> u64 {
        self.jit.as_ref().map(|c| c.total_hits()).unwrap_or(0)
    }
}

#[cfg(test)]
mod fp_tests {
    //! Single-precision FPU exec tests. Each test decodes the HW-oracle
    //! encoding (xtensa-esp32s3-elf-as + objdump) and runs it through
    //! `execute`, asserting against the IEEE-754 reference result.
    use super::*;
    use crate::decoder::xtensa::decode;
    use crate::{Bus, DmaRequest, SimResult, SimulationConfig};

    /// Flat-RAM bus: 64 KiB of byte-addressable memory based at 0. Enough for
    /// the lsi/ssi round-trip; all other FP ops never touch the bus.
    struct RamBus {
        mem: Vec<u8>,
        config: SimulationConfig,
    }
    impl RamBus {
        fn new() -> Self {
            Self {
                mem: vec![0u8; 0x1_0000],
                config: SimulationConfig::default(),
            }
        }
    }
    impl Bus for RamBus {
        fn read_u8(&self, addr: u64) -> SimResult<u8> {
            Ok(self.mem[addr as usize])
        }
        fn write_u8(&mut self, addr: u64, value: u8) -> SimResult<()> {
            self.mem[addr as usize] = value;
            Ok(())
        }
        fn tick_peripherals(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn execute_dma(&mut self, _requests: &[DmaRequest]) -> SimResult<()> {
            Ok(())
        }
        fn config(&self) -> &SimulationConfig {
            &self.config
        }
    }

    /// Decode `word` and execute it (3-byte wide form). Returns nothing; the
    /// caller inspects cpu state.
    fn run(cpu: &mut XtensaLx7, bus: &mut RamBus, word: u32) {
        let ins = decode(word);
        cpu.execute(ins, bus, 3).expect("exec");
    }

    /// Integer MOVF/MOVT (Boolean option). 0xc34800 is `movf a4, a8, b0`,
    /// taken verbatim from an arduino-esp32 2.0.17 image (gcc's lowering of a
    /// float-compare select), which raised IllegalInstruction before.
    #[test]
    fn integer_movf_movt_select_on_boolean_register() {
        assert_eq!(
            decode(0xc34800),
            crate::decoder::xtensa::Instruction::Movf {
                ar: 4,
                as_: 8,
                bt: 0
            }
        );
        assert_eq!(
            decode(0xd34800),
            crate::decoder::xtensa::Instruction::Movt {
                ar: 4,
                as_: 8,
                bt: 0
            }
        );
        let mut bus = RamBus::new();
        for (word, b0, moves) in [
            (0xc34800u32, 0u32, true), // movf, b0 clear -> move
            (0xc34800, 1, false),      // movf, b0 set   -> keep
            (0xd34800, 1, true),       // movt, b0 set   -> move
            (0xd34800, 0, false),      // movt, b0 clear -> keep
        ] {
            let mut cpu = XtensaLx7::new();
            cpu.br = b0 as u16;
            cpu.regs.write_logical(4, 1);
            cpu.regs.write_logical(8, 0xdead_beef);
            let pc = cpu.pc;
            run(&mut cpu, &mut bus, word);
            let want = if moves { 0xdead_beef } else { 1 };
            assert_eq!(cpu.regs.read_logical(4), want, "word {word:#x} b0={b0}");
            assert_eq!(cpu.pc, pc.wrapping_add(3));
        }
    }

    #[test]
    fn idle_waiti_dispatch_matches_stepping_across_wrap() {
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT, INTENABLE};
        use crate::DebugControl;
        let run = |fast| {
            let mut cpu = XtensaLx7::new();
            cpu.ps = Ps::from_raw(0);
            cpu.waiti_parked = true;
            cpu.sr.write(CCOUNT, u32::MAX - 2);
            cpu.sr.write(CCOMPARE0, 3);
            cpu.sr.write(INTENABLE, 1 << 6);
            let mut m = crate::Machine::new(cpu, crate::bus::SystemBus::empty());
            m.config.idle_fast_forward_enabled = fast;
            m.run(Some(6)).unwrap();
            assert!(!m.cpu.waiti_parked);
            assert_eq!(m.cpu.sr.read(CCOUNT), 3);
            if fast && crate::cycle_clock::event_scheduler_enabled() {
                assert_eq!(m.idle_fast_forward_cycles_skipped, 5);
            }
            (m.cpu.pc, m.cpu.ps.as_raw(), m.cpu.sr.read(EPC1))
        };
        assert_eq!(run(true), run(false));
    }

    #[test]
    fn idle_waiti_stops_before_compare_dispatch() {
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT};
        let mut cpu = XtensaLx7::new();
        cpu.waiti_parked = true;
        cpu.sr.write(CCOUNT, 10);
        cpu.sr.write(CCOMPARE0, 15);
        let bus = crate::bus::SystemBus::empty();
        assert_eq!(cpu.idle_fast_forward_budget(&bus), Some(4));
        cpu.fast_forward_idle_cycles(4);
        assert_eq!(cpu.idle_fast_forward_budget(&bus), None);
    }

    #[test]
    fn ccompare0_crossing_survives_a_raw_restore() {
        use crate::cpu::xtensa_sr::{CCOMPARE0, CCOUNT, INTERRUPT};

        let mut cpu = XtensaLx7::new();
        cpu.sr.write(CCOUNT, 10);
        cpu.sr.write(CCOMPARE0, 12);

        // The idle skip uses the same crossing test as one step, without a fetch.
        cpu.fast_forward_idle_cycles(1);
        assert_eq!(
            cpu.sr.read(INTERRUPT) & (1 << 6),
            0,
            "10 -> 11 does not cross 12"
        );
        cpu.fast_forward_idle_cycles(1);
        assert_ne!(cpu.sr.read(INTERRUPT) & (1 << 6), 0, "11 -> 12 crosses");

        cpu.sr.write(CCOMPARE0, 0);
        assert_eq!(
            cpu.sr.read(INTERRUPT) & (1 << 6),
            0,
            "writing 0 acknowledges timer-0"
        );
        cpu.fast_forward_idle_cycles(8);
        assert_eq!(
            cpu.sr.read(INTERRUPT) & (1 << 6),
            0,
            "a disarmed timer does not fire"
        );

        let mut bank = *cpu.sr.raw_storage();
        let now = cpu.sr.read(CCOUNT);
        bank[CCOMPARE0 as usize] = now.wrapping_add(1);
        cpu.sr.set_raw_storage(bank);
        cpu.fast_forward_idle_cycles(1);
        assert_ne!(
            cpu.sr.read(INTERRUPT) & (1 << 6),
            0,
            "a restored compare value still crosses"
        );
    }

    /// The FP divide/sqrt assists decode from their xtensa-esp32s3-elf-as
    /// encodings (esp-14.2.0); `div0.s f3, f2` is the ROM `__divsf3` word
    /// at 0x4005612d that used to decode as Unknown.
    #[test]
    fn decodes_divide_sqrt_assists() {
        use crate::decoder::xtensa::{FpAssist as A, Instruction as I};
        let assist = |fr, fs, op| I::FpAssist { fr, fs, op };
        let cases = [
            (0xfa3270, assist(3, 2, A::Div0)),
            (0xfa5680, assist(5, 6, A::Recip0)),
            (0xfa7890, assist(7, 8, A::Sqrt0)),
            (0xfa9aa0, assist(9, 10, A::Rsqrt0)),
            (0xfabcb0, assist(11, 12, A::Nexp01)),
            (0xfadec0, assist(13, 14, A::Mksadj)),
            (0xfaf1d0, assist(15, 1, A::Mkdadj)),
            (0xfa23e0, assist(2, 3, A::Addexp)),
            (0xfa45f0, assist(4, 5, A::Addexpm)),
            (0xfa3130, I::ConstS { fr: 3, imm: 1 }),
            (0xfa4330, I::ConstS { fr: 4, imm: 3 }),
            (
                0x6a1230,
                I::MaddnS {
                    fr: 1,
                    fs: 2,
                    ft: 3,
                },
            ),
            (
                0x7a4560,
                I::DivnS {
                    fr: 4,
                    fs: 5,
                    ft: 6,
                },
            ),
        ];
        for (w, want) in cases {
            assert_eq!(decode(w), want, "{w:#08x}");
        }
        // Neighbours keep their meaning; op2=0xF t=2 stays unknown.
        assert_eq!(decode(0xfa3260), I::NegS { fr: 3, fs: 2 });
        assert!(matches!(decode(0xfa3220), I::Unknown(_)));
    }

    /// Execute the ESP32-S3 ROM `__divsf3` body (0x40056127 `wfr` ..
    /// 0x40056178 `rfr`) straight from the vendored ROM image: every
    /// representative quotient is the IEEE-754 single-precision result.
    #[test]
    fn rom_divsf3_body_gives_ieee_quotients() {
        let rom = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/roms/esp32s3/esp32s3_rom.bin"
        ))
        .expect("vendored ESP32-S3 ROM");
        let body = &rom[0x5_6127..0x5_617b];
        let divide = |a: f32, b: f32| {
            let mut cpu = XtensaLx7::new();
            let mut bus = RamBus::new();
            cpu.regs.write_logical(2, a.to_bits());
            cpu.regs.write_logical(3, b.to_bits());
            for w in body.chunks(3) {
                run(
                    &mut cpu,
                    &mut bus,
                    u32::from_le_bytes([w[0], w[1], w[2], 0]),
                );
            }
            f32::from_bits(cpu.regs.read_logical(2))
        };
        let cases: [(f32, f32); 18] = [
            (1.0, 3.0),
            (2.0, 3.0),
            (180.0, 20_000.0),
            (50.0, 1_000_000.0),
            (-7.0, 2.0),
            (1.0, 1.999_999_9),
            (0.0, 5.0),
            (-0.0, 5.0),
            (5.0, -0.0),
            (1.0e38, 1.0e-3),
            (1.0e-38, 1.0e3),
            (f32::MIN_POSITIVE, 3.0),
            (f32::MAX, 2.0),
            (3.0, f32::INFINITY),
            (f32::NEG_INFINITY, 2.0),
            (0.0, 0.0),
            (f32::INFINITY, f32::INFINITY),
            (f32::NAN, 1.0),
        ];
        for (a, b) in cases {
            let (got, want) = (divide(a, b), a / b);
            assert!(
                got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()),
                "{a:e} / {b:e} = {got:e}, want {want:e}"
            );
        }
    }

    #[test]
    fn add_sub_mul_madd() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.fset(4, 1.5);
        cpu.fset(5, 2.25);
        // add.s f3, f4, f5 → 0x0a3450
        run(&mut cpu, &mut bus, 0x0a3450);
        assert_eq!(cpu.fget(3), 3.75);
        // sub.s f3, f4, f5 → 0x1a3450
        run(&mut cpu, &mut bus, 0x1a3450);
        assert_eq!(cpu.fget(3), -0.75);
        // mul.s f3, f4, f5 → 0x2a3450
        run(&mut cpu, &mut bus, 0x2a3450);
        assert_eq!(cpu.fget(3), 3.375);
        // madd.s f3, f4, f5 → 0x4a3450 : f3 = f3 + f4*f5 = 3.375 + 3.375
        run(&mut cpu, &mut bus, 0x4a3450);
        assert_eq!(cpu.fget(3), 6.75);
        // msub.s f3, f4, f5 → 0x5a3450 : f3 = f3 - f4*f5 = 6.75 - 3.375
        run(&mut cpu, &mut bus, 0x5a3450);
        assert_eq!(cpu.fget(3), 3.375);
    }

    #[test]
    fn float_trunc_roundtrip() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.regs.write_logical(4, (-7i32) as u32);
        // float.s f3, a4, 0 → 0xca3400 : f3 = (f32)(-7)
        run(&mut cpu, &mut bus, 0xca3400);
        assert_eq!(cpu.fget(3), -7.0);
        // trunc.s a3, f3, 0 → 0x9a3300 (ar=3, fs=3, imm=0): a3 = (i32)trunc(-7.0)
        run(&mut cpu, &mut bus, 0x9a3300);
        assert_eq!(cpu.regs.read_logical(3) as i32, -7);

        // float.s with scale: a4=10, imm=1 → 10/2 = 5.0
        cpu.regs.write_logical(4, 10);
        run(&mut cpu, &mut bus, 0xca3410); // float.s f3, a4, 1
        assert_eq!(cpu.fget(3), 5.0);
        // ufloat.s f3, a4, 0 with a4 = 0xFFFF_FFFF → 4294967295.0
        cpu.regs.write_logical(4, 0xFFFF_FFFF);
        run(&mut cpu, &mut bus, 0xda3400); // ufloat.s f3, a4, 0
        assert_eq!(cpu.fget(3), 4294967295.0);
    }

    #[test]
    fn abs_neg_mov() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.fset(4, -3.5);
        // abs.s f3, f4 → 0xfa3410
        run(&mut cpu, &mut bus, 0xfa3410);
        assert_eq!(cpu.fget(3), 3.5);
        // neg.s f3, f4 → 0xfa3460
        run(&mut cpu, &mut bus, 0xfa3460);
        assert_eq!(cpu.fget(3), 3.5);
        // mov.s f5, f4 → 0xfa5400 (fr=5, fs=4)
        run(&mut cpu, &mut bus, 0xfa5400);
        assert_eq!(cpu.fget(5), -3.5);
        // -0.0 sign survives neg.s / abs.s as raw bit ops.
        cpu.fset(4, 0.0);
        run(&mut cpu, &mut bus, 0xfa3460); // neg.s f3, f4 → -0.0
        assert_eq!(cpu.fp[3], 0x8000_0000);
    }

    #[test]
    fn rfr_wfr_roundtrip() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.regs.write_logical(4, 0x4048_F5C3); // bits of 3.14
                                                // wfr f3, a4 → 0xfa3450
        run(&mut cpu, &mut bus, 0xfa3450);
        assert_eq!(cpu.fp[3], 0x4048_F5C3);
        // rfr a5, f3 → 0xfa5340 (ar=5, fs=3)
        run(&mut cpu, &mut bus, 0xfa5340);
        assert_eq!(cpu.regs.read_logical(5), 0x4048_F5C3);
    }

    #[test]
    fn compare_and_conditional_move() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.fset(4, 1.0);
        cpu.fset(5, 2.0);
        // olt.s b0, f4, f5 → 0x4b0450 : 1.0 < 2.0 → b0 = 1
        run(&mut cpu, &mut bus, 0x4b0450);
        assert_eq!(cpu.br & 1, 1);
        // oeq.s b0, f4, f5 → 0x2b0450 : 1.0 == 2.0 → b0 = 0
        run(&mut cpu, &mut bus, 0x2b0450);
        assert_eq!(cpu.br & 1, 0);
        // un.s b0, f4, f5 → 0x1b0450 : neither NaN → 0
        run(&mut cpu, &mut bus, 0x1b0450);
        assert_eq!(cpu.br & 1, 0);
        // NaN makes un.s true.
        cpu.fset(5, f32::NAN);
        run(&mut cpu, &mut bus, 0x1b0450);
        assert_eq!(cpu.br & 1, 1);

        // Integer-predicate FP move: moveqz.s f3, f4, a5.
        cpu.fset(4, 9.0);
        cpu.fset(3, 0.0);
        cpu.regs.write_logical(5, 0);
        // moveqz.s f3, f4, a5 → 0x8b3450 : a5==0 → f3 = f4
        run(&mut cpu, &mut bus, 0x8b3450);
        assert_eq!(cpu.fget(3), 9.0);
        // Now a5 != 0: moveqz must NOT copy.
        cpu.fset(4, 1.0);
        cpu.regs.write_logical(5, 1);
        run(&mut cpu, &mut bus, 0x8b3450);
        assert_eq!(cpu.fget(3), 9.0);
    }

    #[test]
    fn lsi_ssi_roundtrip() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.regs.write_logical(1, 0x100); // base address
        cpu.fset(2, 12.5);
        // ssi f2, a1, 160 → 0x284123 : mem32[0x100 + 160] = f2
        run(&mut cpu, &mut bus, 0x284123);
        assert_eq!(bus.read_u32(0x100 + 160).unwrap(), 12.5f32.to_bits());
        // lsi f5, a1, 160 → 0x280153 (ft=5) : f5 = mem32[0x100 + 160]
        run(&mut cpu, &mut bus, 0x280153);
        assert_eq!(cpu.fget(5), 12.5);
    }

    #[test]
    fn lsiu_updates_base() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.regs.write_logical(1, 0x100);
        cpu.fset(2, -1.0);
        // ssip f2, a1, 4 → 0x01c123 (imm8=1<<2=4, r=0xC, s=1, t=2, op0=3):
        // EA = a1 + 4 = 0x104; store there, then write EA back into a1.
        run(&mut cpu, &mut bus, 0x01c123);
        assert_eq!(bus.read_u32(0x104).unwrap(), (-1.0f32).to_bits());
        assert_eq!(cpu.regs.read_logical(1), 0x104);
    }

    #[test]
    fn lsx_indexed() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        cpu.regs.write_logical(1, 0x200); // base
        cpu.regs.write_logical(3, 0x10); // index
        cpu.fset(2, 42.0);
        // ssx f2, a1, a3 → 0x482130 : mem32[0x200+0x10] = f2
        run(&mut cpu, &mut bus, 0x482130);
        assert_eq!(bus.read_u32(0x210).unwrap(), 42.0f32.to_bits());
        // lsx f4, a1, a3 → 0x084130 (fr=4) : f4 = mem32[0x210]
        run(&mut cpu, &mut bus, 0x084130);
        assert_eq!(cpu.fget(4), 42.0);
    }
}

#[cfg(test)]
mod window_tests {
    //! Windowed CALL8/RETW must preserve the caller's a0..a7 across the
    //! callee (shadow-spill path). Regression for the ESP32 dual-core boot
    //! fault where `esp_intr_alloc_intrstatus_bind` lost a5 across
    //! `heap_caps_malloc` and then dereferenced a flash string as a pointer.
    use super::*;
    use crate::decoder::xtensa::Instruction::{Call8, Entry, Retw};
    use crate::{Bus, DmaRequest, SimResult, SimulationConfig};

    struct RamBus {
        mem: Vec<u8>,
        config: SimulationConfig,
    }
    impl RamBus {
        fn new() -> Self {
            Self {
                mem: vec![0u8; 0x1_0000],
                config: SimulationConfig::default(),
            }
        }
    }
    impl Bus for RamBus {
        fn read_u8(&self, addr: u64) -> SimResult<u8> {
            Ok(self.mem.get(addr as usize).copied().unwrap_or(0))
        }
        fn write_u8(&mut self, addr: u64, value: u8) -> SimResult<()> {
            if let Some(s) = self.mem.get_mut(addr as usize) {
                *s = value;
            }
            Ok(())
        }
        fn tick_peripherals(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn execute_dma(&mut self, _requests: &[DmaRequest]) -> SimResult<()> {
            Ok(())
        }
        fn config(&self) -> &SimulationConfig {
            &self.config
        }
    }

    fn exec(cpu: &mut XtensaLx7, bus: &mut RamBus, ins: crate::decoder::xtensa::Instruction) {
        cpu.execute(ins, bus, 3).expect("exec");
    }

    #[test]
    fn call8_retw_preserves_caller_a4_through_a7() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        // WOE=1 so windowed ops are meaningful (shadow path still used).
        let mut ps = cpu.ps.as_raw();
        ps |= 1 << 18;
        cpu.ps = Ps::from_raw(ps);

        cpu.regs.write_logical(1, 0x2000);
        cpu.regs.write_logical(4, 0xA4A4_A4A4);
        cpu.regs.write_logical(5, 0x0000_0000); // statusreg=0 pattern from bind
        cpu.regs.write_logical(6, 0xA6A6_A6A6);
        cpu.regs.write_logical(7, 0xA7A7_A7A7);
        cpu.pc = 0x1000;

        exec(&mut cpu, &mut bus, Call8 { offset: 0x40 });
        exec(&mut cpu, &mut bus, Entry { as_: 1, imm: 4 }); // 32-byte frame
                                                            // Callee trashes a1..a7 but MUST leave a0 (return addr + call-type bits) alone.
        for i in 1..8u8 {
            cpu.regs.write_logical(i, 0x1111_0000 | i as u32);
        }
        cpu.regs.write_logical(2, 0x3FFB_C8FC); // return value → caller's a10
        exec(&mut cpu, &mut bus, Retw);

        assert_eq!(
            cpu.regs.read_logical(4),
            0xA4A4_A4A4,
            "a4 must survive CALL8/RETW"
        );
        assert_eq!(
            cpu.regs.read_logical(5),
            0x0000_0000,
            "a5 must survive CALL8/RETW (bind statusreg)"
        );
        assert_eq!(cpu.regs.read_logical(6), 0xA6A6_A6A6, "a6 must survive");
        assert_eq!(cpu.regs.read_logical(7), 0xA7A7_A7A7, "a7 must survive");
        assert_eq!(
            cpu.regs.read_logical(10),
            0x3FFB_C8FC,
            "return value in a10"
        );
    }

    #[test]
    fn nested_call8_preserves_outer_a5() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        let mut ps = cpu.ps.as_raw();
        ps |= 1 << 18;
        cpu.ps = Ps::from_raw(ps);

        cpu.regs.write_logical(1, 0x3000);
        cpu.regs.write_logical(5, 0x0000_0000);
        cpu.pc = 0x2000;

        // Outer CALL8
        exec(&mut cpu, &mut bus, Call8 { offset: 0x40 });
        exec(&mut cpu, &mut bus, Entry { as_: 1, imm: 8 }); // 64-byte
                                                            // Inner CALL8 (like malloc → deeper)
        exec(&mut cpu, &mut bus, Call8 { offset: 0x40 });
        exec(&mut cpu, &mut bus, Entry { as_: 1, imm: 4 });
        for i in 1..8u8 {
            cpu.regs.write_logical(i, 0x2222_0000 | i as u32);
        }
        cpu.regs.write_logical(2, 0xAAAA);
        exec(&mut cpu, &mut bus, Retw); // back to outer callee
                                        // Outer callee also clobbers (keep a0)
        for i in 1..8u8 {
            cpu.regs.write_logical(i, 0x3333_0000 | i as u32);
        }
        cpu.regs.write_logical(2, 0xBBBB);
        exec(&mut cpu, &mut bus, Retw); // back to original

        assert_eq!(
            cpu.regs.read_logical(5),
            0x0000_0000,
            "outer a5 must survive nested CALL8"
        );
        assert_eq!(cpu.regs.read_logical(10), 0xBBBB);
    }

    /// Deep CALL8 chain that wraps the 16-slot window file — this is what
    /// `heap_caps_malloc` does in practice and is where a5 was observed
    /// corrupted on the ESP32 Arduino boot path.
    #[test]
    fn deep_call8_wrap_preserves_outer_a5() {
        let mut cpu = XtensaLx7::new();
        let mut bus = RamBus::new();
        let mut ps = cpu.ps.as_raw();
        ps |= 1 << 18;
        cpu.ps = Ps::from_raw(ps);

        cpu.regs.write_logical(1, 0x7000);
        cpu.regs.write_logical(4, 0xA4A4_A4A4);
        cpu.regs.write_logical(5, 0x0000_0000);
        cpu.regs.write_logical(6, 0xA6A6_A6A6);
        cpu.regs.write_logical(7, 0xA7A7_A7A7);
        cpu.pc = 0x4000;

        const DEPTH: usize = 12; // 12 * CALLINC2 = 24 > 16 → wraps
        for _ in 0..DEPTH {
            exec(&mut cpu, &mut bus, Call8 { offset: 0x20 });
            exec(&mut cpu, &mut bus, Entry { as_: 1, imm: 4 });
            for i in 1..8u8 {
                let v = cpu.regs.read_logical(i).wrapping_add(1);
                cpu.regs.write_logical(i, v);
            }
        }
        for d in (0..DEPTH).rev() {
            cpu.regs.write_logical(2, 0x1000 + d as u32);
            exec(&mut cpu, &mut bus, Retw);
        }

        assert_eq!(cpu.regs.read_logical(4), 0xA4A4_A4A4, "a4 after deep wrap");
        assert_eq!(
            cpu.regs.read_logical(5),
            0x0000_0000,
            "a5 after deep wrap (statusreg=0)"
        );
        assert_eq!(cpu.regs.read_logical(6), 0xA6A6_A6A6, "a6 after deep wrap");
        assert_eq!(cpu.regs.read_logical(7), 0xA7A7_A7A7, "a7 after deep wrap");
    }
}

#[cfg(test)]
mod store_spin_tests {
    use super::*;
    use crate::cpu::xtensa_sr::CCOUNT;
    use crate::system::xtensa::configure_xtensa_esp32;
    use crate::{Bus, Cpu};

    const CODE: u32 = 0x4008_1000;
    const DATA: u32 = 0x3ffb_1000;
    // rustc fixture body: S32I.N a8,0(a1); ADDI a9,a1,0;
    // ADDI.N a8,a8,1; J back to the store.
    const LOOP: [u8; 10] = [0x89, 0x01, 0x92, 0xc1, 0x00, 0x1b, 0x88, 0x46, 0xfd, 0xff];

    fn fixture() -> (XtensaLx7, crate::bus::SystemBus) {
        let mut bus = crate::bus::SystemBus::new();
        let mut cpu = configure_xtensa_esp32(&mut bus);
        for (i, byte) in LOOP.into_iter().enumerate() {
            bus.write_u8(u64::from(CODE) + i as u64, byte).unwrap();
        }
        cpu.pc = CODE;
        cpu.regs.write_logical(1, DATA);
        cpu.regs.write_logical(8, 7);
        let config = crate::SimulationConfig::default();
        for _ in 0..4 {
            cpu.step(&mut bus, &[], &config).unwrap();
        }
        assert_eq!(cpu.pc, CODE);
        cpu.regs.write_logical(8, 7);
        cpu.sr.write(CCOUNT, 0);
        bus.write_u32(u64::from(DATA), 0).unwrap();
        bus.take_access_counts();
        (cpu, bus)
    }

    #[test]
    fn store_spin_matches_interpreter_from_every_phase() {
        let config = crate::SimulationConfig::default();
        for phase in 0..4 {
            for budget in [8, 9, 10, 11, 31, 64, 511, 1024] {
                let (mut fast, mut fast_bus) = fixture();
                let (mut reference, mut reference_bus) = fixture();
                for _ in 0..phase {
                    fast.step(&mut fast_bus, &[], &config).unwrap();
                    reference.step(&mut reference_bus, &[], &config).unwrap();
                }
                fast_bus.take_access_counts();
                reference_bus.take_access_counts();
                let retired = fast.try_store_spin_window(&mut fast_bus, budget).unwrap();
                assert_eq!(retired, budget, "phase={phase} budget={budget}");
                for _ in 0..budget {
                    reference.step(&mut reference_bus, &[], &config).unwrap();
                }
                assert_eq!(
                    format!("{:?}", fast.snapshot()),
                    format!("{:?}", reference.snapshot()),
                    "phase={phase} budget={budget}"
                );
                assert_eq!(
                    fast_bus.read_u32(u64::from(DATA)).unwrap(),
                    reference_bus.read_u32(u64::from(DATA)).unwrap(),
                    "phase={phase} budget={budget}"
                );
                assert_eq!(fast_bus.access_counts(), reference_bus.access_counts());
                assert_eq!(fast.sr.read(CCOUNT), reference.sr.read(CCOUNT));
            }
        }
    }

    #[test]
    fn store_spin_refuses_non_ram_and_changing_base() {
        let (mut cpu, mut bus) = fixture();
        cpu.regs.write_logical(1, 0x6000_0000);
        assert_eq!(cpu.try_store_spin_window(&mut bus, 64).unwrap(), 0);

        // Make the increment modify the address base rather than the value.
        bus.write_u16(u64::from(CODE + 5), 0x111b).unwrap(); // ADDI.N a1,a1,1
        cpu.invalidate_fetch_cache();
        cpu.regs.write_logical(1, DATA);
        cpu.pc = CODE;
        let config = crate::SimulationConfig::default();
        for _ in 0..4 {
            cpu.step(&mut bus, &[], &config).unwrap();
        }
        assert_eq!(cpu.try_store_spin_window(&mut bus, 64).unwrap(), 0);

        // The data target really is plain memory (a RamPeripheral), not an MMIO
        // look-alike. Asked through the capability, not a downcast.
        assert!(bus.peripherals.iter().any(|p| p.dev.is_plain_memory()));
    }
}
