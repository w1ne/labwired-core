// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Export a co-simulation analog waveform (`Machine::analog_trace_snapshot`)
//! to a file. This includes trace channels attached by external adapters such
//! as ngspice as well as the in-core analog engine:
//!
//! - `.csv` — `time_ns,<channel>...`, one row per co-simulation step. Plots
//!   anywhere, diffs in CI, and is what the validation matrix compares.
//! - anything else (`.vcd`) — a Value Change Dump with one `real` variable per
//!   channel, so the analog curve opens in GTKWave / PulseView beside the
//!   digital logic capture on the same time axis.
//!
//! Both formats use nanoseconds, the engine's own unit, so no rounding is
//! introduced between the solver and the file.

use labwired_core::analog::AnalogTraceBatch;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;
use vcd::{TimescaleUnit, VarType};

/// Write `batch` to `path`, picking CSV or VCD from the extension.
pub fn write_analog_trace(batch: &AnalogTraceBatch, path: &Path) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let is_csv = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"));
    if is_csv {
        write_analog_csv(batch, file)
    } else {
        write_analog_vcd(batch, file)
    }
}

/// `time_ns,<channel>...` with one row per sample.
pub fn write_analog_csv<W: Write>(batch: &AnalogTraceBatch, sink: W) -> io::Result<()> {
    batch.write_csv(sink)
}

/// One `real` variable per channel, timestamped in nanoseconds.
pub fn write_analog_vcd<W: Write>(batch: &AnalogTraceBatch, sink: W) -> io::Result<()> {
    let mut writer = vcd::Writer::new(sink);
    writer.timescale(1, TimescaleUnit::NS)?;
    writer.add_module("analog")?;
    let labels = batch.channels.iter().map(|channel| {
        // Carry the unit in the reference so the curve has a meaning.
        format!("{}_{}", channel.name, channel.unit)
    });
    let ids = declare_vcd_channels(&mut writer, labels, VarType::Real, 64)?;
    writer.upscope()?;
    writer.enddefinitions()?;

    let mut previous: Vec<Option<f32>> = vec![None; batch.channels.len()];
    for sample in &batch.samples {
        writer.timestamp(sample.time_ns)?;
        for (index, value) in sample.values.iter().enumerate() {
            // A VCD records changes, not samples: emitting an unchanged value
            // every step would quadruple the file and tell a reader nothing.
            if previous.get(index).copied().flatten() == Some(*value) {
                continue;
            }
            if let Some(id) = ids.get(index) {
                writer.change_real(*id, f64::from(*value))?;
            }
            if let Some(slot) = previous.get_mut(index) {
                *slot = Some(*value);
            }
        }
    }
    Ok(())
}

/// VCD identifiers cannot carry spaces or the `(` `)` of a probe expression.
fn vcd_identifier(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Declare channels with unique references in the current VCD scope.
pub(crate) fn declare_vcd_channels<W: Write>(
    writer: &mut vcd::Writer<W>,
    labels: impl IntoIterator<Item = String>,
    kind: vcd::VarType,
    width: u32,
) -> io::Result<Vec<vcd::IdCode>> {
    let labels: Vec<_> = labels
        .into_iter()
        .map(|label| (vcd_identifier(&label), label))
        .collect();
    // Reserve all normalized labels up front so a suffix cannot take the
    // natural reference of a later channel.
    let mut reserved: HashSet<_> = labels.iter().map(|(name, _)| name.clone()).collect();
    let mut next_suffix = HashMap::new();
    labels
        .into_iter()
        .map(|(name, label)| {
            let suffix = next_suffix.entry(name.clone()).or_insert(1);
            if *suffix == 1 {
                *suffix = 2;
                return writer.add_var(kind, width, &name, None);
            }
            let reference = loop {
                let candidate = format!("{name}_{suffix}");
                *suffix += 1;
                if reserved.insert(candidate.clone()) {
                    break candidate;
                }
            };
            // `$end` can appear in a label and would terminate a VCD comment.
            let label = serde_json::Value::String(label)
                .to_string()
                .replace('$', r"\u0024");
            writer.comment(&format!("{reference} is channel {label}"))?;
            writer.add_var(kind, width, &reference, None)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use labwired_core::analog::{AnalogChannel, AnalogSample};

    #[test]
    fn analog_vcd_disambiguates_references_without_taking_existing_names() {
        let batch = AnalogTraceBatch {
            channels: vec![
                AnalogChannel::volts("probe.end"),
                AnalogChannel::volts("probe$end"),
                AnalogChannel {
                    name: "probe_end".into(),
                    unit: "V_2".into(),
                },
            ],
            samples: vec![AnalogSample {
                cycle: 0,
                time_ns: 0,
                values: vec![1.0, 2.0, 3.0],
            }],
            ..Default::default()
        };
        let mut bytes = Vec::new();
        write_analog_vcd(&batch, &mut bytes).unwrap();

        let mut parser = vcd::Parser::new(bytes.as_slice());
        let header = parser.parse_header().unwrap();
        assert!(header
            .find_scope(&["analog"])
            .unwrap()
            .items
            .contains(&vcd::ScopeItem::Comment(
                r#"probe_end_V_3 is channel "probe\u0024end_V""#.to_owned()
            )));
        let codes = ["probe_end_V", "probe_end_V_3", "probe_end_V_2"]
            .map(|name| header.find_var(&["analog", name]).unwrap().code);
        let changes: Vec<_> = parser
            .map(Result::unwrap)
            .filter_map(|command| match command {
                vcd::Command::ChangeReal(id, value) => Some((id, value)),
                _ => None,
            })
            .collect();
        assert_eq!(
            changes,
            codes.into_iter().zip([1.0, 2.0, 3.0]).collect::<Vec<_>>()
        );
    }
}
