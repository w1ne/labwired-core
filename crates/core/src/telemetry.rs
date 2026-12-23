// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Provider-neutral instrument telemetry: the one wire shape every execution
//! provider (the Core machine, a Flex runtime, a Linux node) projects onto so
//! the logic analyzer, oscilloscope, serial monitor, probes and part views read
//! the same stream. Contract and tolerances: `docs/telemetry-contract.md`.
//!
//! Nothing here runs a simulation or knows a part. It projects what a provider
//! already captured (Core: [`LogicEdge`] cycles, [`AnalogTraceBatch`] samples,
//! bus-trace UART bytes) into simulated nanoseconds with graph identity, and
//! compares two projected traces under the contract's ordering rules.

use crate::analog::AnalogTraceBatch;
use crate::bus::bus_trace::BusDir;
use crate::logic_capture::LogicEdge;
use serde::{Deserialize, Serialize};

/// Contract identifier carried by every frame.
pub const CONTRACT: &str = "labwired.telemetry/v1";

/// Canonical graph endpoint. `part` is the `DeviceGraphV3` part ref; it is
/// empty only when a provider knows just a numeric HAL pin (then `pin` is
/// decimal), matching the Flex `PinSample` encoding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PinId {
    pub part: String,
    pub pin: String,
}

impl PinId {
    pub fn new(part: impl Into<String>, pin: impl Into<String>) -> Self {
        Self {
            part: part.into(),
            pin: pin.into(),
        }
    }
}

/// One timed observation at a pin: a digital level, an analog voltage, or
/// both. Same JSON as Flex `flex_abi::contract::PinSample`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinSample {
    pub timestamp_ns: u64,
    pub part: String,
    pub pin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voltage_v: Option<f64>,
}

/// One serial byte on a part's port, stamped on the same clock as pins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialEvent {
    pub timestamp_ns: u64,
    pub part: String,
    pub port: String,
    /// `"tx"` (the part sent it) or `"rx"` (the part received it).
    pub direction: String,
    pub byte: u8,
}

/// One drain of a provider. Events are newer than the previous frame of the
/// same capture and at or before `timestamp_ns`, the simulated time the
/// provider had reached when drained.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TelemetryFrame {
    pub contract: String,
    pub timestamp_ns: u64,
    /// Cumulative observations lost to bounded buffers in this capture.
    pub dropped: u64,
    /// Levels at capture start; non-empty only on a capture's first frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<PinSample>,
    pub samples: Vec<PinSample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serial: Vec<SerialEvent>,
}

/// Simulated cycles to nanoseconds, floored: the Core engine's own conversion
/// (`world::cycles_to_ns`), so a projected edge lands on the nanosecond every
/// Core instrument already shows. `None` when `hz` is 0 or the value overflows.
pub fn cycles_to_ns(cycles: u64, hz: u64) -> Option<u64> {
    let ns = (u128::from(cycles) * 1_000_000_000).checked_div(u128::from(hz))?;
    u64::try_from(ns).ok()
}

/// Core logic edges to pin samples. `channels[ch]` names watch-set channel
/// `ch`. Producer order is kept; [`canonical`] defines comparison order.
pub fn samples_from_logic(edges: &[LogicEdge], channels: &[PinId], hz: u64) -> Vec<PinSample> {
    edges
        .iter()
        .filter_map(|e| {
            let id = channels.get(e.ch as usize)?;
            Some(PinSample {
                timestamp_ns: cycles_to_ns(e.cycle, hz)?,
                part: id.part.clone(),
                pin: id.pin.clone(),
                level: Some(e.value),
                voltage_v: None,
            })
        })
        .collect()
}

/// Core analog samples for the named channels that are pin voltages. Other
/// channels (currents, rpm) are not pin telemetry and are skipped.
pub fn samples_from_analog(batch: &AnalogTraceBatch, pins: &[(&str, PinId)]) -> Vec<PinSample> {
    let columns: Vec<(usize, &PinId)> = pins
        .iter()
        .filter_map(|(name, id)| {
            let col = batch.channels.iter().position(|c| c.name == *name)?;
            (batch.channels[col].unit == "V").then_some((col, id))
        })
        .collect();
    let mut out = Vec::new();
    for sample in &batch.samples {
        for &(col, id) in &columns {
            out.push(PinSample {
                timestamp_ns: sample.time_ns,
                part: id.part.clone(),
                pin: id.pin.clone(),
                level: None,
                voltage_v: sample.values.get(col).map(|v| f64::from(*v)),
            });
        }
    }
    out
}

/// Core bus-trace UART bytes (`BusTrace::uart_bytes_since`) for one part.
pub fn serial_from_bus_trace(
    bytes: &[(u64, u64, String, BusDir, u8)],
    part: &str,
    hz: u64,
) -> Vec<SerialEvent> {
    bytes
        .iter()
        .filter_map(|(_, cycle, port, dir, byte)| {
            Some(SerialEvent {
                timestamp_ns: cycles_to_ns(*cycle, hz)?,
                part: part.to_string(),
                port: port.clone(),
                direction: match dir {
                    BusDir::Tx => "tx",
                    BusDir::Rx => "rx",
                }
                .to_string(),
                byte: *byte,
            })
        })
        .collect()
}

/// Bus-trace events lost before a reader's cursor `after`, given
/// `BusTrace::evicted()`. The ring is shared by every bus, so this counts
/// conservatively; add it to `dropped` so lost serial bytes fail loudly.
pub fn bus_trace_lost(evicted: u64, after: u64) -> u64 {
    evicted.saturating_sub(after)
}

/// Comparison order. Events at the same nanosecond on DIFFERENT pins have no
/// observable order and are sorted by identity; events on the SAME pin at the
/// same nanosecond keep producer order (a zero-width glitch stays visible).
pub fn canonical(samples: &[PinSample]) -> Vec<PinSample> {
    let mut out = samples.to_vec();
    out.sort_by(|a, b| (a.timestamp_ns, &a.part, &a.pin).cmp(&(b.timestamp_ns, &b.part, &b.pin)));
    out
}

/// Serial comparison order: by time, then (part, port, direction); bytes of
/// one stream at the same nanosecond keep producer order.
fn canonical_serial(events: &[SerialEvent]) -> Vec<SerialEvent> {
    let mut out = events.to_vec();
    out.sort_by(|a, b| {
        (a.timestamp_ns, &a.part, &a.port, &a.direction).cmp(&(
            b.timestamp_ns,
            &b.part,
            &b.port,
            &b.direction,
        ))
    });
    out
}

/// Physical-quantity tolerance. Time, identity, levels and serial bytes are
/// always exact; only voltages get a band: `|a-b| <= abs_v + rel * |ref|`.
#[derive(Debug, Clone, Copy)]
pub struct Tolerance {
    pub voltage_abs_v: f64,
    pub voltage_rel: f64,
}

impl Default for Tolerance {
    /// 1 mV absolute (covers integer-millivolt providers and f32 storage)
    /// plus 0.1 % relative (solver step differences at the same timestamp).
    fn default() -> Self {
        Self {
            voltage_abs_v: 1e-3,
            voltage_rel: 1e-3,
        }
    }
}

/// Structural checks every producer frame must pass before any comparison.
pub fn validate(frame: &TelemetryFrame) -> Result<(), String> {
    if frame.contract != CONTRACT {
        return Err(format!(
            "contract {:?}, expected {CONTRACT}",
            frame.contract
        ));
    }
    let mut previous = 0;
    for (i, s) in frame.samples.iter().enumerate() {
        if s.timestamp_ns < previous || s.timestamp_ns > frame.timestamp_ns {
            return Err(format!("sample {i} is not time ordered within the frame"));
        }
        if s.pin.is_empty() || (s.part.is_empty() && s.pin.parse::<u32>().is_err()) {
            return Err(format!("sample {i} has no graph part/pin"));
        }
        if s.level.is_none() && s.voltage_v.is_none_or(|v| !v.is_finite()) {
            return Err(format!("sample {i} carries no level or finite voltage"));
        }
        previous = s.timestamp_ns;
    }
    let mut previous = 0;
    for (i, e) in frame.serial.iter().enumerate() {
        if e.timestamp_ns < previous || e.timestamp_ns > frame.timestamp_ns {
            return Err(format!(
                "serial event {i} is not time ordered within the frame"
            ));
        }
        previous = e.timestamp_ns;
    }
    Ok(())
}

/// Compare a candidate trace against a reference trace of the same run. Both
/// are frames concatenated in drain order (see [`concat`]). Returns the first
/// divergence. A lossy capture (`dropped > 0`) cannot prove parity.
pub fn compare(
    reference: &TelemetryFrame,
    candidate: &TelemetryFrame,
    tol: Tolerance,
) -> Result<(), String> {
    validate(reference).map_err(|e| format!("reference: {e}"))?;
    validate(candidate).map_err(|e| format!("candidate: {e}"))?;
    if reference.dropped != 0 || candidate.dropped != 0 {
        return Err(format!(
            "lossy capture: reference dropped {}, candidate dropped {}",
            reference.dropped, candidate.dropped
        ));
    }
    if reference.timestamp_ns != candidate.timestamp_ns {
        return Err(format!(
            "run ends at {} ns in the reference, {} ns in the candidate",
            reference.timestamp_ns, candidate.timestamp_ns
        ));
    }
    if canonical(&reference.initial) != canonical(&candidate.initial) {
        return Err(format!(
            "initial levels: reference {:?}, candidate {:?}",
            reference.initial, candidate.initial
        ));
    }
    let (r, c) = (canonical(&reference.samples), canonical(&candidate.samples));
    for (i, (a, b)) in r.iter().zip(&c).enumerate() {
        let same = a.timestamp_ns == b.timestamp_ns
            && a.part == b.part
            && a.pin == b.pin
            && a.level == b.level
            && match (a.voltage_v, b.voltage_v) {
                (None, None) => true,
                (Some(x), Some(y)) => {
                    (x - y).abs() <= tol.voltage_abs_v + tol.voltage_rel * x.abs()
                }
                _ => false,
            };
        if !same {
            return Err(format!("sample {i}: reference {a:?}, candidate {b:?}"));
        }
    }
    if r.len() != c.len() {
        return Err(format!(
            "{} reference samples, {} candidate samples",
            r.len(),
            c.len()
        ));
    }
    let (r, c) = (
        canonical_serial(&reference.serial),
        canonical_serial(&candidate.serial),
    );
    if r != c {
        let i = r
            .iter()
            .zip(&c)
            .position(|(a, b)| a != b)
            .unwrap_or(r.len().min(c.len()));
        return Err(format!(
            "serial event {i}: reference {:?}, candidate {:?}",
            r.get(i),
            c.get(i)
        ));
    }
    Ok(())
}

/// Join consecutive drains of one capture into one trace. Rejects a frame
/// whose time goes backwards: batching may never reorder events.
pub fn concat(frames: &[TelemetryFrame]) -> Result<TelemetryFrame, String> {
    let mut out = TelemetryFrame {
        contract: CONTRACT.into(),
        ..TelemetryFrame::default()
    };
    for (i, f) in frames.iter().enumerate() {
        validate(f).map_err(|e| format!("frame {i}: {e}"))?;
        if f.timestamp_ns < out.timestamp_ns
            || f.samples
                .first()
                .is_some_and(|s| s.timestamp_ns < out.timestamp_ns)
            || f.serial
                .first()
                .is_some_and(|e| e.timestamp_ns < out.timestamp_ns)
        {
            return Err(format!("frame {i} goes back in time"));
        }
        if i == 0 {
            out.initial = f.initial.clone();
        }
        out.timestamp_ns = f.timestamp_ns;
        out.dropped = f.dropped;
        out.samples.extend(f.samples.iter().cloned());
        out.serial.extend(f.serial.iter().cloned());
    }
    Ok(out)
}
