// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Assertions for a Flex run driven by its host instead of a WebAssembly
//! firmware module.
//!
//! A program not compiled to the portable firmware ABI (a Python script in
//! Pyodide or CPython, say) drives a [`FlexRuntime`] through the same port
//! operations the firmware imports call. [`FlexHostChecks::begin`] checks the
//! assertions against the manifest before the first call, as a test script
//! does, and [`FlexHostChecks::finish`] evaluates them with the shared script
//! runner, so a host-driven run reports the same `result.json` as
//! `labwired test`. No `Cpu`, `Machine` or MMIO map exists on this path.

use crate::flex::{FlexRunReport, FlexRuntime};
use crate::flex_script::{
    finish_run, validate_assertion_ports, Executed, FlexResultConfig, FlexStopReason,
    FlexTestResult,
};
use labwired_config::{validate_flex_assertions, FlexAssertion, FlexTestLimits, FLEX_MAX_TIME_NS};
use sha2::{Digest, Sha256};

/// The inputs of a host-driven run as its result names them: the program is
/// both the script and the firmware, and its bytes, when read, are hashed.
pub fn host_config(program: &str, program_bytes: Option<&[u8]>, flex: &str) -> FlexResultConfig {
    FlexResultConfig {
        script: program.into(),
        flex: flex.into(),
        firmware: program.into(),
        firmware_sha256: program_bytes.map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        sequence: Vec::new(),
        limits: FlexTestLimits {
            max_steps: 0,
            max_time_ns: FLEX_MAX_TIME_NS,
        },
    }
}

/// Assertions registered on a runtime before a host-driven program runs.
pub struct FlexHostChecks {
    assertions: Vec<FlexAssertion>,
    tallies: Vec<Option<usize>>,
    run_report: FlexRunReport,
    config: FlexResultConfig,
    /// The first port operation the runtime rejected; see [`Self::record`].
    model_error: Option<String>,
}

impl FlexHostChecks {
    /// Register `assertions` on a runtime that has not advanced yet. `program`
    /// names the program in the result and its bytes are hashed into
    /// `config.firmware_sha256`. An error is a configuration error: an
    /// assertion names a port, channel or device the manifest lacks.
    pub fn begin(
        runtime: &mut FlexRuntime,
        program: &str,
        program_bytes: &[u8],
        flex: &str,
        assertions: Vec<FlexAssertion>,
    ) -> Result<Self, String> {
        if runtime.time_ns() != 0 {
            return Err("checks must be registered before the run advances".into());
        }
        validate_flex_assertions(&assertions, None).map_err(|error| error.to_string())?;
        let tallies = validate_assertion_ports(runtime, &assertions)?;
        Ok(Self {
            run_report: runtime.run_report(),
            assertions,
            tallies,
            config: host_config(program, Some(program_bytes), flex),
            model_error: None,
        })
    }

    /// Pass a port operation's result through, keeping its first error. A
    /// rejected operation (an unknown port, a write to a read port, a console
    /// the manifest lacks) is then the run's `model_error`, as the firmware
    /// runner reports it, even when the program caught the exception.
    pub fn record<T>(&mut self, result: crate::SimResult<T>) -> crate::SimResult<T> {
        if let Err(error) = &result {
            self.model_error.get_or_insert_with(|| error.to_string());
        }
        result
    }

    /// The result of a host run that never registered checks: a
    /// `config_error` that still hands the runtime back.
    pub fn unchecked(runtime: FlexRuntime) -> (FlexTestResult, FlexRuntime) {
        let config = host_config("", None, "");
        let message = "finish_checks needs begin_checks before the run".to_owned();
        (FlexTestResult::config_error(config, message), runtime)
    }

    /// Evaluate the assertions on the run's final state. `program_error` is
    /// how the program ended when it did not return normally: a runtime that
    /// had already failed makes it a `model_error`, anything else (an
    /// uncaught exception) a `firmware_trap`. `host_calls` is reported as
    /// `steps_executed`.
    pub fn finish(
        self,
        runtime: FlexRuntime,
        program_error: Option<String>,
        host_calls: u64,
    ) -> (FlexTestResult, FlexRuntime) {
        let model_error = runtime.failure().map(str::to_owned).or(self.model_error);
        let (stop_reason, message) = match (model_error, program_error) {
            (Some(error), _) => (FlexStopReason::ModelError, Some(error)),
            (None, Some(message)) => (FlexStopReason::FirmwareTrap, Some(message)),
            (None, None) => (FlexStopReason::Completed, None),
        };
        let run = finish_run(
            Executed {
                stop_reason,
                message,
                entry_result: None,
                steps: Vec::new(),
                steps_executed: host_calls,
                runtime,
            },
            self.config,
            Some(self.run_report),
            &self.assertions,
            &self.tallies,
        );
        let runtime = run
            .runtime
            .expect("finish_run keeps the runtime of a run that started");
        (run.result, runtime)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
schema_version: 1
name: host led
ports:
  - {name: led, signal: led, access: write, kind: bool, initial: 0}
cosim_models:
  - id: lamp
    adapter: behavior
    step_ns: 1000
    inputs: { drive: led }
    outputs: { lit: lamp }
    config:
      behavior:
        primitive: gpio_device
        outputs: [lit]
        pin_defaults: { lit: false }
        rules:
          - on: { input: drive }
            do: [{ pin: lit, level: 'input(drive)' }]
console: { name: serial0 }
"#;

    fn checks(runtime: &mut FlexRuntime, yaml: &str) -> Result<FlexHostChecks, String> {
        let assertions: Vec<FlexAssertion> = serde_yaml::from_str(yaml).unwrap();
        FlexHostChecks::begin(runtime, "main.py", b"print(1)", "system.yaml", assertions)
    }

    const ASSERTIONS: &str =
        "- digital_edges: { port: led, count: 2 }\n- console_contains: blink\n";

    #[test]
    fn a_host_driven_blink_passes() {
        let mut runtime = FlexRuntime::from_yaml(MANIFEST).unwrap();
        let led = runtime.port_id("led").unwrap();
        let run = checks(&mut runtime, ASSERTIONS).unwrap();
        for value in [1.0, 0.0] {
            runtime.write(led, value).unwrap();
            runtime.advance_ns_in_pieces(1_000_000).unwrap();
        }
        runtime.console_write(b"blink\n").unwrap();
        let (result, _) = run.finish(runtime, None, 5);
        assert_eq!(result.status, "pass", "{:?}", result.assertions);
        assert_eq!(result.stop_reason, FlexStopReason::Completed);
        assert_eq!(result.time_ns, 2_000_000);
        assert_eq!(result.steps_executed, 5);
        assert_eq!(
            result.config.firmware_sha256.as_deref().map(str::len),
            Some(64)
        );
    }

    #[test]
    fn digital_edges_min_max_range_bounds_the_observed_count() {
        let mut runtime = FlexRuntime::from_yaml(MANIFEST).unwrap();
        let led = runtime.port_id("led").unwrap();
        let run = checks(
            &mut runtime,
            "- digital_edges: { port: led, min: 2 }\n\
             - digital_edges: { port: led, min: 1, max: 2 }\n\
             - digital_edges: { port: led, max: 2 }\n\
             - digital_edges: { port: led, min: 3 }\n\
             - digital_edges: { port: led, max: 1 }\n\
             - digital_edges: { port: led, min: 2, from_ns: 1000000 }\n",
        )
        .unwrap();
        for value in [1.0, 0.0] {
            runtime.write(led, value).unwrap();
            runtime.advance_ns_in_pieces(1_000_000).unwrap();
        }
        let (result, _) = run.finish(runtime, None, 1);
        let passed: Vec<bool> = result.assertions.iter().map(|a| a.passed).collect();
        assert_eq!(passed, [true, true, true, false, false, false]);
        // The observed value is the edge count, as for `count`.
        assert!(result
            .assertions
            .iter()
            .take(5)
            .all(|a| a.observed == Some(2.0)));
        assert_eq!(result.assertions[5].observed, Some(1.0));
    }

    #[test]
    fn a_program_that_raises_is_an_error_and_its_assertions_fail() {
        let mut runtime = FlexRuntime::from_yaml(MANIFEST).unwrap();
        let run = checks(&mut runtime, ASSERTIONS).unwrap();
        runtime.advance_ns_in_pieces(2_000_000).unwrap();
        let (result, _) = run.finish(runtime, Some("NameError: x".into()), 1);
        // A program that raised is an error run, as a trapped firmware is.
        assert_eq!(result.status, "error");
        assert_eq!(result.stop_reason, FlexStopReason::FirmwareTrap);
        assert!(result.assertions.iter().all(|a| !a.passed));
    }

    #[test]
    fn a_rejected_port_operation_is_a_model_error_even_when_caught() {
        let mut runtime = FlexRuntime::from_yaml(MANIFEST).unwrap();
        let mut run = checks(&mut runtime, ASSERTIONS).unwrap();
        assert!(run.record(runtime.port_id("nope")).is_err());
        let (result, _) = run.finish(runtime, None, 1);
        assert_eq!(result.stop_reason, FlexStopReason::ModelError);
        assert!(result.message.unwrap().contains("nope"));
    }

    #[test]
    fn unknown_ports_late_checks_and_entry_results_are_config_errors() {
        let mut runtime = FlexRuntime::from_yaml(MANIFEST).unwrap();
        let error = checks(&mut runtime, "- digital_edges: { port: nope, count: 1 }\n")
            .err()
            .unwrap();
        assert!(error.contains("nope"), "{error}");
        let error = checks(&mut runtime, "- entry_result: { equals: 0 }\n")
            .err()
            .unwrap();
        assert!(error.contains("entry_result"), "{error}");
        runtime.advance_ns_in_pieces(1).unwrap();
        let error = checks(&mut runtime, ASSERTIONS).err().unwrap();
        assert!(error.contains("before the run advances"), "{error}");
    }
}
