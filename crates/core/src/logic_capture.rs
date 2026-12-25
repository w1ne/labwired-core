// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Deterministic, in-engine logic-analyzer edge capture.
//!
//! The browser logic analyzer used to sample GPIO pads from the UI thread on
//! `requestAnimationFrame` ticks (via `sample_logic_signals`). Sample spacing
//! therefore depended on host frame timing, so the waveforms aliased and were
//! nondeterministic even though the simulator itself is fully deterministic.
//!
//! This module moves capture INSIDE the simulation loop, with two per-channel
//! capture modes that produce byte-identical edge streams:
//!
//! * **Push (event-driven)** — the default whenever the watched pad's owning
//!   peripheral is instrumented for it (declared by accepting
//!   [`Peripheral::install_logic_tap`](crate::Peripheral::install_logic_tap)).
//!   Pad state only changes when code writes it, so the write sites themselves
//!   report the new level into a shared [`LogicTap`]: GPIO out-latch /
//!   direction / matrix updates and externally driven input-pad updates
//!   (`PinPort::set_external`, through the generic [`crate::pins::PadWatch`]
//!   every pin port brackets its mutations with), and bit-engine line drivers (the ESP32-C3
//!   I²C `I2cLineLevels` cell). The run loop keeps its full instruction batch
//!   width and idle fast-forward stays available — probing costs (almost)
//!   nothing.
//! * **Poll (per-cycle sampling)** — the fallback for watched pads whose
//!   peripheral is NOT push-instrumented. [`Machine`](crate::Machine) samples
//!   those pads at EVERY engine-cycle boundary; while at least one polled
//!   channel is armed the run loop clamps its batch to one instruction and
//!   idle fast-forward is disabled (the pre-push behaviour, kept as the
//!   honest fallback).
//!
//! Both modes record a `{ch, cycle, value}` edge ONLY on a transition, and
//! timestamps are engine cycles, so identical firmware + identical watch
//! config produce byte-identical edge streams regardless of how the host
//! drives stepping — and regardless of the capture mode. The differential
//! oracle test (`tests/logic_capture_differential.rs`) runs the same firmware
//! under forced poll and under push and asserts the streams are byte-equal.
//!
//! ## Observation semantics (shared by both modes)
//!
//! An edge is *observed* at the first engine-cycle boundary at or after the
//! write that caused it: a write during the instruction executing between
//! cycles `c` and `c+1` yields an edge stamped `c+1` (plus any peripheral
//! tick-cost cycles charged at that boundary — exactly where the poll loop
//! samples). A pad that toggles more than once within one cycle records only
//! the net transition (the last written level wins), matching what a
//! boundary sampler can see. When several channels transition in the same
//! cycle, edges are emitted in ascending channel order; if both push and poll
//! channels transition in the same cycle, the push channels' edges are
//! recorded first (again in ascending channel order). All of this is
//! deterministic — no host timing leaks in.
//!
//! The capture guarantee: any pad level that persists across at least one
//! instruction boundary is captured — no aliasing, at any toggle rate. A pad
//! toggling every cycle yields an edge every cycle (and fills the ring in
//! [`LOGIC_RING_CAPACITY`] cycles if never acknowledged; overflow drops the
//! OLDEST edges and counts them, it never distorts the newest). Earlier versions
//! sampled on a fixed 16-cycle grid, which aliased anything toggling faster
//! than ~32 cycles — bit-banged buses looked wrong before they looked dropped.
//!
//! Everything here is host-frame-independent and allocation-free on the hot
//! path — the single per-step cost when nothing is watched is one `is_empty`
//! check on the channel list (and the edge ring is only ever allocated once a
//! transition is actually recorded).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum number of edges retained in the ring buffer. On overflow the oldest
/// edge is dropped (and counted) so capture never grows without bound. 64k
/// edges is ~10 s of a steadily toggling 100 kHz signal on a single channel
/// before the UI must acknowledge a read — far more than any interactive poll
/// interval.
pub const LOGIC_RING_CAPACITY: usize = 64 * 1024;

/// A single recorded logic transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LogicEdge {
    /// Channel index — the position of the ref in the watch set passed to
    /// `watch_logic_signals`.
    pub ch: u32,
    /// Engine cycle (`Machine::total_cycles`) at which the transition was
    /// observed.
    pub cycle: u64,
    /// The new pad level after the transition.
    pub value: bool,
}

/// Who is driving a pad, independent of the level it reads.
///
/// A boolean pad trace cannot tell "driven low" from "nothing drives this pin
/// and it happens to read 0". Those are different faults — a floating input,
/// an open-drain line nobody pulls up, two outputs fighting — and a logic
/// analyzer that draws them the same hides exactly the bug it was clipped on
/// to find. PulseView draws an undriven line at mid-level for the same reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PadDrive {
    /// Something drives the pad: the MCU's own output stage, a peripheral
    /// on an AF output, or an external device on an input.
    Driven,
    /// Nothing drives it: an input with no external driver, an analog pad, a
    /// released open-drain output. The level it reads (a pull, or the last
    /// latched value) is not a driven level.
    HighZ,
    /// Two drivers disagree: the MCU drives one level while an external
    /// device holds the other.
    Contention,
    /// Nothing drives it but the chip's own internal pull-up: a weak 1 that
    /// any driver overrides. Reported only for a chip's own output stage
    /// ([`crate::pins::own_drive`], a [`LogicSource::Driver`] channel such as
    /// a world `gpio_net` member), where the pull takes part in the wire's
    /// resolution; a probe on the pad ([`crate::pins::probe_drive`]) keeps
    /// reporting [`HighZ`](Self::HighZ) for an undriven input, pulled or not.
    PullUp,
    /// As [`PullUp`](Self::PullUp), for an internal pull-down: a weak 0.
    PullDown,
}

/// The four-state pad value a pin trace records: `0`, `1`, `z`, `x`, plus
/// the two weak levels `h` and `l` (IEEE 1164 `H`/`L`).
///
/// Serialized as the one-character string sigrok/VCD use, so a trace reads
/// the same in `result.json`, the browser and PulseView. `h` and `l` appear
/// only on [`LogicSource::Driver`] channels (a world `gpio_net` member, see
/// [`PadDrive::PullUp`]), where a chip's internal pull is part of the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PadState {
    #[serde(rename = "0")]
    Low,
    #[serde(rename = "1")]
    High,
    #[serde(rename = "z")]
    HighZ,
    #[serde(rename = "x")]
    Contention,
    /// Pulled up by the chip's own internal resistor, nothing driving.
    #[serde(rename = "h")]
    WeakHigh,
    /// Pulled down by the chip's own internal resistor, nothing driving.
    #[serde(rename = "l")]
    WeakLow,
}

impl PadState {
    /// Combine a level and a drive. A driven pad needs a known level; high-Z
    /// and contention do not.
    pub fn from_parts(level: Option<bool>, drive: PadDrive) -> Option<Self> {
        match drive {
            PadDrive::HighZ => Some(Self::HighZ),
            PadDrive::Contention => Some(Self::Contention),
            PadDrive::PullUp => Some(Self::WeakHigh),
            PadDrive::PullDown => Some(Self::WeakLow),
            PadDrive::Driven => level.map(|high| if high { Self::High } else { Self::Low }),
        }
    }

    /// `'0'`, `'1'`, `'z'`, `'x'`, `'h'` or `'l'`.
    pub fn as_char(self) -> char {
        match self {
            Self::Low => '0',
            Self::High => '1',
            Self::HighZ => 'z',
            Self::Contention => 'x',
            Self::WeakHigh => 'h',
            Self::WeakLow => 'l',
        }
    }
}

/// One four-state transition, on the same engine-cycle axis as [`LogicEdge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LogicStateEdge {
    pub ch: u32,
    pub cycle: u64,
    pub state: PadState,
}

/// Result of reading the four-state ring from a caller cursor. Same cursor
/// contract as [`LogicEdgeBatch`], on its own sequence space.
pub struct LogicStateBatch {
    pub cursor: u64,
    pub dropped: u64,
    pub edges: Vec<LogicStateEdge>,
}

/// What ONE analyzer channel is clipped to.
///
/// Two kinds over one capture layer: the same ring, the same cursor, the same
/// [`LogicCapture::read_edges`] and the same decoders serve both. They differ
/// only in what is read.
///
/// # Why two kinds and not one
///
/// The distinction is silicon truth, not convenience.
///
/// [`Pad`](Self::Pad) is a probe clipped to a physical pin. It reads
/// [`Peripheral::read_gpio_pad`](crate::Peripheral::read_gpio_pad) and NOTHING
/// else. If firmware never muxed the pad, the pad really is driven by the GPIO
/// output latch and the honest trace is a flat line — the same flat line a
/// scope on that pin would draw. Falling back to the owning peripheral's wire
/// there would make the instrument lie about the one thing a pad probe exists
/// to answer, and would hide exactly the class of firmware bug ("you forgot to
/// call `gpio_set_function`") this engine is for.
///
/// [`Wire`](Self::Wire) is the other question, and it is a different question:
/// "what is this peripheral putting on its own line?" That is independent of
/// pad muxing, of alternate-function tables, and of whether any pad on this
/// package can carry the signal at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicSource {
    /// A chip pad: bus index of the owning GPIO peripheral plus the pin.
    Pad {
        /// Bus index of the peripheral that owns the pad.
        peripheral: usize,
        /// Pin within that peripheral's port.
        pin: u8,
    },
    /// A chip's own output stage on a pad, through
    /// [`PinPort::driver`](crate::pins::PinPort::driver): the pad's level,
    /// with the drive of [`crate::pins::own_drive`] — what the chip itself
    /// does, never what the outside world presents. A world `gpio_net`
    /// watches its members this way, so the level the net feeds back into
    /// a pad is never mistaken for that chip driving it.
    Driver {
        /// Bus index of the peripheral that owns the pad.
        peripheral: usize,
        /// Pin within that peripheral's port.
        pin: u8,
    },
    /// A peripheral's own wire line: bus index of the peripheral plus an index
    /// into its [`Peripheral::line_names`](crate::Peripheral::line_names).
    Wire {
        /// Bus index of the peripheral that publishes the wire.
        peripheral: usize,
        /// Line index, in `line_names` order.
        line: usize,
    },
}

impl LogicSource {
    /// A pad channel.
    pub fn pad(peripheral: usize, pin: u8) -> Self {
        Self::Pad { peripheral, pin }
    }

    /// A chip's own output stage on a pad.
    pub fn driver(peripheral: usize, pin: u8) -> Self {
        Self::Driver { peripheral, pin }
    }

    /// A wire channel, by line INDEX. Prefer resolving a name through
    /// [`Machine::resolve_wire_source`](crate::Machine::resolve_wire_source):
    /// an index chosen by hand cannot be checked, and a wrong one draws a
    /// confident waveform of the wrong signal.
    pub fn wire(peripheral: usize, line: usize) -> Self {
        Self::Wire { peripheral, line }
    }

    /// Bus index of the peripheral this channel reads, whichever kind it is.
    pub fn peripheral(&self) -> usize {
        match *self {
            Self::Pad { peripheral, .. }
            | Self::Driver { peripheral, .. }
            | Self::Wire { peripheral, .. } => peripheral,
        }
    }
}

/// Why a `{kind, peripheral, pin|line}` reference could not be resolved to a
/// [`LogicSource`].
///
/// Every arm names what was asked for, because the alternative — answering
/// channel zero, or silently dropping the channel — is how a probe ends up
/// drawing the wrong signal with no way to tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogicRefError {
    /// No peripheral on the bus carries this name.
    UnknownPeripheral {
        /// The name that was asked for.
        peripheral: String,
    },
    /// The peripheral exists but publishes no wire at all — either it owns no
    /// narration cell, or no lab has wired its pads yet so the cell does not
    /// exist.
    NoWireLines {
        /// The peripheral that was asked.
        peripheral: String,
    },
    /// The peripheral publishes a wire, but not under this line name.
    UnknownLine {
        /// The peripheral that was asked.
        peripheral: String,
        /// The line name that was asked for.
        line: String,
        /// The names it does publish, in line order.
        available: Vec<&'static str>,
    },
    /// A `kind` this engine has no channel for.
    UnknownKind {
        /// The kind that was asked for.
        kind: String,
    },
}

impl std::fmt::Display for LogicRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownPeripheral { peripheral } => {
                write!(f, "no peripheral named {peripheral:?} on this bus")
            }
            Self::NoWireLines { peripheral } => write!(
                f,
                "peripheral {peripheral:?} publishes no wire lines to probe",
            ),
            Self::UnknownLine {
                peripheral,
                line,
                available,
            } => write!(
                f,
                "peripheral {peripheral:?} has no line {line:?}; it publishes {available:?}",
            ),
            Self::UnknownKind { kind } => write!(
                f,
                "unknown logic channel kind {kind:?}; want \"gpio\" or \"wire\"",
            ),
        }
    }
}

impl std::error::Error for LogicRefError {}

/// Resolve a wire line NAME to its index in `names`, ignoring ASCII case.
///
/// Case-insensitive because these are datasheet role labels and every engineer
/// types them differently: `TX`, `tx` and `Tx` are one line. What it must never
/// do is guess — an unrecognised spelling returns `None` so the caller can
/// report it, rather than falling through to channel zero and drawing a
/// confident waveform of a signal nobody asked for.
pub fn line_index_of(names: &[&'static str], name: &str) -> Option<usize> {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// One resolved watch channel. Resolution (peripheral index + pin, or
/// peripheral index + line) happens once at `watch` time so the sampling hot
/// path never does a string lookup.
#[derive(Debug, Clone, Copy)]
struct LogicChannel {
    /// `Some(source)` for a resolvable ref, `None` for an unresolvable one
    /// (unknown peripheral, unknown line, unknown kind). Unresolvable channels
    /// are never sampled and never emit edges.
    resolved: Option<LogicSource>,
    /// Last known pad level, or `None` if never known (initial, or the pad has
    /// only ever read back as unknown). A transition is emitted when a `Some(v)`
    /// read differs from this.
    last: Option<bool>,
    /// `true` when the owning peripheral pushes this channel's transitions
    /// through the [`LogicTap`] (event-driven capture); `false` for the
    /// per-cycle poll fallback. A channel is exactly one of the two.
    push: bool,
    /// Last known drive of the pad, `None` until the owning model reports it.
    /// A later explicit report can start four-state capture without guessing
    /// the pad's earlier state.
    drive: Option<PadDrive>,
    /// Last four-state value recorded (or the initial one).
    state: Option<PadState>,
}

/// A single pad-level report pushed by an instrumented peripheral through the
/// [`LogicTap`]. `cycle` is the provisional stamp (the tap clock at write
/// time); [`LogicCapture::ingest_push`] finalises boundary stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadEvent {
    /// Watch-channel index (see [`LogicEdge::ch`]).
    pub ch: u32,
    /// The pad level after the write.
    pub value: bool,
    /// Provisional engine-cycle stamp: the cycle boundary reached after the
    /// instruction (or peripheral tick) performing the write.
    pub cycle: u64,
    /// The pad's drive after the write, when the reporting model knows it.
    /// `None` leaves the channel's last known drive in place.
    pub drive: Option<PadDrive>,
}

#[derive(Default)]
struct TapShared {
    /// `true` while at least one push-mode channel is armed. Checked once per
    /// CPU batch (to enable per-instruction clock bumps) and by instrumented
    /// peripherals implicitly via their installed tap state.
    armed: AtomicBool,
    /// The provisional stamp for pushes happening "now": the engine-cycle
    /// boundary reached once the currently-executing instruction retires.
    /// Seeded by [`Machine`](crate::Machine) at batch/step start and advanced
    /// once per retired instruction by the CPU while armed (see
    /// `Cpu::step_batch`), so an MMIO pad write during instruction `k` of a
    /// batch starting at cycle `C` is stamped `C + k + 1` — the same cycle the
    /// per-cycle poll loop would observe it at.
    clock: AtomicU64,
    /// Number of events currently queued — lets the per-boundary drain skip
    /// the mutex entirely on quiet boundaries (the common case), keeping the
    /// armed hot path at one relaxed load per batch.
    pending: AtomicUsize,
    /// Pushed pad events, drained by the machine at observation boundaries.
    /// Single-threaded in practice (everything runs on the machine thread);
    /// the mutex exists because `Peripheral: Send` forces shared handles to be
    /// `Send + Sync`, mirroring `bus_trace::BusTrace`.
    queue: Mutex<Vec<PadEvent>>,
    /// Channels `stop_lo..stop_hi` end a CPU batch when pushed (a world's
    /// `gpio_net` pads, see [`LogicTap::set_batch_stop_channels`]). Empty by
    /// default.
    stop_lo: AtomicU32,
    stop_hi: AtomicU32,
    /// A push on a stop channel is queued and not yet drained.
    stop_hit: AtomicBool,
}

/// Shared push-capture tap: the handle instrumented peripherals report pad
/// writes into, and whose clock the CPU advances per retired instruction while
/// push capture is armed. Owned by the bus (one per machine); cloning shares
/// the same underlying state, mirroring [`crate::bus::bus_trace::BusTrace`].
#[derive(Clone, Default)]
pub struct LogicTap {
    shared: Arc<TapShared>,
}

impl std::fmt::Debug for LogicTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogicTap")
            .field("armed", &self.push_armed())
            .finish()
    }
}

impl LogicTap {
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` while at least one push-mode channel is armed.
    #[inline]
    pub fn push_armed(&self) -> bool {
        self.shared.armed.load(Ordering::Relaxed)
    }

    /// Advance the provisional stamp by one retired instruction. Called by
    /// CPU batch loops (only while [`push_armed`](Self::push_armed)) BEFORE
    /// executing each instruction, so writes performed by that instruction
    /// stamp with the boundary they become observable at.
    #[inline]
    pub fn bump_clock(&self) {
        self.shared.clock.fetch_add(1, Ordering::Relaxed);
    }

    /// Seed the provisional stamp (machine-side, at batch/step start, after an
    /// idle fast-forward skip, and to "next boundary" after each drain so
    /// pause-time input pushes stamp where the first post-resume sample would
    /// see them).
    #[inline]
    pub fn set_clock(&self, cycle: u64) {
        self.shared.clock.store(cycle, Ordering::Relaxed);
    }

    /// The current provisional stamp — "now" as far as pad pushes are
    /// concerned. A narrator anchoring a completed phase reads this to place
    /// its edges in the cycles leading up to the present.
    #[inline]
    pub fn clock(&self) -> u64 {
        self.shared.clock.load(Ordering::Relaxed)
    }

    /// Record a pad level for watched channel `ch`, stamped with the current
    /// provisional clock. Called by instrumented peripherals from their pad
    /// write sites; transitions-only dedup happens at ingest, so reporting an
    /// unchanged level is harmless (but callers avoid it to keep the queue
    /// small).
    pub fn push(&self, ch: u32, value: bool) {
        let cycle = self.shared.clock.load(Ordering::Relaxed);
        self.push_at(ch, value, cycle);
    }

    /// Record a pad level stamped with an explicit engine cycle, for a
    /// peripheral that knows when the transition happened rather than only
    /// that it has happened.
    ///
    /// A bit engine drives the wire as the engine advances, so the provisional
    /// clock in [`push`](Self::push) is already the right answer. A
    /// transaction-level controller instead completes a whole phase and only
    /// then knows the waveform that phase put on the wire: nine SCL periods of
    /// it, spread across the cycles it was counting down. Pushing those with
    /// the provisional clock would pile every edge onto the single cycle the
    /// phase retired at, which is not a waveform — it is a spike. `push_at`
    /// lets that controller narrate each edge at the cycle it truly occurred
    /// (see [`crate::peripherals::i2c_waveform`]).
    ///
    /// Stamps must be in the past relative to the provisional clock, and a
    /// caller emitting a run of edges should emit them in ascending cycle
    /// order; [`LogicCapture::ingest_push`] preserves a past stamp verbatim
    /// and finalises only those at or beyond the drain boundary.
    pub fn push_at(&self, ch: u32, value: bool, cycle: u64) {
        self.shared.queue.lock().unwrap().push(PadEvent {
            ch,
            value,
            cycle,
            drive: None,
        });
        self.shared.pending.fetch_add(1, Ordering::Relaxed);
        self.note_stop(ch);
    }

    /// Number of pad events currently queued. A core whose instructions cost
    /// a variable number of cycles reads this before a step, then calls
    /// [`restamp_pending_from`](Self::restamp_pending_from) once the step's
    /// real cost is known.
    #[inline]
    pub fn pending_len(&self) -> usize {
        self.shared.pending.load(Ordering::Relaxed)
    }

    /// Move events queued at or after index `from` whose stamp is still the
    /// provisional `from_cycle` to `cycle`.
    ///
    /// Pushes made while an instruction executes (or while paused, ahead of
    /// the next one) carry the provisional clock, one cycle on. A multi-cycle
    /// instruction (AVR `sts`, `sbi`, `rjmp`, ...) only knows its cost once it
    /// has retired, and the poll reference observes the pad at the boundary
    /// AFTER the whole instruction, so those events are moved there. Events
    /// already carrying another stamp (earlier instructions, `push_at`) are
    /// left alone.
    pub fn restamp_pending_from(&self, from: usize, from_cycle: u64, cycle: u64) {
        let mut queue = self.shared.queue.lock().unwrap();
        for event in queue.iter_mut().skip(from) {
            if event.cycle == from_cycle {
                event.cycle = cycle;
            }
        }
    }

    /// Record a pad level AND its drive, stamped with the provisional clock.
    /// A GPIO port reports through this when a write changed either — a
    /// released open-drain line keeps its pulled level but stops being
    /// driven, and only the drive says so.
    pub fn push_with_drive(&self, ch: u32, value: bool, drive: PadDrive) {
        let cycle = self.shared.clock.load(Ordering::Relaxed);
        self.shared.queue.lock().unwrap().push(PadEvent {
            ch,
            value,
            cycle,
            drive: Some(drive),
        });
        self.shared.pending.fetch_add(1, Ordering::Relaxed);
        self.note_stop(ch);
    }

    /// Record a pad level with an optional drive, stamped with `cycle` when
    /// given and with the provisional clock otherwise. The general form of
    /// [`push`](Self::push), [`push_at`](Self::push_at) and
    /// [`push_with_drive`](Self::push_with_drive), for a wire whose lines know
    /// their own drive (an open-drain line released, a peripheral input).
    pub fn push_event(&self, ch: u32, value: bool, drive: Option<PadDrive>, cycle: Option<u64>) {
        let cycle = cycle.unwrap_or_else(|| self.shared.clock.load(Ordering::Relaxed));
        self.shared.queue.lock().unwrap().push(PadEvent {
            ch,
            value,
            cycle,
            drive,
        });
        self.shared.pending.fetch_add(1, Ordering::Relaxed);
        self.note_stop(ch);
    }

    /// Flag a push on a batch-stop channel.
    #[inline]
    fn note_stop(&self, ch: u32) {
        if ch >= self.shared.stop_lo.load(Ordering::Relaxed)
            && ch < self.shared.stop_hi.load(Ordering::Relaxed)
        {
            self.shared.stop_hit.store(true, Ordering::Relaxed);
        }
    }

    /// Make a push on channels `lo..hi` end the CPU batch it happens in, at
    /// the instruction that made it (`lo == hi` turns it off). A world sets
    /// its `gpio_net` pads here: the per-node scheduler runs a node until its
    /// next own drive change, and a change found only at the end of a wide
    /// batch could already be due back at the node.
    pub fn set_batch_stop_channels(&self, lo: u32, hi: u32) {
        self.shared.stop_lo.store(lo, Ordering::Relaxed);
        self.shared.stop_hi.store(hi, Ordering::Relaxed);
    }

    /// A push on a batch-stop channel is queued and not yet drained: a CPU
    /// batch loop ends after the instruction it is in.
    #[inline]
    pub fn batch_stop_hit(&self) -> bool {
        self.shared.stop_hit.load(Ordering::Relaxed)
    }

    pub(crate) fn set_armed(&self, armed: bool) {
        self.shared.armed.store(armed, Ordering::Relaxed);
    }

    /// Drain all pushed events (machine-side, at observation boundaries).
    /// A quiet boundary — the common case — costs one relaxed load, no lock,
    /// no allocation.
    pub(crate) fn take_events(&self) -> Vec<PadEvent> {
        if self.shared.pending.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        self.shared.pending.store(0, Ordering::Relaxed);
        self.shared.stop_hit.store(false, Ordering::Relaxed);
        std::mem::take(&mut *self.shared.queue.lock().unwrap())
    }

    pub(crate) fn clear_events(&self) {
        self.shared.pending.store(0, Ordering::Relaxed);
        self.shared.stop_hit.store(false, Ordering::Relaxed);
        self.shared.queue.lock().unwrap().clear();
    }
}

/// Result of reading the edge ring from a caller cursor.
pub struct LogicEdgeBatch {
    /// Monotonic edge sequence number to pass back on the next read. Doing so
    /// acknowledges all retained edges before it and receives only newer ones.
    pub cursor: u64,
    /// Cumulative count of edges dropped to ring-buffer overflow since the
    /// watch set was installed. Acknowledging an edge never increments this.
    pub dropped: u64,
    /// New edges since the caller's cursor, oldest first.
    pub edges: Vec<LogicEdge>,
}

/// Per-channel-fair accumulator for a run that drains the edge ring as it goes.
///
/// The engine ring is one shared window: on overflow it evicts the globally
/// oldest edge, so a fast bus line (SPI SCK, a UART at 115200) silently erases
/// the early history of a slow one (a 50 Hz servo PWM) that never came close to
/// a fair share of the capacity. A host that keeps the whole run's evidence
/// drains the ring periodically into this accumulator, which bounds each
/// channel independently: a channel only ever loses its OWN oldest edges, and
/// only past `per_channel_cap`. Every eviction is counted in `dropped`, so the
/// per-channel loss (`edge_count - transitions`) still sums exactly to it.
pub struct LogicEdgeAccumulator {
    per_channel_cap: usize,
    lanes: Vec<VecDeque<LogicEdge>>,
    cursor: u64,
    ring_dropped: u64,
    evicted: u64,
}

impl LogicEdgeAccumulator {
    pub fn new(per_channel_cap: usize) -> Self {
        Self {
            per_channel_cap: per_channel_cap.max(1),
            lanes: Vec::new(),
            cursor: 0,
            ring_dropped: 0,
            evicted: 0,
        }
    }

    /// Cursor to pass to the next `read_edges` call.
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// Absorb one batch read with [`Self::cursor`].
    pub fn absorb(&mut self, batch: LogicEdgeBatch) {
        self.cursor = batch.cursor;
        self.ring_dropped = self.ring_dropped.max(batch.dropped);
        for edge in batch.edges {
            let ch = edge.ch as usize;
            if self.lanes.len() <= ch {
                self.lanes.resize_with(ch + 1, VecDeque::new);
            }
            let lane = &mut self.lanes[ch];
            if lane.len() == self.per_channel_cap {
                lane.pop_front();
                self.evicted += 1;
            }
            lane.push_back(edge);
        }
    }

    /// Merge every retained edge, oldest first in the ring's `(cycle, ch)`
    /// order, with `dropped` covering both ring overflow and per-channel
    /// eviction.
    pub fn finish(self) -> LogicEdgeBatch {
        let mut edges: Vec<LogicEdge> = self.lanes.into_iter().flatten().collect();
        edges.sort_by_key(|e| (e.cycle, e.ch));
        LogicEdgeBatch {
            cursor: self.cursor,
            dropped: self.ring_dropped + self.evicted,
            edges,
        }
    }
}

// ---------------------------------------------------------------------------
// Serialized edge shape (shared with the TS `ChannelEdgeSeries`)
// ---------------------------------------------------------------------------
//
// The hosted/CLI run path serializes captured edges into `result.json` as a
// per-channel step series on the ENGINE-CYCLE axis — byte-shape-identical to
// `packages/board-config`'s `ChannelEdgeSeries` (the ONE definition the browser
// logic-analyzer export and the oracle also consume). `value` and `initial` are
// emitted as 0/1 (never `true`/`false`) to match `EdgeLevel = 0 | 1`. The edges
// themselves are drained from the SAME `LogicCapture::read_edges` the wasm
// `read_logic_edges` accessor uses, so the two surfaces are edge-for-edge
// identical (asserted by the native/wasm parity differential test).

/// One recorded transition on the engine-cycle axis. `value` is 0/1 to match the
/// TS `EdgeLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EdgeTransition {
    pub cycle: u64,
    pub value: u8,
}

/// One watched channel's captured transitions — the Rust mirror of the TS
/// `ChannelEdgeSeries` (`packages/board-config`). `initial` is `Some(0|1)` or
/// `null`; `gaps` lists engine cycles at which the capture ring overflowed
/// (honest "edges lost here" markers — never interpolated over).
///
/// `initial_state`/`states` are the FOUR-STATE trace (`0`/`1`/`z`/`x`),
/// present only for a pad whose model reports its drive. They are extra
/// fields: `initial`/`transitions` are the boolean trace, unchanged, so a
/// reader that knows nothing about high-Z sees exactly what it always did.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelEdgeSeries {
    /// Edge-record channel index (the pad's position in the armed watch set).
    pub ch: u32,
    /// Logic-analyzer channel id ("CH0"…).
    pub channel: String,
    pub peripheral: String,
    pub pin: u8,
    /// Pad level at arm time (0/1), or `null` when the engine can't resolve it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial: Option<u8>,
    /// Transitions, oldest-first, each stamped with the engine cycle it occurred at.
    pub transitions: Vec<EdgeTransition>,
    /// Engine cycles at which the ring overflowed before this lane's next edge.
    #[serde(default)]
    pub gaps: Vec<u64>,
    /// Four-state value at arm time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_state: Option<PadState>,
    /// Four-state transitions, oldest first. `None` when the pad's model
    /// cannot report drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<StateTransition>>,
    /// Pad routing at the end of the run (`input`/`output`/`af`/`analog`/
    /// `unknown`), from the same [`GpioPinState`] the `gpio_pins` block carries.
    /// Absent until [`attach_logic_routing`] runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Alternate-function signal name when the model can name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub func: Option<String>,
    /// Every transition of this pad since capture was armed, the ones the
    /// ring overflowed away included. `transitions` is the retained window;
    /// this is the exact count (the same total the `gpio_edges` assertion
    /// latches on). Absent until [`attach_logic_edge_counts`] runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_count: Option<u64>,
}

/// One four-state transition in the serialized series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StateTransition {
    pub cycle: u64,
    pub state: PadState,
}

/// Stamp each channel with its exact transition total (`counts[ch]`, from
/// [`LogicCapture::channel_edge_counts`]), so an edge count stays exact after
/// the ring overflows. A channel with no total is left `None`.
pub fn attach_logic_edge_counts(result: &mut LogicEdgesResult, counts: &[u64]) {
    for lane in &mut result.channels {
        lane.edge_count = counts.get(lane.ch as usize).copied();
    }
}

/// Fold a drained four-state batch into an already-built edge result. A
/// channel may first report its drive after arm time: retain those actual
/// transitions without inventing an initial state. A never-known channel has
/// no state series. `initial[i]` remains channel `i`'s state at arm time.
pub fn attach_logic_states(
    result: &mut LogicEdgesResult,
    initial: &[Option<PadState>],
    batch: &LogicStateBatch,
) {
    for lane in result.channels.iter_mut() {
        let init = initial.get(lane.ch as usize).copied().flatten();
        if init.is_none() && !batch.edges.iter().any(|edge| edge.ch == lane.ch) {
            continue;
        }
        lane.initial_state = init;
        lane.states = Some(
            batch
                .edges
                .iter()
                .filter(|e| e.ch == lane.ch)
                .map(|e| StateTransition {
                    cycle: e.cycle,
                    state: e.state,
                })
                .collect(),
        );
    }
}

/// End-of-run state of one watched pad, read through the chip-agnostic GPIO
/// accessors on [`Peripheral`](crate::Peripheral) so an agent never has to know
/// a family's raw registers (STM32 `ODR`/`IDR`, ESP32 `IN`/`out`, AVR `PORT`).
/// Serialized as one entry of `result.json`'s `gpio_pins`.
///
/// Every accessor a model cannot answer is `null`, never a guess.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GpioPinState {
    /// The pad's logic-analyzer channel id, as in `logic_edges` ("CH0"…).
    pub pin: String,
    /// Watched peripheral name (`gpioa`, `gpio`, …).
    pub peripheral: String,
    /// Pin number within that peripheral.
    pub number: u8,
    /// `input` | `output` | `af` | `analog` | `unknown`.
    pub mode: String,
    /// Alternate-function signal name, or `null`.
    pub func: Option<String>,
    /// Output latch level.
    pub output: Option<bool>,
    /// Firmware-visible input level.
    pub input: Option<bool>,
    /// Level a probe on the pad would see.
    pub pad: Option<bool>,
    /// Four-state pad value: `0`, `1`, `z`, `x` (`h`/`l` on a `gpio_net` pad
    /// held only by an internal pull).
    pub drive: Option<String>,
}

/// Read the end-of-run [`GpioPinState`] of every channel in the watch set.
/// Channels are resolved by the same peripheral name the watch itself used
/// (`find_peripheral_index_by_name`); one that does not resolve reports
/// `unknown` with every reading `null`, matching the flat `logic_edges` lane.
pub fn collect_gpio_pins(
    bus: &crate::bus::SystemBus,
    meta: &[LogicChannelMeta],
) -> Vec<GpioPinState> {
    use crate::peripherals::gpio::GpioMode;

    meta.iter()
        .map(|m| {
            let dev = bus
                .find_peripheral_index_by_name(&m.peripheral)
                .and_then(|idx| bus.peripherals.get(idx))
                .map(|p| &p.dev);
            let routing = dev.and_then(|d| d.gpio_routing(m.pin));
            let mode = match routing.as_ref().map(|r| r.mode) {
                Some(GpioMode::Input) => "input",
                Some(GpioMode::Output) => "output",
                Some(GpioMode::Af) => "af",
                Some(GpioMode::Analog) => "analog",
                Some(GpioMode::Unknown) | None => {
                    match dev.and_then(|d| d.read_gpio_is_output(m.pin)) {
                        Some(true) => "output",
                        Some(false) => "input",
                        None => "unknown",
                    }
                }
            };
            let pad = dev.and_then(|d| d.read_gpio_pad(m.pin));
            let drive = dev
                .and_then(|d| d.read_gpio_pad_drive(m.pin))
                .and_then(|drive| PadState::from_parts(pad, drive))
                .map(|state| state.as_char().to_string());
            GpioPinState {
                pin: format!("CH{}", m.ch),
                peripheral: m.peripheral.clone(),
                number: m.pin,
                mode: mode.to_string(),
                func: routing.and_then(|r| r.func),
                output: dev.and_then(|d| d.read_gpio_output(m.pin)),
                input: dev.and_then(|d| d.read_gpio_input(m.pin)),
                pad,
                drive,
            }
        })
        .collect()
}

/// Copy each pin's `mode`/`func` onto the matching `logic_edges` channel
/// (additive fields; every existing field is untouched).
pub fn attach_logic_routing(result: &mut LogicEdgesResult, pins: &[GpioPinState]) {
    for lane in result.channels.iter_mut() {
        if let Some(p) = pins.get(lane.ch as usize) {
            lane.mode = Some(p.mode.clone());
            lane.func = p.func.clone();
        }
    }
}

/// The whole logic-edge evidence block embedded in `result.json`. `dropped` is
/// the cumulative ring-overflow count for the run — the oracle FAILS LOUD when
/// it is non-zero (edges were lost, so any period/duty/edge assertion would be
/// evaluated on an incomplete stream).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LogicEdgesResult {
    /// Cumulative edges lost to ring-buffer overflow across the whole run.
    pub dropped: u64,
    /// Engine cycle at the end of the run (extends flat traces to "now").
    pub now_cycle: u64,
    pub channels: Vec<ChannelEdgeSeries>,
}

/// Per-channel identity resolved at watch time, paired with the drained edge
/// batch to build a [`LogicEdgesResult`]. `initial[i]`/`peripheral[i]`/`pin[i]`
/// describe channel `i` (the watch-set position, i.e. the edge `ch`).
#[derive(Debug, Clone)]
pub struct LogicChannelMeta {
    pub ch: u32,
    pub peripheral: String,
    pub pin: u8,
    pub initial: Option<bool>,
}

/// Shape a drained [`LogicEdgeBatch`] into the shared per-channel series form.
/// PURE: the edges are grouped by their `ch` onto the pre-resolved channel
/// metadata. Every edge in `batch` lands on exactly one channel (edges whose
/// `ch` has no metadata are impossible — `ch` is a watch-set index — but are
/// dropped defensively rather than panicking). Preserves edge order and value,
/// so flattening the result back to `(ch, cycle, value)` reproduces `batch.edges`
/// exactly (the native/wasm parity property).
pub fn build_logic_edges_result(
    meta: &[LogicChannelMeta],
    batch: &LogicEdgeBatch,
    now_cycle: u64,
) -> LogicEdgesResult {
    let mut channels: Vec<ChannelEdgeSeries> = meta
        .iter()
        .map(|m| ChannelEdgeSeries {
            ch: m.ch,
            channel: format!("CH{}", m.ch),
            peripheral: m.peripheral.clone(),
            pin: m.pin,
            initial: m.initial.map(u8::from),
            transitions: Vec::new(),
            gaps: Vec::new(),
            initial_state: None,
            states: None,
            mode: None,
            func: None,
            edge_count: None,
        })
        .collect();
    for edge in &batch.edges {
        if let Some(lane) = channels.iter_mut().find(|c| c.ch == edge.ch) {
            lane.transitions.push(EdgeTransition {
                cycle: edge.cycle,
                value: u8::from(edge.value),
            });
        }
    }
    LogicEdgesResult {
        dropped: batch.dropped,
        now_cycle,
        channels,
    }
}

/// A world's private driver channels follow the interactive and net channels.
/// Keep their history across analyzer re-arms, outside both acknowledged rings.
/// Indices in `edges` are relative to `pins`, independent of the watch prefix.
#[derive(Default)]
pub(crate) struct OutputTrace {
    pub pins: Vec<(usize, u8)>,
    pub edges: Vec<LogicEdge>,
    pub truncated: bool,
}

/// In-engine logic-analyzer capture buffer. Owned by [`Machine`](crate::Machine).
#[derive(Default)]
pub struct LogicCapture {
    pub(crate) outputs: Option<Box<OutputTrace>>,
    channels: Vec<LogicChannel>,
    ring: VecDeque<LogicEdge>,
    /// Total edges ever pushed since the watch set was installed. Also the
    /// exclusive upper bound of the cursor space; the oldest retained edge has
    /// sequence `next_seq - ring.len()`.
    next_seq: u64,
    /// Every edge below this sequence has been handed to a reader, so nothing
    /// may be inserted before it.
    read_seq: u64,
    /// Edges the last read withheld. They do not count against the ring's
    /// capacity: the reader could not take them.
    withheld: usize,
    dropped: u64,
    /// The four-state ring, on its own sequence space (see [`Self::read_states`]).
    states: VecDeque<LogicStateEdge>,
    state_next_seq: u64,
    state_dropped: u64,
    /// `poll_active()` / `push_active()` answers, fixed at `install` time.
    /// The run loop asks both at every instruction boundary, so they must not
    /// walk the channel list each time.
    any_poll: bool,
    any_push: bool,
    /// Per-channel totals since `install`, never decremented by `read_edges`.
    /// The ring is a bounded window, so a caller asking "has this pad toggled
    /// N times yet?" (the `gpio_edges` assertion's early-stop) cannot count
    /// retained edges — they may have overflowed away. These are the honest
    /// totals, bumped in `push_edge` beside `next_seq`.
    counts: Vec<u64>,
}

impl LogicCapture {
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` while a watch set is installed. The step loop checks this and
    /// does nothing further when it is `false` — the entire zero-overhead path.
    #[inline]
    pub fn is_active(&self) -> bool {
        !self.channels.is_empty()
    }

    /// `true` while at least one resolvable channel is on the per-cycle poll
    /// fallback. Only then does the run loop clamp its batch to one
    /// instruction and disable idle fast-forward; an all-push watch set pays
    /// neither cost.
    #[inline]
    pub fn poll_active(&self) -> bool {
        self.any_poll
    }

    /// `true` while at least one channel is push-mode (event-driven).
    #[inline]
    pub fn push_active(&self) -> bool {
        self.any_push
    }

    /// Install a fresh watch set from pre-resolved channels, their initial
    /// pad levels and their capture mode, clearing the ring, cursor and drop
    /// count. `resolved[i]`, `initial[i]` and `push[i]` describe channel `i`;
    /// they must be the same length.
    pub fn install(
        &mut self,
        resolved: &[Option<LogicSource>],
        initial: &[Option<bool>],
        push: &[bool],
    ) {
        debug_assert_eq!(resolved.len(), initial.len());
        debug_assert_eq!(resolved.len(), push.len());
        self.channels = resolved
            .iter()
            .zip(initial.iter())
            .zip(push.iter())
            .map(|((&resolved, &last), &push)| LogicChannel {
                resolved,
                last,
                push,
                drive: None,
                state: None,
            })
            .collect();
        self.any_poll = self
            .channels
            .iter()
            .any(|c| c.resolved.is_some() && !c.push);
        self.any_push = self.channels.iter().any(|c| c.push);
        self.ring.clear();
        self.next_seq = 0;
        self.read_seq = 0;
        self.withheld = 0;
        self.dropped = 0;
        self.states.clear();
        self.state_next_seq = 0;
        self.state_dropped = 0;
        let private = self.outputs.as_ref().map_or(0, |trace| trace.pins.len());
        self.counts = vec![0; self.channels.len() - private];
    }

    /// Edges currently retained (not yet acknowledged) in the ring.
    #[inline]
    pub fn retained_edges(&self) -> usize {
        self.ring.len()
    }

    /// Total transitions observed per channel since the watch set was installed
    /// (indexed by the same `ch` as [`LogicEdge`]). Unlike the retained ring
    /// window, these are cumulative and survive reads.
    #[inline]
    pub fn channel_edge_counts(&self) -> &[u64] {
        &self.counts
    }

    /// Seed each channel's drive at arm time (after [`Self::install`]) and
    /// return the initial four-state values. A channel with `None` drive has
    /// no initial state; later explicit drive reports can start its trace.
    /// `drives[i]` describes channel `i`.
    pub fn install_drives(&mut self, drives: &[Option<PadDrive>]) -> Vec<Option<PadState>> {
        for (channel, drive) in self.channels.iter_mut().zip(drives.iter()) {
            channel.drive = *drive;
            channel.state = drive.and_then(|d| PadState::from_parts(channel.last, d));
        }
        self.channels.iter().map(|c| c.state).collect()
    }

    /// Recompute channel `ch`'s four-state value after its level or drive
    /// changed at `cycle`, recording a transition if it moved. Two changes in
    /// one cycle leave one transition (the net value), like the level ring.
    fn refresh_state(&mut self, ch: usize, cycle: u64) {
        let channel = &mut self.channels[ch];
        let Some(drive) = channel.drive else {
            return;
        };
        let Some(state) = PadState::from_parts(channel.last, drive) else {
            return;
        };
        if channel.state == Some(state) {
            return;
        }
        channel.state = Some(state);
        let edge = LogicStateEdge {
            ch: ch as u32,
            cycle,
            state,
        };
        // A second change of this channel in a cycle already recorded (a
        // pause-time input push and the next instruction's write land on one
        // boundary, possibly with other channels in between) replaces the
        // first: a boundary sampler sees only the settled state.
        if let Some(same) = self
            .states
            .iter_mut()
            .rev()
            .take_while(|e| e.cycle == cycle)
            .find(|e| e.ch == edge.ch)
        {
            *same = edge;
            return;
        }
        if self.states.len() == LOGIC_RING_CAPACITY {
            self.states.pop_front();
            self.state_dropped += 1;
        }
        // Same-cycle changes in ascending channel order, as a boundary sampler
        // emits them, even when they arrive in separate drains.
        let at = self.states.len()
            - self
                .states
                .iter()
                .rev()
                .take_while(|e| e.cycle == cycle && e.ch > edge.ch)
                .count();
        self.states.insert(at, edge);
        self.state_next_seq += 1;
    }

    /// Poll-mode sampling with drive: as [`Self::sample`], and additionally
    /// reads each polled channel's drive so the four-state trace follows a
    /// direction change or an open-drain release that leaves the level alone.
    pub fn sample_with_drive(
        &mut self,
        now: u64,
        read: impl Fn(LogicSource) -> Option<bool>,
        read_drive: impl Fn(LogicSource) -> Option<PadDrive>,
    ) {
        for i in 0..self.channels.len() {
            if self.channels[i].push {
                continue;
            }
            let Some(source) = self.channels[i].resolved else {
                continue;
            };
            self.observe(i, now, read(source), read_drive(source));
        }
    }

    /// Four-state transitions recorded since the watch set was installed:
    /// the cursor a [`Self::read_states`] call made now would return.
    #[inline]
    pub fn state_seq(&self) -> u64 {
        self.state_next_seq
    }

    /// Read four-state transitions newer than `cursor` — the same contract as
    /// [`Self::read_edges`] on the state ring's own sequence space.
    pub fn read_states(&mut self, cursor: u64) -> LogicStateBatch {
        let retained_base = self.state_next_seq - self.states.len() as u64;
        let acknowledge_to = cursor.max(retained_base).min(self.state_next_seq);
        let acknowledged = (acknowledge_to - retained_base) as usize;
        self.states.drain(..acknowledged);
        let base = self.state_next_seq - self.states.len() as u64;
        let start = cursor.max(base).min(self.state_next_seq);
        let skip = (start - base) as usize;
        LogicStateBatch {
            cursor: self.state_next_seq,
            dropped: self.state_dropped,
            edges: self.states.iter().skip(skip).copied().collect(),
        }
    }

    /// Sample every watched channel at engine cycle `now`, recording a
    /// transition for any whose known level changed. `read` maps a resolved
    /// [`LogicSource`] to its level — the direction-aware pad level for a
    /// `Pad` (the same truth as `Peripheral::read_gpio_pad`), the published
    /// wire level for a `Wire`; a `None` read records nothing.
    ///
    /// Caller guarantees this is only invoked when [`is_active`](Self::is_active).
    /// Every call is a real sample — the step loop invokes this at every cycle
    /// boundary while armed, so no transition that persists across a boundary
    /// is ever missed. Re-sampling the same cycle is harmless: capture is
    /// transitions-only, so an unchanged pad records nothing.
    pub fn sample(&mut self, now: u64, read: impl Fn(LogicSource) -> Option<bool>) {
        self.sample_with_drive(now, read, |_| None);
    }

    /// Both push and poll reach this point with a settled boundary stamp.
    /// Only a level change while this chip drives the pad is an output edge.
    fn observe(&mut self, ch: usize, cycle: u64, level: Option<bool>, drive: Option<PadDrive>) {
        let channel = &mut self.channels[ch];
        let changed = level.is_some() && channel.last != level;
        channel.last = level.or(channel.last);
        channel.drive = drive.or(channel.drive);
        if ch >= self.counts.len() {
            // These channels never advance the net scheduler's state cursor
            // or consume space in a marker or instrument ring.
            if changed {
                let trace = self.outputs.as_mut().expect("private GPIO channel");
                match channel.drive {
                    Some(PadDrive::Driven) if trace.edges.len() < LOGIC_RING_CAPACITY => {
                        trace.edges.push(LogicEdge {
                            ch: (ch - self.counts.len()) as u32,
                            cycle,
                            value: level.unwrap(),
                        });
                    }
                    None | Some(PadDrive::Driven | PadDrive::Contention) => trace.truncated = true,
                    Some(PadDrive::HighZ | PadDrive::PullUp | PadDrive::PullDown) => {}
                }
            }
            return;
        }
        if changed {
            self.push_edge(LogicEdge {
                ch: ch as u32,
                cycle,
                value: level.unwrap(),
            });
        }
        self.refresh_state(ch, cycle);
    }

    /// Ingest a drained batch of push events, recording transitions with
    /// poll-identical semantics. `boundary` is the engine cycle at the end of
    /// the just-executed instruction batch (before peripheral tick costs) and
    /// `now` is the current engine cycle (after tick costs) — events stamped
    /// AT the boundary are observed at `now`, exactly where the per-cycle poll
    /// loop samples after charging tick costs.
    ///
    /// Semantics, matching a per-cycle boundary sampler bit for bit:
    /// * events are grouped by finalised cycle (the queue is stamped in
    ///   nondecreasing order by construction);
    /// * within one cycle the LAST reported level per channel wins (a pad
    ///   that toggles and returns within one cycle records nothing);
    /// * a cycle's surviving transitions are emitted in ascending channel
    ///   order.
    pub fn ingest_push(&mut self, events: &[PadEvent], boundary: u64, now: u64) {
        let mut i = 0;
        while i < events.len() {
            let cyc = events[i].cycle;
            let mut j = i + 1;
            while j < events.len() && events[j].cycle == cyc {
                j += 1;
            }
            let stamp = if cyc >= boundary { now } else { cyc };
            for ch in 0..self.channels.len() {
                if !self.channels[ch].push {
                    continue;
                }
                // Net level (and drive) for this channel within the cycle:
                // last write wins.
                let mut level = None;
                let mut drive = None;
                for e in &events[i..j] {
                    if e.ch as usize == ch {
                        level = Some(e.value);
                        if e.drive.is_some() {
                            drive = e.drive;
                        }
                    }
                }
                if level.is_some() {
                    self.observe(ch, stamp, level, drive);
                }
            }
            i = j;
        }
    }

    fn push_edge(&mut self, edge: LogicEdge) {
        if self.ring.len() >= LOGIC_RING_CAPACITY + self.withheld {
            // Evicting an edge the reader already has loses nothing.
            if self.next_seq - self.ring.len() as u64 >= self.read_seq {
                self.dropped += 1;
            }
            self.ring.pop_front();
        }
        if let Some(count) = self.counts.get_mut(edge.ch as usize) {
            *count += 1;
        }
        // Time order, then channel order. A controller that publishes a
        // finished transfer stamps edges in the past, so an edge may belong
        // before ones already here, but never before one a reader has.
        let unread = (self.next_seq - self.read_seq) as usize;
        let at = self.ring.len()
            - self
                .ring
                .iter()
                .rev()
                .take(unread)
                .take_while(|e| (e.cycle, e.ch) > (edge.cycle, edge.ch))
                .count();
        self.ring.insert(at, edge);
        self.next_seq += 1;
    }

    /// Read edges newer than `cursor`. Pass `0` on the first read (right after
    /// `watch`); pass back the returned `cursor` thereafter to acknowledge all
    /// retained edges before it and free their capacity. A stale cursor sees
    /// only the still-retained window; a future cursor is clamped to the newest
    /// recorded edge. Edges lost to capacity overflow are silently skipped —
    /// `dropped` reflects that loss.
    pub fn read_edges(&mut self, cursor: u64) -> LogicEdgeBatch {
        self.read_edges_before(cursor, u64::MAX)
    }

    /// [`read_edges`](Self::read_edges), holding back edges at or after cycle
    /// `horizon`: a transfer still on the wire will publish edges from there,
    /// and a reader is owed them in time order. A backlog above a quarter of
    /// the ring is handed over regardless: late edges beat lost ones.
    pub fn read_edges_before(&mut self, cursor: u64, horizon: u64) -> LogicEdgeBatch {
        let retained_base = self.next_seq - self.ring.len() as u64;
        let acknowledge_to = cursor.max(retained_base).min(self.next_seq);
        let acknowledged = (acknowledge_to - retained_base) as usize;
        self.ring.drain(..acknowledged);

        let base = self.next_seq - self.ring.len() as u64;
        let start = cursor.max(base).min(self.next_seq);
        let skip = (start - base) as usize;
        let unread = self.ring.len() - skip;
        let mut take = self
            .ring
            .range(skip..)
            .take_while(|e| e.cycle < horizon)
            .count();
        if unread - take > LOGIC_RING_CAPACITY / 4 {
            take = unread;
        }
        self.withheld = unread - take;
        let edges: Vec<LogicEdge> = self.ring.range(skip..skip + take).copied().collect();
        let cursor = start + edges.len() as u64;
        self.read_seq = self.read_seq.max(cursor);
        LogicEdgeBatch {
            cursor,
            dropped: self.dropped,
            edges,
        }
    }
}
