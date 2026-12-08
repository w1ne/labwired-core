//! Fidelity monitor — surfaces simulator-coverage gaps early.
//!
//! When the model hits something it does not implement, the historical failure
//! mode was *silent*: an undecoded instruction was skipped (registers left
//! stale) and an unmapped MMIO access returned a swallowed error. Both look
//! like the firmware "just running", but the behaviour is wrong. The
//! UADD8/SEL incident is the canonical example — newlib's optimised `strlen`
//! used two SIMD instructions the decoder ignored, so every C-string length
//! came out garbage, and it took a deep debugging session to notice.
//!
//! This module records those gaps into a per-thread log so they can be:
//!   * printed as a ranked summary after a run (`report()` / `Display`),
//!   * asserted empty by a regression test (a known-good firmware must hit
//!     zero gaps), and
//!   * turned into a hard failure at the first gap via the
//!     `LABWIRED_STRICT_FIDELITY` env var (panics with opcode/address + PC).
//!
//! The log is thread-local: each test thread / world run accumulates its own,
//! which is the correct isolation for `cargo test`'s multi-threaded harness.
//! Recording only happens on the (rare) gap paths, so there is no cost on the
//! hot mapped-access / decoded-instruction paths.

use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// A FLAT, serialisable view of a single coverage gap, shaped for a consumer
/// list (the CLI's `result.json` → builder `/run` → MCP `unmodeled_access[]`).
///
/// This is the additive, wire-facing projection of [`FidelityReport`]. The
/// in-memory report keys gaps by opcode/address in `BTreeMap`s for dedup/ranking;
/// this struct unrolls each entry into one record with hex-formatted fields so a
/// downstream consumer can render "the model did not model X at PC Y, N times"
/// without knowing the internal keying.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FidelityGap {
    /// `"unmapped_mmio"` or `"undecoded_instruction"`.
    pub kind: String,
    /// Hex address of the unmapped MMIO access (e.g. `"0x40020000"`).
    /// `Some` for `unmapped_mmio`, `None` for undecoded instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Hex packed opcode of the undecoded instruction (e.g. `"0xfa80f040"`).
    /// `Some` for `undecoded_instruction`, `None` for MMIO.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opcode: Option<String>,
    /// Hex PC at the first occurrence (e.g. `"0x08000abc"`; `"0x0"` when the
    /// site has no PC, as with a bus access).
    pub first_pc: String,
    /// Number of times this exact gap was hit.
    pub count: u64,
    /// Human-readable classification (mnemonic guess / access kind).
    pub detail: String,
}

/// One distinct coverage gap and how often it was hit.
#[derive(Clone, Debug)]
pub struct Gap {
    /// Number of times this exact gap was hit.
    pub count: u64,
    /// PC at the first occurrence (0 when the site has no PC, e.g. a bus access).
    pub first_pc: u32,
    /// Human-readable classification (mnemonic guess / access kind).
    pub detail: String,
}

/// Everything the model failed to model on the current thread.
#[derive(Clone, Debug, Default)]
pub struct FidelityReport {
    /// Undecoded / unhandled instructions, keyed by packed opcode
    /// (16-bit: the halfword; 32-bit: `(h1 << 16) | h2`).
    pub undecoded_instructions: BTreeMap<u64, Gap>,
    /// Accesses to addresses no peripheral or memory region claims,
    /// keyed by address.
    pub unmapped_mmio: BTreeMap<u64, Gap>,
    /// Modelling APPROXIMATIONS this run relied on, keyed by kind.
    ///
    /// Not the same thing as the two maps above and deliberately not counted by
    /// [`Self::is_empty`] / [`Self::total_hits`]. Those two say "the model hit
    /// something it does not model" and a run that hits one is a run with a
    /// hole in it — `world_station_services` asserts `is_empty()` on a real
    /// firmware run for exactly that reason. An approximation is different: the
    /// engine DID model the thing, by a stated simplification, and the honest
    /// move is to name the simplification rather than to fail the run or to stay
    /// silent. Each entry is recorded once per run (`count` stays 1), so this
    /// is a note, not a counter.
    ///
    /// Surfaces through [`Self::to_gaps`] in the SAME record shape as the other
    /// two — a new `kind` string, `address: Some("0x0")`, no opcode — so the
    /// existing serializers (`builder run.ts`, the wasm `fidelity_gaps`, the
    /// CLI's `result.json`) carry it with no schema change.
    pub approximations: BTreeMap<String, Gap>,
}

impl FidelityReport {
    /// True when the model hit no coverage GAPS at all.
    ///
    /// Deliberately blind to [`Self::approximations`]: a stated approximation is
    /// not a hole in the model, and a gate that asserts `is_empty()` on a real
    /// firmware run must not start failing because the engine got more honest
    /// about a clock it already derived.
    pub fn is_empty(&self) -> bool {
        self.undecoded_instructions.is_empty() && self.unmapped_mmio.is_empty()
    }

    /// Total gap hits across both categories.
    pub fn total_hits(&self) -> u64 {
        self.undecoded_instructions
            .values()
            .map(|g| g.count)
            .sum::<u64>()
            + self.unmapped_mmio.values().map(|g| g.count).sum::<u64>()
    }

    /// Flatten the report into a serialisable list of [`FidelityGap`]s: every
    /// unmapped-MMIO entry (address set, opcode absent) followed by every
    /// undecoded-instruction entry (opcode set, address absent). This is the
    /// shape the CLI emits in `result.json` and the builder/MCP surface as
    /// structured unmodeled-access faults.
    pub fn to_gaps(&self) -> Vec<FidelityGap> {
        let mut gaps = Vec::with_capacity(
            self.unmapped_mmio.len()
                + self.undecoded_instructions.len()
                + self.approximations.len(),
        );
        for (addr, g) in &self.unmapped_mmio {
            gaps.push(FidelityGap {
                kind: "unmapped_mmio".to_string(),
                address: Some(format!("{addr:#x}")),
                opcode: None,
                first_pc: format!("{:#x}", g.first_pc),
                count: g.count,
                detail: g.detail.clone(),
            });
        }
        for (opcode, g) in &self.undecoded_instructions {
            gaps.push(FidelityGap {
                kind: "undecoded_instruction".to_string(),
                address: None,
                opcode: Some(format!("{opcode:#x}")),
                first_pc: format!("{:#x}", g.first_pc),
                count: g.count,
                detail: g.detail.clone(),
            });
        }
        // Approximations last, in the same record shape: `kind` names the
        // approximation, `address` is the shape-mandated `"0x0"` (there is no
        // address — this is not an access), `detail` is the human note.
        for (kind, g) in &self.approximations {
            gaps.push(FidelityGap {
                kind: kind.clone(),
                address: Some("0x0".to_string()),
                opcode: None,
                first_pc: format!("{:#x}", g.first_pc),
                count: g.count,
                detail: g.detail.clone(),
            });
        }
        gaps
    }
}

impl FidelityReport {
    fn fmt_approximations(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.approximations.is_empty() {
            return Ok(());
        }
        writeln!(f, "  approximations:")?;
        for (kind, g) in &self.approximations {
            writeln!(f, "    {kind}: {}", g.detail)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for FidelityReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_empty() {
            writeln!(
                f,
                "fidelity: clean (no undecoded instructions or unmapped MMIO)"
            )?;
            return self.fmt_approximations(f);
        }
        writeln!(
            f,
            "fidelity: {} gap kind(s), {} total hit(s):",
            self.undecoded_instructions.len() + self.unmapped_mmio.len(),
            self.total_hits()
        )?;
        if !self.undecoded_instructions.is_empty() {
            writeln!(f, "  undecoded instructions:")?;
            for (opcode, g) in &self.undecoded_instructions {
                writeln!(
                    f,
                    "    {:#010x} ({})  x{}  first@pc {:#010x}",
                    opcode, g.detail, g.count, g.first_pc
                )?;
            }
        }
        if !self.unmapped_mmio.is_empty() {
            writeln!(f, "  unmapped MMIO:")?;
            for (addr, g) in &self.unmapped_mmio {
                writeln!(f, "    {:#010x} ({})  x{}", addr, g.detail, g.count)?;
            }
        }
        self.fmt_approximations(f)
    }
}

thread_local! {
    static LOG: RefCell<FidelityReport> = RefCell::new(FidelityReport::default());
    /// Depth of [`unrecorded`] scopes on this thread.
    static UNRECORDED: Cell<u32> = const { Cell::new(0) };
}

/// Run `f` with unmapped-MMIO recording off on this thread.
///
/// For the loader's speculative reads only: `Machine::load_firmware` probes
/// address 0 and the flash base for a Cortex-M vector table, and falls back
/// to the ELF entry when nothing is there. Those reads are the engine
/// choosing a boot path, not the firmware touching an unmodelled address, so
/// they must not show up in `result.json` or panic strict mode. On the 2026-11
/// Renode onboarding set they were the only gap on 16 of 231 passing runs.
pub fn unrecorded<R>(f: impl FnOnce() -> R) -> R {
    // The guard ends the scope on unwind too: a panicking model under
    // `catch_unwind` must not leave recording off for the rest of the thread.
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            UNRECORDED.with(|d| d.set(d.get() - 1));
        }
    }
    UNRECORDED.with(|d| d.set(d.get() + 1));
    let _scope = Scope;
    f()
}

/// True when strict mode is on: the first gap panics instead of accumulating.
///
/// Read ONCE per process. This used to call `env::var_os` on every
/// `record_*` — and those sit on per-tick paths, so a profile of a classic
/// ESP32 run had `getenv`/`__findenv_locked` as the TOP frame in the whole
/// simulator, above the peripheral tick and the CPU interpreter: 1046 of the
/// 1290 samples inside `Esp32Uart::tick` were this lookup. `getenv` also takes
/// a process-wide read lock, so it does not even scale.
///
/// Same fix and same reason as `cortex_m::trace_insn_enabled` — see the note
/// there. The environment cannot change mid-run, so caching is
/// behaviour-preserving.
fn strict() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LABWIRED_STRICT_FIDELITY").is_some())
}

/// Record an undecoded/unhandled instruction. In strict mode this panics with
/// the opcode + PC so a CI lane fails loudly at the first gap.
pub fn record_undecoded(pc: u32, opcode: u64, detail: &str) {
    if strict() {
        panic!(
            "LABWIRED_STRICT_FIDELITY: undecoded instruction {opcode:#010x} ({detail}) at pc {pc:#010x}"
        );
    }
    LOG.with(|l| {
        l.borrow_mut()
            .undecoded_instructions
            .entry(opcode)
            .or_insert_with(|| Gap {
                count: 0,
                first_pc: pc,
                detail: detail.to_string(),
            })
            .count += 1;
    });
}

/// Record an access to an address no peripheral or memory region claims.
/// In strict mode this panics with the address.
pub fn record_unmapped(addr: u64, detail: &str) {
    if UNRECORDED.with(Cell::get) > 0 {
        return;
    }
    if strict() {
        panic!("LABWIRED_STRICT_FIDELITY: unmapped MMIO {detail} at {addr:#010x}");
    }
    LOG.with(|l| {
        l.borrow_mut()
            .unmapped_mmio
            .entry(addr)
            .or_insert_with(|| Gap {
                count: 0,
                first_pc: 0,
                detail: detail.to_string(),
            })
            .count += 1;
    });
}

/// The census `kind` for the derived device clock. Public so a consumer can
/// match on it without re-typing the string.
pub const DERIVED_DEVICE_TIME: &str = "derived_device_time";

/// Record, ONCE per run, that off-chip device time on this machine is derived
/// from the declared core clock rather than read off a modelled µs counter.
///
/// Called by [`crate::Machine`] the first time the derived clock actually
/// advances an attached device. A chip with a real absolute-µs source (the
/// ESP32 SYSTIMER) never reaches it, so the note is absent exactly where it
/// would be untrue.
///
/// Unlike `record_undecoded` / `record_unmapped` this does NOT panic under
/// `LABWIRED_STRICT_FIDELITY`: strict mode exists to fail a run at the first
/// thing the engine did not model, and this is a thing the engine DOES model,
/// by a stated approximation. Panicking here would make the strict lane
/// unusable on every Cortex-M board at once.
pub fn record_derived_device_time(cpu_hz: u64) {
    let detail = format!(
        "device time derived from cpu_hz ({cpu_hz} Hz); PLL reconfiguration is not tracked"
    );
    LOG.with(|l| {
        l.borrow_mut()
            .approximations
            .entry(DERIVED_DEVICE_TIME.to_string())
            .or_insert(Gap {
                count: 1,
                first_pc: 0,
                detail,
            });
    });
}

/// The census `kind` for a UART whose programmed baud disagrees with the
/// baud of the device attached to it.
pub const UART_BAUD_MISMATCH: &str = "uart_baud_mismatch";

/// Record, once per run (the first UART to disagree), that the MCU's programmed baud and the
/// attached device's declared baud differ by more than the tolerance a real
/// receiver has. Recorded as an approximation-class note: the run continues,
/// the device keeps its own baud, and the firmware sees what a real mismatched
/// link would show (garbage or silence at the framing level).
///
/// `mcu_baud` is derived as `cpu_hz / bit period`, which assumes the UART's
/// kernel clock equals the core clock; on a part with an APB prescaler the
/// figure is off by that ratio, and the message says so.
pub fn record_uart_baud_mismatch(uart: &str, device_id: &str, mcu_baud: u32, device_baud: u32) {
    let detail = format!(
        "{uart}: firmware programmed about {mcu_baud} baud but device '{device_id}' runs at          {device_baud} baud (MCU baud derived as core clock / divisor, assuming the UART          kernel clock equals the core clock)"
    );
    LOG.with(|l| {
        l.borrow_mut()
            .approximations
            .entry(UART_BAUD_MISMATCH.to_string())
            .or_insert(Gap {
                count: 1,
                first_pc: 0,
                detail,
            });
    });
}

/// The census `kind` for two drivers enabled on one RS-485 bus.
pub const RS485_CONTENTION: &str = "rs485_contention";

/// Record that a byte was lost on an RS-485 bus because two drivers were
/// enabled at once: a slave answering while the master's DE was still high, or
/// two slaves answering together. Counted per run; the first detail is kept.
pub fn record_rs485_contention(uart: &str, transceiver: &str, why: &str) {
    let detail =
        format!("{uart} via '{transceiver}': {why}; the colliding bytes were not delivered");
    LOG.with(|l| {
        l.borrow_mut()
            .approximations
            .entry(RS485_CONTENTION.to_string())
            .and_modify(|g| g.count += 1)
            .or_insert(Gap {
                count: 1,
                first_pc: 0,
                detail,
            });
    });
}

/// The census `kind` for a board whose MCU supply is not simulated.
pub const UNPOWERED_RAIL_ASSUMED: &str = "unpowered_rail_assumed";

/// Record, ONCE per run, that the MCU's VDD is an ideal rail rather than the
/// voltage a circuit delivers.
///
/// Called by [`crate::Machine`] on its first advance when nothing drives
/// `board.power.vdd_volts` (see [`crate::power`]). The core then boots
/// unconditionally and can never brown out, which is today's behaviour and
/// the right one for a board with no modelled power path — but it is an
/// assumption, and the browser's fidelity badge should say so. Not a panic
/// under `LABWIRED_STRICT_FIDELITY`, for the reason given on
/// [`record_derived_device_time`].
pub fn record_unpowered_rail_assumed(io_voltage_v: Option<f64>) {
    let detail = match io_voltage_v {
        Some(volts) => format!(
            "no power net drives the MCU (board.power.vdd_volts is not routed); VDD assumed an \
             ideal {volts} V rail, so power-on and brown-out reset are not simulated"
        ),
        None => "no power net drives the MCU (board.power.vdd_volts is not routed); VDD assumed \
                 an ideal rail, so power-on and brown-out reset are not simulated"
            .to_string(),
    };
    LOG.with(|l| {
        l.borrow_mut()
            .approximations
            .entry(UNPOWERED_RAIL_ASSUMED.to_string())
            .or_insert(Gap {
                count: 1,
                first_pc: 0,
                detail,
            });
    });
}

/// Snapshot the current thread's report without clearing it.
pub fn report() -> FidelityReport {
    LOG.with(|l| l.borrow().clone())
}

/// Take and clear the current thread's report (use at the start/end of a run
/// to scope the accounting).
pub fn take() -> FidelityReport {
    LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

/// Clear the current thread's report.
pub fn reset() {
    LOG.with(|l| *l.borrow_mut() = FidelityReport::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_and_dedupes() {
        // This test exercises the non-strict accumulation path; under
        // LABWIRED_STRICT_FIDELITY the record_* calls panic by design.
        if strict() {
            return;
        }
        reset();
        record_undecoded(0x1000, 0xFA80_F040, "uadd8?");
        record_undecoded(0x1004, 0xFA80_F040, "uadd8?");
        record_unmapped(0x4002_0000, "read_u32");
        let r = report();
        assert_eq!(r.undecoded_instructions.len(), 1);
        assert_eq!(r.undecoded_instructions[&0xFA80_F040].count, 2);
        assert_eq!(r.undecoded_instructions[&0xFA80_F040].first_pc, 0x1000);
        assert_eq!(r.unmapped_mmio[&0x4002_0000].count, 1);
        assert!(!r.is_empty());
        assert_eq!(r.total_hits(), 3);
        let taken = take();
        assert_eq!(taken.total_hits(), 3);
        assert!(report().is_empty());
    }

    #[test]
    fn unrecorded_scope_drops_unmapped_reads_and_ends() {
        if strict() {
            return;
        }
        reset();
        let v = unrecorded(|| {
            record_unmapped(0x0, "read");
            unrecorded(|| record_unmapped(0x4, "read"));
            record_unmapped(0x8, "read");
            7
        });
        assert_eq!(v, 7);
        assert!(report().is_empty(), "probe reads inside the scope");
        record_unmapped(0xC, "read");
        assert_eq!(take().unmapped_mmio.len(), 1, "recording resumes after");
    }

    #[test]
    fn unrecorded_scope_ends_on_unwind() {
        if strict() {
            return;
        }
        reset();
        let r = std::panic::catch_unwind(|| unrecorded(|| panic!("model panic")));
        assert!(r.is_err());
        record_unmapped(0x10, "read");
        assert_eq!(take().unmapped_mmio.len(), 1, "recording resumes after");
    }

    /// The approximation note rides the EXISTING record shape and is invisible
    /// to the two gap predicates, which is what keeps `world_station_services`'
    /// `is_empty()` assertion meaningful.
    #[test]
    fn approximation_rides_the_gap_shape_without_counting_as_a_gap() {
        if strict() {
            return;
        }
        reset();
        record_derived_device_time(80_000_000);
        // Recorded twice: still ONE record, count still 1 — a note, not a counter.
        record_derived_device_time(80_000_000);
        let r = report();
        assert!(r.is_empty(), "an approximation is not a coverage gap");
        assert_eq!(r.total_hits(), 0);
        let gaps = r.to_gaps();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].kind, DERIVED_DEVICE_TIME);
        assert_eq!(gaps[0].address.as_deref(), Some("0x0"));
        assert_eq!(gaps[0].opcode, None);
        assert_eq!(gaps[0].first_pc, "0x0");
        assert_eq!(gaps[0].count, 1);
        assert!(
            gaps[0]
                .detail
                .contains("PLL reconfiguration is not tracked"),
            "{}",
            gaps[0].detail
        );
        // Serializes through the same wire contract as any other gap.
        let json = serde_json::to_string(&gaps[0]).unwrap();
        let back: FidelityGap = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, &gaps[0]);
        reset();
    }

    #[test]
    fn to_gaps_flattens_with_correct_shape() {
        let mut report = FidelityReport::default();
        report.unmapped_mmio.insert(
            0x4002_0000,
            Gap {
                count: 3,
                first_pc: 0,
                detail: "read_u32".to_string(),
            },
        );
        report.undecoded_instructions.insert(
            0xFA80_F040,
            Gap {
                count: 2,
                first_pc: 0x0800_0ABC,
                detail: "uadd8?".to_string(),
            },
        );

        let gaps = report.to_gaps();
        assert_eq!(gaps.len(), 2);

        // unmapped MMIO first: address set, opcode absent.
        let mmio = &gaps[0];
        assert_eq!(mmio.kind, "unmapped_mmio");
        assert_eq!(mmio.address.as_deref(), Some("0x40020000"));
        assert_eq!(mmio.opcode, None);
        assert_eq!(mmio.first_pc, "0x0");
        assert_eq!(mmio.count, 3);
        assert_eq!(mmio.detail, "read_u32");

        // undecoded instruction next: opcode set, address absent.
        let insn = &gaps[1];
        assert_eq!(insn.kind, "undecoded_instruction");
        assert_eq!(insn.address, None);
        assert_eq!(insn.opcode.as_deref(), Some("0xfa80f040"));
        assert_eq!(insn.first_pc, "0x8000abc");
        assert_eq!(insn.count, 2);
        assert_eq!(insn.detail, "uadd8?");

        // Round-trips through serde (the wire contract) and skips None fields.
        let json = serde_json::to_string(insn).unwrap();
        assert!(
            !json.contains("address"),
            "None address must be skipped: {json}"
        );
        assert!(json.contains("\"opcode\":\"0xfa80f040\""), "{json}");
        let back: FidelityGap = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, insn);
    }
}
