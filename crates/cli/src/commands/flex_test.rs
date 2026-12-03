// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! `labwired test` for portable Flex projects (`inputs.flex`).
//!
//! The shared runner in `labwired_core::flex_script` executes the script; the
//! browser binding calls the same runner. This file reads the inputs, writes
//! the artifacts, and maps the result to an exit code. Nothing in this path
//! falls back to a target CPU: a script that wants target instructions names
//! `inputs.system`.

use crate::{TestArgs, EXIT_ASSERT_FAIL, EXIT_CONFIG_ERROR, EXIT_PASS, EXIT_RUNTIME_ERROR};
use labwired_config::{FlexAssertion, FlexStep, FlexTestLimits, FlexTestScript};
use labwired_core::flex::{FlexAnalogTraceBatch, FlexDigitalTraceBatch, FlexRuntime};
use labwired_core::flex_console::FlexConsoleCapture;
use labwired_core::flex_i2c::FlexI2cTraceBatch;
use labwired_core::flex_script::{
    run_script_with_factory, FlexResultConfig, FlexScriptRun, FlexStopReason, FlexTestResult,
};
use labwired_core::flex_spi::FlexSpiTraceBatch;
use labwired_core::flex_uart::FlexUartTraceBatch;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub(crate) struct FlexRunOutcome {
    pub exit_code: ExitCode,
    pub firmware_hash: String,
}

/// The existing instruments' capture, in the shape the browser snapshots use.
#[derive(Debug, Serialize)]
pub(crate) struct FlexTraceFile {
    digital: FlexDigitalTraceBatch,
    analog: FlexAnalogTraceBatch,
    /// Every analog channel over the whole run as change points; the scope
    /// ring above keeps only the newest samples.
    analog_series: labwired_core::analog::AnalogSeries,
    /// The transfers of the manifest's I2C buses. Absent without a bus.
    #[serde(skip_serializing_if = "Option::is_none")]
    i2c: Option<FlexI2cTraceBatch>,
    /// The transfers of the manifest's SPI buses. Absent without a bus.
    #[serde(skip_serializing_if = "Option::is_none")]
    spi: Option<FlexSpiTraceBatch>,
    uart: FlexUartTraceBatch,
    /// The manifest console with the time of each write. Absent without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    console: Option<FlexConsoleCapture>,
}

fn unsupported_option_message(args: &TestArgs) -> Option<String> {
    let mut unsupported = Vec::new();
    if args.firmware.is_some() {
        unsupported.push("--firmware");
    }
    if args.system.is_some() {
        unsupported.push("--system");
    }
    if !args.breakpoint.is_empty() {
        unsupported.push("--breakpoint");
    }
    if args.max_cycles.is_some() {
        unsupported.push("--max-cycles");
    }
    if args.max_uart_bytes.is_some() {
        unsupported.push("--max-uart-bytes");
    }
    if args.detect_stuck.is_some() {
        unsupported.push("--detect-stuck");
    }
    if args.max_vcd_bytes.is_some() {
        unsupported.push("--max-vcd-bytes");
    }
    if args.trace || args.trace_max.is_some() {
        unsupported.push("--trace/--trace-max");
    }
    if args.bus_trace_out.is_some() {
        unsupported.push("--bus-trace-out");
    }
    if args.inspect_bytes_max != 0 {
        unsupported.push("--inspect-bytes-max");
    }
    if args.coverage {
        unsupported.push("--coverage");
    }
    if args.rom_boot || args.capture_app_entry.is_some() || args.resume_snapshot.is_some() {
        unsupported.push("--rom-boot/--capture-app-entry/--resume-snapshot");
    }
    if args.run_manifest {
        unsupported.push("--run-manifest");
    }
    if !args.watch_gpio.is_empty() {
        unsupported.push("--watch-gpio");
    }
    (!unsupported.is_empty()).then(|| {
        format!(
            "Flex test scripts do not support {}; these options need the detailed target path (inputs.system or inputs.chip)",
            unsupported.join(", ")
        )
    })
}

/// The directory a script's relative `flex:` and `firmware:` values (and the
/// manifest's own relative `netlist:`/`model:` files) resolve from.
///
/// `Path::parent()` of a bare file name such as `test-enable.yaml` is
/// `Some("")`, not `None`. Joining a relative path to that empty parent leaves
/// a bare name, and an external model then resolves from nothing, so the run
/// stops in configuration with `manifest directory '': No such file or
/// directory`. Treat the empty parent as the working directory, which is what
/// a user typing `--script test-enable.yaml` means.
fn script_base_dir(script: &Path) -> &Path {
    match script.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn resolve_script_path(script: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        script_base_dir(script).join(path)
    }
}

/// The VCD identifier a named port or signal gets in the file. VCD reference
/// names cannot carry spaces, `.`, `(` or a unit symbol such as `°`.
fn vcd_name(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// One VCD for both Flex instruments: the logic-analyzer edges in scope
/// `flex`, the oscilloscope samples in scope `analog`. One file is what a
/// viewer opens to see a firmware command and the circuit response on one
/// time axis; `--analog-trace` still writes the analog-only export.
///
/// The two captures have independent bounded rings, so each carries its own
/// gap into the file: digital channels start as `x` and analog channels have
/// no value until the oldest retained sample when their capture dropped
/// history.
fn write_flex_vcd(
    digital: &FlexDigitalTraceBatch,
    analog: &FlexAnalogTraceBatch,
    end_time_ns: u64,
    path: &Path,
) -> std::io::Result<()> {
    let mut writer = vcd::Writer::new(std::fs::File::create(path)?);
    writer.timescale(1, vcd::TimescaleUnit::NS)?;
    writer.add_module("flex")?;
    let mut ids = Vec::with_capacity(digital.channels.len());
    for channel in &digital.channels {
        // Prefer the firmware-facing port name; internal signals keep their path.
        let name = vcd_name(channel.port_names.first().unwrap_or(&channel.signal));
        ids.push((channel.id, writer.add_wire(1, &name)?));
    }
    writer.upscope()?;
    writer.add_module("analog")?;
    let mut analog_ids = Vec::with_capacity(analog.channels.len());
    for channel in &analog.channels {
        // The unit rides in the name because VCD has nowhere else to put it.
        // Prefer the port name so the file matches the oscilloscope view.
        let name = vcd_name(&format!(
            "{}_{}",
            channel.port_names.first().unwrap_or(&channel.name),
            channel.unit
        ));
        analog_ids.push(writer.add_var(vcd::VarType::Real, 64, &name, None)?);
    }
    writer.upscope()?;
    if digital.dropped > 0 {
        writer.comment(&format!(
            "{} edges dropped by the bounded logic capture; channel levels before the oldest retained edge are unknown",
            digital.dropped
        ))?;
    }
    if analog.dropped > 0 {
        writer.comment(&format!(
            "{} samples dropped by the oscilloscope capture; channel values before the oldest retained sample are unknown",
            analog.dropped
        ))?;
    }
    writer.enddefinitions()?;
    let id_of = |ch: u32| ids.iter().find(|(id, _)| *id == ch).map(|(_, code)| *code);
    writer.timestamp(0)?;
    for channel in &digital.channels {
        if let Some(id) = id_of(channel.id) {
            // `dropped` counts edges the bounded capture evicted, so the level
            // before the oldest retained edge is unknown. Seeding the viewer
            // with the install-time level would draw a flat line through a gap
            // that never existed; start every channel unknown instead and let
            // the first retained edge establish its level.
            let level = if digital.dropped > 0 {
                vcd::Value::X
            } else {
                vcd::Value::from(channel.initial)
            };
            writer.change_scalar(id, level)?;
        }
    }
    let mut previous: Vec<Option<f32>> = vec![None; analog.channels.len()];
    let mut sample_index = 0;
    // A sample at 0 ns is the operating point. Seed it in the t=0 block, but
    // only when the capture holds the start; after a drop the oldest retained
    // sample comes later and stands on its own timestamp.
    if analog.dropped == 0 {
        if let Some(sample) = analog.samples.first() {
            if sample.time_ns == 0 {
                for (index, value) in sample.values.iter().enumerate() {
                    if let Some(id) = analog_ids.get(index) {
                        writer.change_real(*id, f64::from(*value))?;
                    }
                    if let Some(slot) = previous.get_mut(index) {
                        *slot = Some(*value);
                    }
                }
                sample_index = 1;
            }
        }
    }
    let mut edge_index = 0;
    let mut last_time = 0;
    loop {
        let next_edge = digital.edges.get(edge_index).map(|edge| edge.time_ns);
        let next_sample = analog
            .samples
            .get(sample_index)
            .map(|sample| sample.time_ns);
        let time = match (next_edge, next_sample) {
            (None, None) => break,
            (Some(edge), None) => edge,
            (None, Some(sample)) => sample,
            (Some(edge), Some(sample)) => edge.min(sample),
        };
        if last_time != time {
            writer.timestamp(time)?;
            last_time = time;
        }
        while let Some(edge) = digital.edges.get(edge_index) {
            if edge.time_ns != time {
                break;
            }
            if let Some(id) = id_of(edge.ch) {
                writer.change_scalar(id, edge.value != 0)?;
            }
            edge_index += 1;
        }
        while let Some(sample) = analog.samples.get(sample_index) {
            if sample.time_ns != time {
                break;
            }
            for (index, value) in sample.values.iter().enumerate() {
                if previous.get(index).copied().flatten() == Some(*value) {
                    continue;
                }
                if let Some(id) = analog_ids.get(index) {
                    writer.change_real(*id, f64::from(*value))?;
                }
                if let Some(slot) = previous.get_mut(index) {
                    *slot = Some(*value);
                }
            }
            sample_index += 1;
        }
    }
    // Keep the quiet tail visible even when the run produced no changes.
    if end_time_ns > last_time {
        writer.timestamp(end_time_ns)?;
    }
    Ok(())
}

fn write_junit(path: &Path, result: &FlexTestResult, duration: Duration) -> std::io::Result<()> {
    let mut tests = 1_u64;
    let mut failures = 0_u64;
    let mut errors = 0_u64;
    let details = format!(
        "result_schema_version={}\nexecution_path=flex_portable_wasm\nstop_reason={:?}\ntime_ns={}\nsteps_executed={}\nflex={}\nfirmware={}\nscript={}",
        result.result_schema_version,
        result.stop_reason,
        result.time_ns,
        result.steps_executed,
        result.config.flex.display(),
        result.config.firmware.display(),
        result.config.script.display(),
    );
    let mut cases = format!(
        "  <testcase classname=\"labwired\" name=\"run\" time=\"{:.6}\">\n",
        duration.as_secs_f64()
    );
    let message = result.message.as_deref().unwrap_or(&details);
    if result.status == "error" {
        errors += 1;
        cases.push_str(&format!(
            "    <error message=\"{:?}\">{}</error>\n",
            result.stop_reason,
            crate::xml_escape(message)
        ));
    } else if result.stop_reason != FlexStopReason::Completed {
        failures += 1;
        cases.push_str(&format!(
            "    <failure message=\"{:?}\">{}</failure>\n",
            result.stop_reason,
            crate::xml_escape(message)
        ));
    }
    cases.push_str("  </testcase>\n");
    for (index, assertion) in result.assertions.iter().enumerate() {
        tests += 1;
        let name = format!(
            "assertion {}: {}",
            index + 1,
            match &assertion.assertion {
                FlexAssertion::EntryResult(_) => "entry_result".to_owned(),
                FlexAssertion::PortValue(a) => format!("port_value {}", a.port_value.port),
                FlexAssertion::DigitalEdges(a) =>
                    format!("digital_edges {}", a.digital_edges.target()),
                FlexAssertion::AnalogSample(a) => format!(
                    "analog_sample {} at {} ns",
                    a.analog_sample.target(),
                    a.analog_sample.at_ns
                ),
                FlexAssertion::AnalogWindow(a) =>
                    format!("analog_window {}", a.analog_window.target()),
                FlexAssertion::AnalogCrossings(a) => format!(
                    "analog_crossings {} {:?} {}",
                    a.analog_crossings.target(),
                    a.analog_crossings.direction,
                    a.analog_crossings.level
                ),
                FlexAssertion::FinalTime(_) => "final_time_ns".to_owned(),
                FlexAssertion::I2cTransfers(a) => format!("i2c_transfers {}", a.i2c_transfers.bus),
                FlexAssertion::SpiTransfers(a) => format!("spi_transfers {}", a.spi_transfers.bus),
                FlexAssertion::ConsoleContains(_) => "console_contains".to_owned(),
                FlexAssertion::DeviceState(a) => format!(
                    "device_state {}.{}",
                    a.device_state.device, a.device_state.key
                ),
            }
        );
        cases.push_str(&format!(
            "  <testcase classname=\"labwired\" name=\"{}\" time=\"0.000000\">\n",
            crate::xml_escape(&name)
        ));
        if !assertion.passed {
            failures += 1;
            cases.push_str(&format!(
                "    <failure message=\"assertion failed\">{}</failure>\n",
                crate::xml_escape(&format!(
                    "{name}\nobserved={:?}\nobserved_max={:?}\nobserved_times_ns={:?}\n\n{details}",
                    assertion.observed, assertion.observed_max, assertion.observed_times_ns
                ))
            ));
        }
        cases.push_str("  </testcase>\n");
    }
    std::fs::write(
        path,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"labwired\" tests=\"{tests}\" failures=\"{failures}\" errors=\"{errors}\" time=\"{:.6}\">\n{cases}\n</testsuite>\n",
            duration.as_secs_f64(),
        ),
    )
}

fn artifact_written(kind: &str, path: &Path, result: std::io::Result<()>) -> bool {
    if let Err(error) = result {
        tracing::error!("failed to write {kind} {path:?}: {error}");
        return false;
    }
    true
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> bool {
    let written = std::fs::File::create(path)
        .and_then(|file| serde_json::to_writer_pretty(file, value).map_err(Into::into));
    artifact_written("Flex artifact", path, written)
}

fn write_artifacts(
    args: &TestArgs,
    result: &FlexTestResult,
    runtime: Option<&mut FlexRuntime>,
    duration: Duration,
) -> bool {
    // Export independent artifacts even after one destination fails.
    let mut complete = true;
    let mut junit_paths: Vec<PathBuf> = args.junit.iter().cloned().collect();
    let mut trace_path = None;
    if let Some(output_dir) = &args.output_dir {
        match std::fs::create_dir_all(output_dir) {
            Ok(()) => {
                complete &= write_json(&output_dir.join("result.json"), result);
                if let Some(console) = &result.console {
                    let path = output_dir.join("console.log");
                    complete &= artifact_written(
                        "Flex console",
                        &path,
                        std::fs::write(&path, console.text.as_bytes()),
                    );
                }
                junit_paths.push(output_dir.join("junit.xml"));
                trace_path = Some(output_dir.join("flex-trace.json"));
            }
            Err(error) => {
                tracing::error!("failed to create Flex output directory {output_dir:?}: {error}");
                complete = false;
            }
        }
    }
    for path in junit_paths {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        complete &= artifact_written("Flex JUnit", &path, write_junit(&path, result, duration));
    }
    let Some(runtime) = runtime else {
        return complete;
    };
    if let Some(path) = &args.analog_trace {
        let batch = runtime.analog_engine_trace(0);
        complete &= artifact_written(
            "analog trace",
            path,
            crate::analog_trace::write_analog_trace(&batch, path),
        );
    }
    let digital = runtime.digital_trace_snapshot(0);
    if let Some(path) = &args.vcd {
        let analog = runtime.analog_trace_snapshot(0);
        complete &= artifact_written(
            "Flex VCD",
            path,
            write_flex_vcd(&digital, &analog, result.time_ns, path),
        );
    }
    if let Some(path) = trace_path {
        complete &= write_json(&path, &flex_trace_file_with(runtime, digital));
    }
    complete
}

/// `flex-trace.json` of a runtime: every instrument from the start of the run.
pub(crate) fn flex_trace_file(runtime: &mut FlexRuntime) -> FlexTraceFile {
    let digital = runtime.digital_trace_snapshot(0);
    flex_trace_file_with(runtime, digital)
}

fn flex_trace_file_with(runtime: &FlexRuntime, digital: FlexDigitalTraceBatch) -> FlexTraceFile {
    FlexTraceFile {
        digital,
        analog: runtime.analog_trace_snapshot(0),
        analog_series: runtime.analog_series(),
        i2c: Some(runtime.i2c_trace_snapshot(0)).filter(|i2c| !i2c.buses.is_empty()),
        spi: Some(runtime.spi_trace_snapshot(0)).filter(|spi| !spi.buses.is_empty()),
        uart: runtime.uart_trace_snapshot(0),
        console: runtime.console_capture(),
    }
}

pub(crate) fn run_flex_test(
    args: &TestArgs,
    script: FlexTestScript,
    part_packs: &labwired_core::plugin::PartPackRegistry,
) -> FlexRunOutcome {
    let started = Instant::now();
    let flex_path = resolve_script_path(&args.script, &script.inputs.flex);
    let firmware_path = resolve_script_path(&args.script, &script.inputs.firmware);
    let max_steps = args.max_steps.unwrap_or(script.limits.max_steps);
    let mut config = FlexResultConfig {
        script: args.script.clone(),
        flex: flex_path.clone(),
        firmware: firmware_path.clone(),
        firmware_sha256: None,
        sequence: script.steps(),
        limits: FlexTestLimits {
            max_steps,
            max_time_ns: script.limits.max_time_ns,
        },
    };

    // Each failure to read an input is a configuration error with its own
    // message.
    let inputs = (|| -> Result<(String, Vec<u8>), String> {
        if let Some(message) = unsupported_option_message(args) {
            return Err(message);
        }
        if max_steps == 0 {
            return Err("--max-steps must be > 0".to_owned());
        }
        let firmware = std::fs::read(&firmware_path)
            .map_err(|error| format!("failed to read Flex firmware {firmware_path:?}: {error}"))?;
        config.firmware_sha256 = Some(format!("{:x}", Sha256::digest(&firmware)));
        let manifest = std::fs::read_to_string(&flex_path)
            .map_err(|error| format!("failed to read Flex manifest {flex_path:?}: {error}"))?;
        Ok((manifest, firmware))
    })();
    let FlexScriptRun {
        result,
        mut runtime,
    } = match inputs {
        Ok((source, firmware)) => {
            let prepared = (|| -> Result<String, String> {
                let mut manifest = serde_yaml::from_str::<labwired_config::FlexManifest>(&source)
                    .map_err(|error| {
                    format!("failed to parse Flex manifest {flex_path:?}: {error}")
                })?;
                part_packs
                    .add_to_flex_manifest(&mut manifest)
                    .map_err(|error| format!("invalid plugin part packs: {error:#}"))?;
                // With no plugin content, the run report should pin the input file's bytes.
                if part_packs.is_empty() {
                    return Ok(source);
                }
                serde_yaml::to_string(&manifest).map_err(|error| {
                    format!("failed to serialize Flex manifest with plugin packs: {error}")
                })
            })();
            match prepared {
                Ok(manifest) => {
                    // A relative co-sim `netlist:`/`model:` resolves from the
                    // manifest's directory, not the working directory. A bare
                    // `flex: system.yaml` means the working directory.
                    let flex_dir = script_base_dir(&flex_path);
                    run_script_with_factory(&script, config, &manifest, &firmware, |model| {
                        labwired_core::cosim::build_cosim_adapter_with_base(model, flex_dir)
                    })
                }
                Err(message) => FlexScriptRun {
                    result: FlexTestResult::config_error(config, message),
                    runtime: None,
                },
            }
        }
        Err(message) => FlexScriptRun {
            result: FlexTestResult::config_error(config, message),
            runtime: None,
        },
    };
    let firmware_hash = result.config.firmware_sha256.clone().unwrap_or_default();

    let duration = started.elapsed();
    let exports_complete = write_artifacts(args, &result, runtime.as_mut(), duration);
    let exit = match (result.stop_reason, result.status, exports_complete) {
        (FlexStopReason::ConfigError, _, _) => EXIT_CONFIG_ERROR,
        (_, "pass", true) => EXIT_PASS,
        (_, "fail", _) => EXIT_ASSERT_FAIL,
        _ => EXIT_RUNTIME_ERROR,
    };

    println!(
        "Flex portable run (no target CPU emulated): status={} stop_reason={:?} time_ns={} steps_executed={}",
        result.status, result.stop_reason, result.time_ns, result.steps_executed
    );
    if let Some(message) = &result.message {
        eprintln!("{message}");
    }
    for (index, step) in result.steps.iter().enumerate() {
        let Some(time_ns) = step.time_ns else {
            println!("  step {index}: not reached");
            continue;
        };
        match &step.step {
            FlexStep::Call(call) if step.suspended => println!(
                "  step {index}: {}() suspended at {time_ns} ns",
                call.call.export
            ),
            FlexStep::Resume(_) if step.suspended => {
                println!("  step {index}: resumed, suspended again at {time_ns} ns")
            }
            FlexStep::Resume(_) => println!(
                "  step {index}: resumed, returned {:?} at {time_ns} ns",
                step.result
            ),
            FlexStep::Call(call) => println!(
                "  step {index}: {}() returned {:?} after {}/{} calls at {time_ns} ns",
                call.call.export, step.result, step.completed, call.call.repeat
            ),
            FlexStep::Set(set) => println!(
                "  step {index}: set {} = {} ({}) at {time_ns} ns",
                set.set.port,
                set.set.value,
                if step.completed == 1 {
                    "accepted"
                } else {
                    "rejected"
                }
            ),
        }
    }
    for assertion in &result.assertions {
        println!(
            "  [{}] {} observed={:?}{}",
            if assertion.passed { "PASS" } else { "FAIL" },
            serde_json::to_string(&assertion.assertion).unwrap_or_default(),
            assertion.observed,
            assertion
                .observed_times_ns
                .as_ref()
                .map(|times| {
                    // A long run can list thousands of edge times; result.json has them.
                    let shown = &times[..times.len().min(16)];
                    let more = if shown.len() < times.len() || assertion.observed_times_truncated {
                        " ..."
                    } else {
                        ""
                    };
                    format!(" at_ns={shown:?}{more}")
                })
                .unwrap_or_default()
        );
    }
    if let Some(report) = &result.run_report {
        println!(
            "scope: {} assumptions, {} unsupported checks; full-board coverage and chip parity are {}",
            report.assumptions.len(),
            report.unsupported_checks.len(),
            report.execution_scope.chip_parity
        );
        if report.assumptions.is_empty() {
            println!("  assumptions: none declared");
        } else {
            for assumption in &report.assumptions {
                println!("  assumption: {assumption}");
            }
        }
        if report.unsupported_checks.is_empty() {
            println!("  unsupported checks: none declared");
        } else {
            for check in &report.unsupported_checks {
                println!("  unsupported check: {check}");
            }
        }
    }

    FlexRunOutcome {
        exit_code: ExitCode::from(exit),
        firmware_hash,
    }
}
