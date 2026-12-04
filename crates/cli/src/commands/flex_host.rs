// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! `labwired flex-host`: a Flex run driven by a host program over stdin.
//!
//! A program that is not a portable firmware module (Python on CPython, for
//! a Linux-on-Flex board) sends one JSON request per line and reads one JSON
//! reply per line. The operations are the firmware imports: `port_id`,
//! `read`, `write`, `advance_ns`, `time_ns`, `console_write`, `i2c_bus_id`,
//! `i2c_transfer`, `spi_bus_id`, `spi_transfer`; `finish` ends the run. The
//! assertions are checked with the shared script runner
//! ([`labwired_core::flex_host::FlexHostChecks`]), and the artifacts are the
//! ones `labwired test` writes: `result.json`, `console.log`,
//! `flex-trace.json`. The browser runs the same programs through
//! `WasmFlexRuntime.begin_checks`.

use super::flex_test::{artifact_written, flex_trace_file, write_json};
use crate::{EXIT_ASSERT_FAIL, EXIT_CONFIG_ERROR, EXIT_PASS, EXIT_RUNTIME_ERROR};
use clap::Args;
use labwired_core::flex::FlexRuntime;
use labwired_core::flex_host::{host_config, FlexHostChecks};
use labwired_core::flex_script::{FlexStopReason, FlexTestResult};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args, Debug)]
pub struct FlexHostArgs {
    /// The Flex manifest (`system.yaml`).
    #[arg(long)]
    pub flex: PathBuf,
    /// The host program, named and hashed in the result.
    #[arg(long)]
    pub program: PathBuf,
    /// A YAML list of Flex test-script assertions.
    #[arg(long)]
    pub assertions: Option<PathBuf>,
    /// Where `result.json`, `console.log` and `flex-trace.json` go.
    #[arg(long)]
    pub output_dir: PathBuf,
}

fn arg<'a>(request: &'a Value, key: &str) -> Result<&'a Value, String> {
    request
        .get(key)
        .ok_or_else(|| format!("request needs '{key}'"))
}

fn u(request: &Value, key: &str) -> Result<u64, String> {
    arg(request, key)?
        .as_u64()
        .ok_or_else(|| format!("'{key}' must be a non-negative integer"))
}

/// A port, bus, address or chip select. A value past `u32` is refused, not
/// truncated onto another id.
fn id(request: &Value, key: &str) -> Result<u32, String> {
    u32::try_from(u(request, key)?).map_err(|_| format!("'{key}' is out of range"))
}

fn text<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    arg(request, key)?
        .as_str()
        .ok_or_else(|| format!("'{key}' must be a string"))
}

fn bytes(request: &Value, key: &str) -> Result<Vec<u8>, String> {
    serde_json::from_value(arg(request, key)?.clone())
        .map_err(|_| format!("'{key}' must be a list of byte values"))
}

/// One request against the runtime. Rejections by the runtime are recorded by
/// `checks`, so they are the run's `model_error` even if the program goes on.
fn apply(
    runtime: &mut FlexRuntime,
    checks: &mut FlexHostChecks,
    request: &Value,
) -> Result<Value, String> {
    let sim = |error: labwired_core::SimulationError| error.to_string();
    Ok(match text(request, "op")? {
        "port_id" => json!(checks
            .record(runtime.port_id(text(request, "name")?))
            .map_err(sim)?),
        "i2c_bus_id" => json!(checks
            .record(runtime.i2c_bus_id(text(request, "name")?))
            .map_err(sim)?),
        "spi_bus_id" => json!(checks
            .record(runtime.spi_bus_id(text(request, "name")?))
            .map_err(sim)?),
        "read" => json!(checks
            .record(runtime.read(id(request, "port")?))
            .map_err(sim)?),
        "write" => {
            let value = arg(request, "value")?
                .as_f64()
                .ok_or("'value' must be a number")?;
            checks
                .record(runtime.write(id(request, "port")?, value))
                .map_err(sim)?;
            Value::Null
        }
        "time_ns" => json!(runtime.time_ns()),
        "advance_ns" => {
            let delta = u(request, "ns")?;
            checks
                .record(runtime.advance_ns_in_pieces(delta))
                .map_err(sim)?;
            Value::Null
        }
        "console_write" => {
            let data = text(request, "text")?.as_bytes();
            checks.record(runtime.console_write(data)).map_err(sim)?;
            Value::Null
        }
        "i2c_transfer" => {
            let (bus, address) = (id(request, "bus")?, id(request, "address")?);
            let transfer = checks
                .record(runtime.i2c_transfer(
                    bus,
                    address,
                    &bytes(request, "write")?,
                    u(request, "read_len")? as usize,
                ))
                .map_err(sim)?;
            checks
                .record(runtime.advance_ns_in_pieces(transfer.duration_ns))
                .map_err(sim)?;
            json!([transfer.ack, transfer.read])
        }
        "spi_transfer" => {
            let (bus, cs) = (id(request, "bus")?, id(request, "cs")?);
            let transfer = checks
                .record(runtime.spi_transfer(bus, cs, &bytes(request, "mosi")?))
                .map_err(sim)?;
            checks
                .record(runtime.advance_ns_in_pieces(transfer.duration_ns))
                .map_err(sim)?;
            json!([transfer.selected, transfer.miso])
        }
        other => return Err(format!("unknown operation '{other}'")),
    })
}

/// A run without its evidence on disk cannot pass, as in `labwired test`.
fn exit_for(result: &FlexTestResult, evidence_written: bool) -> ExitCode {
    ExitCode::from(
        match (result.stop_reason, result.status, evidence_written) {
            (FlexStopReason::ConfigError, _, _) => EXIT_CONFIG_ERROR,
            (_, "pass", true) => EXIT_PASS,
            (_, "fail", _) => EXIT_ASSERT_FAIL,
            _ => EXIT_RUNTIME_ERROR,
        },
    )
}

/// Write `result.json`, `console.log` and `flex-trace.json`. Returns false if
/// one of them is missing.
fn write_evidence(output_dir: &Path, result: &FlexTestResult, runtime: &mut FlexRuntime) -> bool {
    if let Err(error) = std::fs::create_dir_all(output_dir) {
        tracing::error!("failed to create Flex output directory {output_dir:?}: {error}");
        return false;
    }
    let mut complete = write_json(&output_dir.join("result.json"), result);
    if let Some(console) = &result.console {
        let path = output_dir.join("console.log");
        complete &= artifact_written(
            "Flex console",
            &path,
            std::fs::write(&path, console.text.as_bytes()),
        );
    }
    complete &= write_json(
        &output_dir.join("flex-trace.json"),
        &flex_trace_file(runtime),
    );
    complete
}

fn begin(args: &FlexHostArgs) -> Result<(FlexRuntime, FlexHostChecks), String> {
    let manifest = std::fs::read_to_string(&args.flex)
        .map_err(|error| format!("failed to read Flex manifest {:?}: {error}", args.flex))?;
    let program = std::fs::read(&args.program)
        .map_err(|error| format!("failed to read program {:?}: {error}", args.program))?;
    let assertions = match &args.assertions {
        Some(path) => serde_yaml::from_str(
            &std::fs::read_to_string(path)
                .map_err(|error| format!("failed to read assertions {path:?}: {error}"))?,
        )
        .map_err(|error| format!("failed to parse assertions {path:?}: {error}"))?,
        None => Vec::new(),
    };
    let base = args.flex.parent().unwrap_or(Path::new("."));
    let mut runtime = FlexRuntime::from_yaml_with_factory(&manifest, |model| {
        labwired_core::cosim::build_cosim_adapter_with_base(model, base)
    })
    .map_err(|error| format!("failed to load Flex manifest {:?}: {error}", args.flex))?;
    let checks = FlexHostChecks::begin(
        &mut runtime,
        &args.program.to_string_lossy(),
        &program,
        &args.flex.to_string_lossy(),
        assertions,
    )?;
    Ok((runtime, checks))
}

fn reply(out: &mut impl Write, value: Value) {
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

pub fn run(args: FlexHostArgs) -> ExitCode {
    let mut out = std::io::stdout().lock();
    let (mut runtime, mut checks) = match begin(&args) {
        Ok(started) => started,
        Err(message) => {
            // As in `labwired test`, a rejected configuration still writes
            // `result.json`, so an earlier run's result does not stay behind.
            // Its console and trace files are not rewritten.
            let program = std::fs::read(&args.program).ok();
            let config = host_config(
                &args.program.to_string_lossy(),
                program.as_deref(),
                &args.flex.to_string_lossy(),
            );
            let result = FlexTestResult::config_error(config, message.clone());
            if std::fs::create_dir_all(&args.output_dir).is_err()
                || !write_json(&args.output_dir.join("result.json"), &result)
            {
                tracing::error!(
                    "failed to write the Flex config error to {:?}",
                    args.output_dir
                );
            }
            reply(&mut out, json!({ "error": message, "config_error": true }));
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    reply(&mut out, json!({ "ok": "ready" }));
    let mut finish: (Option<String>, u64) =
        (Some("the program closed stdin without finish".into()), 0);
    // The first request the protocol refused (bad JSON, an unknown operation,
    // a missing or mistyped argument). Like an uncaught program exception, it
    // ends the run as a `firmware_trap` even when the program ignored the
    // reply, so it cannot pass.
    let mut protocol_error: Option<String> = None;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        // A blank line is not a request and gets no reply.
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                let error = format!("bad request: {error}");
                protocol_error.get_or_insert_with(|| error.clone());
                reply(&mut out, json!({ "error": error }));
                continue;
            }
        };
        if request.get("op").and_then(Value::as_str) == Some("finish") {
            let error = request
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let calls = request.get("calls").and_then(Value::as_u64).unwrap_or(0);
            finish = (error, calls);
            break;
        }
        match apply(&mut runtime, &mut checks, &request) {
            Ok(value) => reply(&mut out, json!({ "ok": value })),
            Err(error) => {
                protocol_error.get_or_insert_with(|| format!("{error} in request {line}"));
                reply(&mut out, json!({ "error": error }));
            }
        }
    }
    let (result, mut runtime) = checks.finish(runtime, protocol_error.or(finish.0), finish.1);
    let evidence_written = write_evidence(&args.output_dir, &result, &mut runtime);
    if evidence_written {
        reply(&mut out, json!({ "ok": { "status": result.status } }));
    } else {
        let error = format!("failed to write the run evidence to {:?}", args.output_dir);
        reply(&mut out, json!({ "error": error, "status": result.status }));
    }
    exit_for(&result, evidence_written)
}
