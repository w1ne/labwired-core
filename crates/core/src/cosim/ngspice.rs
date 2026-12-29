// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! `adapter: ngspice` — one manifest contract, two solver hosts.
//!
//! The browser engine hands each boundary to a JavaScript callback that owns an
//! ngspice WASM instance (`labwired-wasm`'s `ngspice` module). A native build
//! has no such callback, so [`build_native_adapter`] spawns the ngspice host in
//! `tools/cosim/labwired_ngspice.py` (embedded in this crate) and exchanges the
//! same boundaries over the existing `external_process` JSONL transport.
//!
//! Shared by both hosts, and kept here so they cannot drift:
//! - [`request_json`] / [`parse_response`]: the exchange frames,
//! - [`require_outputs`]: every declared output must come back,
//! - [`NgspiceTrace`]: which outputs reach the oscilloscope ring, in volts.
//!
//! The native host additionally takes a validated [`NgspiceModelSpec`]: the
//! same `config.input_sources` / `config.output_nodes` / `config.trace_volts`
//! keys the browser runtime reads, checked before any process starts.
//! `config.input_ranges` is checked by [`NgspiceInputLatch`], which both hosts
//! build, so a deck that is only valid over a declared input domain stops on
//! either host instead of extrapolating.
//!
//! Confinement of the native host, as in the browser: `model:` must name a
//! file inside the manifest directory; the netlist may not contain `.control`,
//! `.include`, `.inc` or `.lib` (no shell commands, no other file reads); the
//! validated text goes to the host in its spec, so the host reads no path; and
//! Python runs isolated (`-I`), so no module from the working directory,
//! `PYTHONPATH` or the user site directory loads into it.
//!
//! Neither host can capture or restore solver state: snapshot/restore is
//! refused for an ngspice session, not approximated.

use crate::cosim::{
    AnalogChannel, AnalogTraceHandle, CosimAdapter, CosimSignalValue, CosimSignals, CosimSourcePin,
    CosimStep, CosimStepResult, ExternalProcessCosimAdapter, ExternalProcessCosimOptions,
    SignalPath,
};
use crate::{SimResult, SimulationError};
use labwired_config::CosimModelConfig;
use serde_json::{json, Value};
use serde_yaml::Value as Yaml;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The native ngspice host, run as `python3 -I -c <source> --bridge-spec -`.
const NATIVE_HOST_SOURCE: &str = include_str!("../../../../tools/cosim/labwired_ngspice.py");

/// Netlist limits shared with the browser runtime (`MAX_BROWSER_SPICE_NETLIST_*`).
pub const MAX_NETLIST_BYTES: usize = 256 * 1024;
pub const MAX_NETLIST_LINES: usize = 1024;

/// The interpreter of the native host.
pub const NATIVE_HOST_PROGRAM: &str = "python3";

/// The native host's arguments for `--bridge-spec`. Pass `-` to read
/// [`NgspiceModelSpec::host_json`] from the first line of stdin, or pass the
/// JSON inline. `-I` isolates the interpreter from working-directory and user
/// site modules and ignores `PYTHONPATH`.
pub fn native_host_args(spec: &str) -> [&str; 5] {
    ["-I", "-c", NATIVE_HOST_SOURCE, "--bridge-spec", spec]
}

/// One native exchange may include libngspice start-up and netlist parsing.
const NATIVE_STEP_TIMEOUT: Duration = Duration::from_secs(20);

/// Serialize one boundary as the ngspice exchange request.
pub fn request_json(model_id: &str, step: &CosimStep) -> Result<String, String> {
    let mut inputs = serde_json::Map::new();
    for (name, value) in &step.inputs {
        let number = match value {
            CosimSignalValue::I64(value) => *value as f64,
            CosimSignalValue::F64(value) if value.is_finite() => *value,
            CosimSignalValue::Bool(value) => {
                inputs.insert(name.clone(), json!(value));
                continue;
            }
            CosimSignalValue::Text(_) => {
                return Err(format!(
                    "co-sim model '{}' ngspice callback input '{}' must be numeric or boolean",
                    model_id, name
                ));
            }
            CosimSignalValue::F64(_) => {
                return Err(format!(
                    "co-sim model '{}' ngspice callback input '{}' must be finite",
                    model_id, name
                ));
            }
        };
        inputs.insert(name.clone(), json!(number));
    }
    serde_json::to_string(&json!({
        "model_id": model_id,
        "time_ns": step.time_ns,
        "dt_ns": step.dt_ns,
        "inputs": inputs,
    }))
    .map_err(|error| {
        format!(
            "co-sim model '{}' ngspice callback request could not be serialized: {error}",
            model_id
        )
    })
}

/// Parse an exchange response: a JSON object of finite numbers and booleans.
pub fn parse_response(model_id: &str, response: &str) -> Result<CosimStepResult, String> {
    let value: Value = serde_json::from_str(response).map_err(|error| {
        format!(
            "co-sim model '{}' ngspice callback returned invalid JSON: {error}",
            model_id
        )
    })?;
    let object = value.as_object().ok_or_else(|| {
        format!(
            "co-sim model '{}' ngspice callback response must be a JSON object",
            model_id
        )
    })?;
    let mut outputs = CosimSignals::new();
    for (name, value) in object {
        outputs.insert(name.clone(), output_value(model_id, name, value)?);
    }
    Ok(CosimStepResult { outputs })
}

fn output_value(model_id: &str, name: &str, value: &Value) -> Result<CosimSignalValue, String> {
    if let Some(level) = value.as_bool() {
        return Ok(CosimSignalValue::Bool(level));
    }
    value
        .as_f64()
        .filter(|number| number.is_finite())
        .map(CosimSignalValue::F64)
        .ok_or_else(|| {
            format!(
                "co-sim model '{}' ngspice callback output '{}' must be a finite number or boolean",
                model_id, name
            )
        })
}

/// Fail when the solver omitted a declared output.
pub fn require_outputs(
    model_id: &str,
    result: &CosimStepResult,
    expected: &[String],
) -> Result<(), String> {
    for name in expected {
        if !result.outputs.contains_key(name) {
            return Err(format!(
                "co-sim model {model_id} ngspice callback omitted output {name}"
            ));
        }
    }
    Ok(())
}

/// Every output the solver must return: the routed outputs plus the
/// scope-only names listed in `config.trace_volts`.
pub fn expected_outputs(config: &CosimModelConfig) -> Vec<String> {
    let mut names: Vec<_> = config.outputs.keys().cloned().collect();
    names.extend(NgspiceTrace::new(config).names);
    names.sort();
    names.dedup();
    names
}

/// `config.input_sampling` of an `adapter: ngspice` model: which inputs the
/// solver integrates the interval ending at `time_ns` with. Applied here, in
/// front of either host, so the browser exchange and the native host receive
/// the same frames.
///
/// - `current_boundary` (default): the inputs routed at this boundary, held
///   over the whole interval that ends at it.
/// - `previous_boundary`: the inputs latched at the previous boundary, as the
///   analog adapter's mode of the same name. An input written mid-interval
///   reaches the circuit from the next boundary on. Requires the runner's
///   `(time_ns = 0, dt_ns = 0)` initialization step first: Flex sends it, a
///   machine session does not, so [`machine_sampling_refusal`] refuses it there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NgspiceInputSampling {
    #[default]
    CurrentBoundary,
    PreviousBoundary,
}

impl NgspiceInputSampling {
    pub fn from_config(config: &CosimModelConfig) -> Result<Self, String> {
        match config.config.get("input_sampling") {
            None => Ok(Self::CurrentBoundary),
            Some(Yaml::String(value)) if value == "current_boundary" => Ok(Self::CurrentBoundary),
            Some(Yaml::String(value)) if value == "previous_boundary" => {
                Ok(Self::PreviousBoundary)
            }
            Some(_) => Err(format!(
                "ngspice model '{}' config.input_sampling must be `current_boundary` or `previous_boundary`",
                config.id
            )),
        }
    }
}

/// Why a machine co-simulation session must not run `config`: a machine
/// session sends no `(time_ns = 0, dt_ns = 0)` initialization step, so
/// `previous_boundary` sampling would fail at the first boundary. Flex primes
/// its models and accepts it. `None` for any other model.
pub fn machine_sampling_refusal(config: &CosimModelConfig) -> Option<String> {
    (config.adapter == labwired_config::CosimAdapter::Ngspice
        && matches!(
            NgspiceInputSampling::from_config(config),
            Ok(NgspiceInputSampling::PreviousBoundary)
        ))
    .then(|| {
        format!(
            "ngspice model '{}' config.input_sampling: previous_boundary needs the (time_ns = 0, dt_ns = 0) initialization step, which only Flex sends; use current_boundary in a machine manifest",
            config.id
        )
    })
}

/// One `config.input_ranges` entry: the declared numeric domain of an input.
///
/// A deck is only an electrical model over the range its parameters were
/// extracted from. A photoresistor law read off a datasheet's 1-100 lx row, or
/// a beta curve read off one temperature column, extrapolates silently outside
/// it. The in-core analog engine refuses such a value (its `min_lux`/`max_lux`
/// say so); this entry gives an `adapter: ngspice` deck the same explicit stop
/// instead of a plausible-looking voltage. Bounds are inclusive.
#[derive(Debug, Clone, PartialEq)]
pub struct NgspiceInputRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Printed in the error and the run report; not converted, not compared.
    pub unit: Option<String>,
}

impl NgspiceInputRange {
    /// `1..100 lx`, `>= 1 lx` or `<= 100 lx`.
    fn render(&self) -> String {
        let bounds = match (self.min, self.max) {
            (Some(min), Some(max)) => format!("{min}..{max}"),
            (Some(min), None) => format!(">= {min}"),
            (None, Some(max)) => format!("<= {max}"),
            // Rejected at parse time; kept total for the type.
            (None, None) => "declared".to_string(),
        };
        match &self.unit {
            Some(unit) => format!("{bounds} {unit}"),
            None => bounds,
        }
    }
}

/// Every `config.input_ranges` entry of a model, validated against its routes.
fn input_ranges_from_config(
    config: &CosimModelConfig,
) -> Result<BTreeMap<String, NgspiceInputRange>, String> {
    let fail = |message: String| format!("ngspice model '{}' {message}", config.id);
    let Some(entries) = mapping(config, "input_ranges")? else {
        return Ok(BTreeMap::new());
    };
    let mut ranges = BTreeMap::new();
    for (name, entry) in entries {
        let name = name
            .as_str()
            .ok_or_else(|| fail("config.input_ranges keys must be declared input names".into()))?;
        let route = config.inputs.get(name).ok_or_else(|| {
            fail(format!(
                "config.input_ranges.{name} has no matching declared route"
            ))
        })?;
        if is_logic_route(route) {
            return Err(fail(format!(
                "config.input_ranges.{name} applies to a logic input; declare a numeric route"
            )));
        }
        let entry = entry
            .as_mapping()
            .ok_or_else(|| fail(format!("config.input_ranges.{name} must be a mapping")))?;
        if let Some(unknown) = entry
            .keys()
            .filter_map(Yaml::as_str)
            .find(|key| !matches!(*key, "min" | "max" | "unit"))
        {
            return Err(fail(format!(
                "config.input_ranges.{name}.{unknown} is not a range key (min, max, unit)"
            )));
        }
        let bound = |key: &str| -> Result<Option<f64>, String> {
            match entry.get(key) {
                None => Ok(None),
                Some(value) => value
                    .as_f64()
                    .filter(|value| value.is_finite())
                    .map(Some)
                    .ok_or_else(|| {
                        fail(format!(
                            "config.input_ranges.{name}.{key} must be a finite number"
                        ))
                    }),
            }
        };
        let (min, max) = (bound("min")?, bound("max")?);
        if min.is_none() && max.is_none() {
            return Err(fail(format!(
                "config.input_ranges.{name} needs min, max or both"
            )));
        }
        if let (Some(min), Some(max)) = (min, max) {
            if min > max {
                return Err(fail(format!(
                    "config.input_ranges.{name} min {min} is greater than max {max}"
                )));
            }
        }
        let unit = match entry.get("unit") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .map(str::trim)
                    .filter(|unit| !unit.is_empty() && unit.chars().count() <= 16)
                    .ok_or_else(|| {
                        fail(format!(
                            "config.input_ranges.{name}.unit must be 1-16 visible characters"
                        ))
                    })?
                    .to_string(),
            ),
        };
        ranges.insert(name.to_string(), NgspiceInputRange { min, max, unit });
    }
    Ok(ranges)
}

/// Refuse a boundary whose input leaves the model's declared domain. Values
/// absent from `inputs` are left to the host's `default_value`; non-finite
/// numbers keep [`request_json`]'s own message.
fn check_input_ranges(
    model_id: &str,
    ranges: &BTreeMap<String, NgspiceInputRange>,
    inputs: &CosimSignals,
) -> Result<(), String> {
    for (name, range) in ranges {
        let Some(value) = inputs.get(name) else {
            continue;
        };
        let number = match value {
            CosimSignalValue::I64(value) => *value as f64,
            CosimSignalValue::F64(value) => *value,
            CosimSignalValue::Bool(_) | CosimSignalValue::Text(_) => {
                return Err(format!(
                    "ngspice model '{model_id}' input '{name}' is not a number; config.input_ranges declares a numeric domain"
                ))
            }
        };
        if !number.is_finite() {
            continue;
        }
        let below = range.min.is_some_and(|min| number < min);
        let above = range.max.is_some_and(|max| number > max);
        if below || above {
            return Err(format!(
                "ngspice model '{model_id}' input '{name}' is {number}, outside the declared {} range",
                range.render()
            ));
        }
    }
    Ok(())
}

/// Rewrites each boundary's inputs by [`NgspiceInputSampling`], then refuses a
/// value outside the model's declared [`NgspiceInputRange`] domain.
pub struct NgspiceInputLatch {
    model_id: String,
    sampling: NgspiceInputSampling,
    ranges: BTreeMap<String, NgspiceInputRange>,
    held: Option<CosimSignals>,
}

impl NgspiceInputLatch {
    pub fn new(config: &CosimModelConfig) -> Result<Self, String> {
        Ok(Self {
            model_id: config.id.clone(),
            sampling: NgspiceInputSampling::from_config(config)?,
            ranges: input_ranges_from_config(config)?,
            held: None,
        })
    }

    pub fn sample(&mut self, step: CosimStep) -> Result<CosimStep, String> {
        let step = self.latched(step)?;
        check_input_ranges(&self.model_id, &self.ranges, &step.inputs)?;
        Ok(step)
    }

    /// The inputs the solver integrates the interval ending at this boundary
    /// with, before the declared-range check.
    fn latched(&mut self, step: CosimStep) -> Result<CosimStep, String> {
        if self.sampling == NgspiceInputSampling::CurrentBoundary {
            return Ok(step);
        }
        let inputs = match self.held.replace(step.inputs.clone()) {
            Some(held) => held,
            // The initialization step applies its own (initial) inputs.
            None if step.time_ns == 0 && step.dt_ns == 0 => step.inputs,
            None => {
                return Err(format!(
                    "ngspice model '{}' previous_boundary sampling requires the (time_ns = 0, dt_ns = 0) initialization step first",
                    self.model_id
                ))
            }
        };
        Ok(CosimStep { inputs, ..step })
    }
}

/// Voltage and current routes expressed in volts or amps by the manifest
/// contract. Boolean and untyped routes are deliberately not presented as
/// dimensioned scope channels.
pub struct NgspiceTrace {
    names: Vec<String>,
    current_names: Vec<String>,
    handle: Option<AnalogTraceHandle>,
    base: usize,
    steps: u64,
}

/// Routes on which the machine sends a boolean logic level. Every other route,
/// `board.gpio_pad_volts.<pad>` included, sends a number.
pub(crate) fn is_logic_route(path: &str) -> bool {
    matches!(
        SignalPath::parse(path),
        Some(
            SignalPath::GpioOutput { .. }
                | SignalPath::GpioDirection { .. }
                | SignalPath::GpioInput { .. }
                | SignalPath::GpioPad { .. }
                | SignalPath::GpioDriven { .. }
                | SignalPath::GpioPull { .. }
        )
    )
}

fn is_voltage_route(path: &str) -> bool {
    matches!(
        SignalPath::parse(path),
        Some(
            SignalPath::AnalogPad { .. }
                | SignalPath::AdcChannel { .. }
                | SignalPath::SupplyRail { .. }
        )
    )
}

fn trace_list(config: &CosimModelConfig, key: &str) -> Vec<String> {
    let mut names: Vec<String> = config
        .config
        .get(key)
        .and_then(Yaml::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    names.sort();
    names.dedup();
    names
}

impl NgspiceTrace {
    pub fn new(config: &CosimModelConfig) -> Self {
        let mut names: Vec<_> = config
            .outputs
            .iter()
            .filter(|(_, path)| is_voltage_route(path))
            .map(|(name, _)| name.clone())
            .collect();
        names.extend(trace_list(config, "trace_volts"));
        let current_names = trace_list(config, "trace_amps");
        names.extend(current_names.iter().cloned());
        names.sort();
        names.dedup();
        Self {
            names,
            current_names,
            handle: None,
            base: 0,
            steps: 0,
        }
    }

    pub fn attach(&mut self, handle: &AnalogTraceHandle, prefix: &str) {
        let channels: Vec<_> = self
            .names
            .iter()
            .map(|name| {
                let label = format!("{prefix}{name}");
                if self.current_names.contains(name) {
                    AnalogChannel::amps(label)
                } else {
                    AnalogChannel::volts(label)
                }
            })
            .collect();
        let mut trace = handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.base = trace.register_channels(&channels);
        self.handle = Some(handle.clone());
    }

    pub fn record(&mut self, time_ns: u64, outputs: &CosimSignals) -> Result<(), String> {
        if self.names.is_empty() {
            return Ok(());
        }
        let mut values = Vec::with_capacity(self.names.len());
        for name in &self.names {
            match outputs.get(name) {
                Some(CosimSignalValue::F64(value))
                    if value.is_finite() && (*value as f32).is_finite() =>
                {
                    values.push(*value)
                }
                _ => {
                    return Err(format!(
                        "ngspice analog output {name} must be a finite number"
                    ))
                }
            }
        }
        self.steps += 1;
        if let Some(handle) = &self.handle {
            handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(self.base, self.steps, time_ns, &values);
        }
        Ok(())
    }
}

/// One `config.input_sources` entry: `volts = value * scale + offset`.
#[derive(Debug, Clone, PartialEq)]
pub struct NgspiceInputSource {
    pub element: String,
    pub scale: f64,
    pub offset: f64,
    pub default_value: Option<CosimSignalValue>,
    /// The route is a `board.gpio*` pin: the value must be a logic level.
    pub logic: bool,
}

/// One `config.output_nodes` entry: `value = raw * scale + offset`, compared
/// with `threshold` (`value >= threshold`) when one is given.
#[derive(Debug, Clone, PartialEq)]
pub struct NgspiceOutputNode {
    pub node: String,
    pub scale: f64,
    pub offset: f64,
    pub threshold: Option<f64>,
}

/// A validated `adapter: ngspice` model, ready for a solver host.
#[derive(Debug, Clone, PartialEq)]
pub struct NgspiceModelSpec {
    pub model_id: String,
    /// The canonical netlist path, inside the manifest directory.
    pub netlist_path: PathBuf,
    /// The validated netlist text; the host receives this, not the path.
    pub netlist: String,
    /// The model's boundary period; the host checks its priming point
    /// against it.
    pub step_ns: u64,
    pub inputs: BTreeMap<String, NgspiceInputSource>,
    pub outputs: BTreeMap<String, NgspiceOutputNode>,
    /// Declared input domains; the adapter refuses a boundary outside them
    /// before the host sees a frame.
    pub input_ranges: BTreeMap<String, NgspiceInputRange>,
    /// Applied by the adapter before the host sees a frame.
    pub input_sampling: NgspiceInputSampling,
}

impl NgspiceModelSpec {
    /// Check a manifest entry against the browser runtime's rules and read the
    /// netlist it names, relative to `base_dir`. The netlist must be inside
    /// `base_dir`: an absolute `model:`, a `..` path or a symlink that leaves
    /// the directory is refused.
    ///
    /// Native differences, both deliberate: routes are not limited to board
    /// paths (a CPU-free Flex manifest uses flat signal names), and a
    /// `threshold` is allowed on any output (it makes the output a logic
    /// level); it stays required for a `board.gpio_in` route.
    pub fn from_config(config: &CosimModelConfig, base_dir: &Path) -> Result<Self, String> {
        let id = &config.id;
        let fail = |message: String| format!("ngspice model '{id}' {message}");
        let model = config
            .model
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| fail("requires a model path (the netlist file)".into()))?;
        if config.step_ns == 0 {
            return Err(fail("step_ns must be greater than zero".into()));
        }
        let netlist_path = confined_netlist_path(model, base_dir).map_err(fail)?;
        let netlist = std::fs::read_to_string(&netlist_path)
            .map_err(|err| fail(format!("netlist '{}': {err}", netlist_path.display())))?;
        Self::from_config_and_netlist(config, netlist_path, netlist)
    }

    /// [`Self::from_config`] for netlist text that is already in memory, such
    /// as a deck [`super::analog_ngspice`] wrote from an `adapter: analog`
    /// model. The text gets the same checks as a file.
    pub fn from_config_and_netlist(
        config: &CosimModelConfig,
        netlist_path: PathBuf,
        netlist: String,
    ) -> Result<Self, String> {
        let id = &config.id;
        let fail = |message: String| format!("ngspice model '{id}' {message}");
        if config.step_ns == 0 {
            return Err(fail("step_ns must be greater than zero".into()));
        }
        check_netlist(&netlist).map_err(fail)?;

        let inputs = validate_input_sources(config)?;
        let outputs = validate_output_nodes(config)?;
        Ok(Self {
            model_id: id.clone(),
            netlist_path,
            netlist,
            step_ns: config.step_ns,
            inputs,
            outputs,
            input_ranges: input_ranges_from_config(config)?,
            input_sampling: NgspiceInputSampling::from_config(config)?,
        })
    }

    /// The JSON model specification consumed by the native host.
    pub fn host_json(&self) -> String {
        let signal = |value: &Option<CosimSignalValue>| match value {
            Some(CosimSignalValue::Bool(level)) => json!(level),
            Some(CosimSignalValue::F64(number)) => json!(number),
            _ => Value::Null,
        };
        let inputs: serde_json::Map<_, _> = self
            .inputs
            .iter()
            .map(|(name, source)| {
                (
                    name.clone(),
                    json!({
                        "element": source.element,
                        "scale": source.scale,
                        "offset": source.offset,
                        "default_value": signal(&source.default_value),
                        "logic": source.logic,
                    }),
                )
            })
            .collect();
        let outputs: serde_json::Map<_, _> = self
            .outputs
            .iter()
            .map(|(name, node)| {
                (
                    name.clone(),
                    json!({
                        "node": node.node,
                        "scale": node.scale,
                        "offset": node.offset,
                        "threshold": node.threshold,
                    }),
                )
            })
            .collect();
        json!({
            "model_id": self.model_id,
            "netlist": self.netlist,
            "step_ns": self.step_ns,
            "inputs": inputs,
            "outputs": outputs,
        })
        .to_string()
    }
}

/// Resolve `model` inside `base_dir`, following symlinks, and refuse any
/// path that ends outside it.
fn confined_netlist_path(model: &str, base_dir: &Path) -> Result<PathBuf, String> {
    let path = Path::new(model);
    if path.is_absolute() {
        return Err(format!(
            "model path '{model}' must be relative to the manifest directory"
        ));
    }
    let base = base_dir
        .canonicalize()
        .map_err(|err| format!("manifest directory '{}': {err}", base_dir.display()))?;
    let netlist = base
        .join(path)
        .canonicalize()
        .map_err(|err| format!("netlist '{}': {err}", base_dir.join(path).display()))?;
    if !netlist.starts_with(&base) {
        return Err(format!(
            "model path '{model}' resolves outside the manifest directory '{}'",
            base.display()
        ));
    }
    Ok(netlist)
}

fn mapping<'a>(
    config: &'a CosimModelConfig,
    key: &str,
) -> Result<Option<&'a serde_yaml::Mapping>, String> {
    match config.config.get(key) {
        None => Ok(None),
        Some(value) => value.as_mapping().map(Some).ok_or_else(|| {
            format!(
                "ngspice model '{}' config.{key} must be a mapping",
                config.id
            )
        }),
    }
}

pub fn expected_outputs_checked(config: &CosimModelConfig) -> Result<Vec<String>, String> {
    for key in ["trace_volts", "trace_amps"] {
        if let Some(value) = config.config.get(key) {
            let list = value
                .as_sequence()
                .ok_or_else(|| format!("config.{key} must be a list of output names"))?;
            if list
                .iter()
                .any(|entry| entry.as_str().is_none_or(|name| name.trim().is_empty()))
            {
                return Err(format!("config.{key} must be a list of output names"));
            }
        }
    }
    let trace_volts = trace_list(config, "trace_volts");
    let trace_amps = trace_list(config, "trace_amps");
    for name in &trace_amps {
        let voltage_route = config
            .outputs
            .get(name)
            .is_some_and(|path| is_voltage_route(path));
        if voltage_route || trace_volts.contains(name) {
            return Err(format!(
                "ngspice output '{name}' cannot be both volts and amps"
            ));
        }
    }
    Ok(expected_outputs(config))
}

/// Validate `config.input_sources` against routed inputs. Shared by native
/// `NgspiceModelSpec` and browser WASM validation.
pub fn validate_input_sources(
    config: &CosimModelConfig,
) -> Result<BTreeMap<String, NgspiceInputSource>, String> {
    let id = &config.id;
    let fail = |message: String| format!("ngspice model '{id}' {message}");
    let no_sources = serde_yaml::Mapping::new();
    let input_sources = mapping(config, "input_sources")?.unwrap_or(&no_sources);
    let mut inputs = BTreeMap::new();
    for (name, route) in &config.inputs {
        let entry = input_sources
            .get(name.as_str())
            .and_then(Yaml::as_mapping)
            .ok_or_else(|| fail(format!("config.input_sources.{name} is required")))?;
        let (scale, offset) = scale_offset(entry).ok_or_else(|| {
            fail(format!(
                "config.input_sources.{name} scale and offset must be finite numbers"
            ))
        })?;
        let element = entry
            .get("element")
            .and_then(Yaml::as_str)
            .filter(|element| valid_element(element))
            .ok_or_else(|| fail(format!("config.input_sources.{name}.element is invalid")))?;
        let logic = is_logic_route(route);
        let default_value = match entry.get("default_value") {
            None => None,
            Some(Yaml::Bool(level)) if logic => Some(CosimSignalValue::Bool(*level)),
            Some(value) if !logic && value.as_f64().is_some_and(f64::is_finite) => {
                Some(CosimSignalValue::F64(value.as_f64().unwrap()))
            }
            Some(_) => {
                return Err(fail(format!(
                    "config.input_sources.{name}.default_value must match its routed signal type"
                )))
            }
        };
        inputs.insert(
            name.clone(),
            NgspiceInputSource {
                element: element.to_string(),
                scale,
                offset,
                default_value,
                logic,
            },
        );
    }
    if let Some(extra) = input_sources
        .keys()
        .filter_map(Yaml::as_str)
        .find(|key| !config.inputs.contains_key(*key))
    {
        return Err(fail(format!(
            "config.input_sources.{extra} has no matching declared route"
        )));
    }
    Ok(inputs)
}

/// Validate `config.output_nodes` against routed outputs, `trace_volts` and
/// `trace_amps`. Shared by the native host and browser WASM validation so both
/// accept and refuse the same branch-vector and unit contracts.
pub fn validate_output_nodes(
    config: &CosimModelConfig,
) -> Result<BTreeMap<String, NgspiceOutputNode>, String> {
    let id = &config.id;
    let fail = |message: String| format!("ngspice model '{id}' {message}");
    let output_names = expected_outputs_checked(config).map_err(fail)?;
    let trace_volts = trace_list(config, "trace_volts");
    let trace_amps = trace_list(config, "trace_amps");
    let output_nodes = mapping(config, "output_nodes")?
        .ok_or_else(|| fail("config.output_nodes must be a mapping".into()))?;
    let mut outputs = BTreeMap::new();
    for name in &output_names {
        let entry = output_nodes
            .get(name.as_str())
            .and_then(Yaml::as_mapping)
            .ok_or_else(|| fail(format!("config.output_nodes.{name} is required")))?;
        let (scale, offset) = scale_offset(entry).ok_or_else(|| {
            fail(format!(
                "config.output_nodes.{name} scale and offset must be finite numbers"
            ))
        })?;
        let node = entry
            .get("node")
            .and_then(Yaml::as_str)
            .filter(|node| valid_node(node))
            .ok_or_else(|| fail(format!("config.output_nodes.{name}.node is invalid")))?;
        let threshold = match entry.get("threshold") {
            None => None,
            Some(value) => Some(value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                fail(format!(
                    "config.output_nodes.{name}.threshold must be a finite number"
                ))
            })?),
        };
        let is_current = trace_amps.contains(name);
        let is_volts_trace = trace_volts.contains(name);
        let is_volts_route = config
            .outputs
            .get(name)
            .is_some_and(|path| is_voltage_route(path));
        if is_current && (!node.ends_with("#branch") || threshold.is_some()) {
            return Err(fail(format!(
                "config.output_nodes.{name}: current traces require a branch vector without threshold"
            )));
        }
        if (is_volts_trace || is_volts_route) && node.ends_with("#branch") {
            return Err(fail(format!(
                "config.output_nodes.{name}: voltage outputs cannot read a branch vector"
            )));
        }
        if is_volts_trace && threshold.is_some() {
            return Err(fail(format!(
                "config.trace_volts.{name} is a voltage trace and cannot declare a threshold"
            )));
        }
        if is_volts_route && threshold.is_some() {
            return Err(fail(format!(
                "config.output_nodes.{name}: voltage outputs cannot declare a threshold"
            )));
        }
        let gpio_in = config
            .outputs
            .get(name)
            .is_some_and(|route| route.starts_with("board.gpio_in."));
        if gpio_in && threshold.is_none() {
            return Err(fail(format!(
                "config.output_nodes.{name}.threshold is required for a board.gpio_in route"
            )));
        }
        outputs.insert(
            name.clone(),
            NgspiceOutputNode {
                node: node.to_string(),
                scale,
                offset,
                threshold,
            },
        );
    }
    if let Some(extra) = output_nodes
        .keys()
        .filter_map(Yaml::as_str)
        .find(|key| !output_names.iter().any(|name| name == key))
    {
        return Err(fail(format!(
            "config.output_nodes.{extra} has no matching declared route"
        )));
    }
    Ok(outputs)
}

/// Validate the `trace_volts` / `trace_amps`, `input_sources` and `output_nodes`
/// contract for a browser WASM `adapter: ngspice` model. Enforces identical
/// rules to [`NgspiceModelSpec::from_config`] whenever routes or any `config`
/// entry are declared, while still allowing empty mock callback models.
pub fn validate_browser_config(config: &CosimModelConfig) -> Result<Vec<String>, String> {
    let id = &config.id;
    let output_names =
        expected_outputs_checked(config).map_err(|err| format!("ngspice model '{id}' {err}"))?;
    let requires_mappings =
        !config.inputs.is_empty() || !config.outputs.is_empty() || !config.config.is_empty();
    if requires_mappings {
        validate_input_sources(config)?;
        validate_output_nodes(config)?;
    }
    Ok(output_names)
}

fn scale_offset(entry: &serde_yaml::Mapping) -> Option<(f64, f64)> {
    let finite = |key: &str| entry.get(key)?.as_f64().filter(|v| v.is_finite());
    Some((finite("scale")?, finite("offset")?))
}

fn valid_element(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn valid_node(name: &str) -> bool {
    if let Some(element) = name.strip_suffix("#branch") {
        return name.len() <= 64 && valid_element(element);
    }
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
}

/// The netlist checks the browser runtime applies before loading a circuit.
/// `.control` blocks could run shell commands; `.include`, `.inc` and `.lib`
/// would read other files, which could hold a control block themselves.
fn check_netlist(netlist: &str) -> Result<(), String> {
    if netlist.len() > MAX_NETLIST_BYTES {
        return Err(format!("netlist exceeds {MAX_NETLIST_BYTES} bytes"));
    }
    if netlist.lines().count() > MAX_NETLIST_LINES {
        return Err(format!("netlist exceeds {MAX_NETLIST_LINES} lines"));
    }
    if netlist.contains('\0') {
        return Err("netlist contains a null byte".into());
    }
    let directive = |line: &str, name: &str| {
        let line = line.trim_start().to_ascii_lowercase();
        line.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    };
    if netlist
        .lines()
        .any(|line| directive(line, ".control") || directive(line, ".endc"))
    {
        return Err("netlist contains a control block; control blocks are not supported".into());
    }
    if let Some(name) = [".include", ".inc", ".lib"]
        .into_iter()
        .find(|name| netlist.lines().any(|line| directive(line, name)))
    {
        return Err(format!(
            "netlist contains a {name} directive; included files are not supported"
        ));
    }
    let has_tran = netlist.lines().any(|line| directive(line, ".tran"));
    let has_end = netlist
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(".end"));
    if !has_tran || !has_end {
        return Err("netlist must contain .tran and .end directives".into());
    }
    Ok(())
}

/// The native `adapter: ngspice` model: a libngspice host process behind the
/// `external_process` transport, with the shared output and trace checks.
pub struct NativeNgspiceAdapter {
    process: ExternalProcessCosimAdapter,
    latch: NgspiceInputLatch,
    model_id: String,
    expected_outputs: Vec<String>,
    trace: NgspiceTrace,
    /// The netlist bytes the host received, for the run report.
    source_pin: CosimSourcePin,
}

impl CosimAdapter for NativeNgspiceAdapter {
    fn source_pin(&self) -> Option<CosimSourcePin> {
        Some(self.source_pin.clone())
    }

    fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
        let step = self.latch.sample(step).map_err(SimulationError::Other)?;
        // The same input checks as the browser request, before the frame
        // leaves the process.
        request_json(&self.model_id, &step).map_err(SimulationError::Other)?;
        let time_ns = step.time_ns;
        let mut result = self.process.step(step)?;
        // The transport reads integral JSON numbers as I64; the ngspice
        // contract is volts, so every number is an F64, as in the browser.
        for (name, value) in result.outputs.iter_mut() {
            *value = match value {
                CosimSignalValue::I64(number) => CosimSignalValue::F64(*number as f64),
                CosimSignalValue::Bool(_) | CosimSignalValue::F64(_) => continue,
                CosimSignalValue::Text(_) => {
                    return Err(SimulationError::Other(format!(
                        "co-sim model '{}' ngspice callback output '{}' must be a finite number or boolean",
                        self.model_id, name
                    )))
                }
            };
        }
        require_outputs(&self.model_id, &result, &self.expected_outputs)
            .map_err(SimulationError::Other)?;
        self.trace
            .record(time_ns, &result.outputs)
            .map_err(SimulationError::Other)?;
        Ok(result)
    }

    fn attach_analog_trace(&mut self, handle: &AnalogTraceHandle, prefix: &str) {
        self.trace.attach(handle, prefix);
    }
}

/// Build the native solver host for an `adapter: ngspice` model.
///
/// Needs `python3` and libngspice on the host (`apt install libngspice0`, or
/// `LABWIRED_NGSPICE_LIB`). The manifest is validated first, so a bad entry is
/// reported without either installed.
pub fn build_native_adapter(
    config: &CosimModelConfig,
    base_dir: &Path,
) -> SimResult<Box<dyn CosimAdapter>> {
    let spec = NgspiceModelSpec::from_config(config, base_dir).map_err(SimulationError::Other)?;
    let source_pin = CosimSourcePin::spice_netlist_file(
        config.model.as_deref().unwrap_or_default(),
        &spec.netlist,
    );
    build_native_adapter_from_spec(config, &spec, source_pin)
}

/// Start the native host for an already validated `spec`. `config` supplies
/// the input latch and the trace channels; `source_pin` goes to the run report.
pub fn build_native_adapter_from_spec(
    config: &CosimModelConfig,
    spec: &NgspiceModelSpec,
    source_pin: CosimSourcePin,
) -> SimResult<Box<dyn CosimAdapter>> {
    let latch = NgspiceInputLatch::new(config).map_err(SimulationError::Other)?;
    let spec_json = spec.host_json();
    let process = ExternalProcessCosimAdapter::spawn_with_jsonl_header(
        NATIVE_HOST_PROGRAM,
        &native_host_args("-"),
        ExternalProcessCosimOptions {
            timeout: NATIVE_STEP_TIMEOUT,
            ..ExternalProcessCosimOptions::default()
        },
        &spec_json,
    )
    .map_err(|err| SimulationError::Other(format!("ngspice model '{}': {err}", config.id)))?;
    Ok(Box::new(NativeNgspiceAdapter {
        process,
        latch,
        model_id: config.id.clone(),
        expected_outputs: expected_outputs(config),
        trace: NgspiceTrace::new(config),
        source_pin,
    }))
}

/// Why a machine runtime snapshot must not be taken or applied with these
/// models: an ngspice solver's state lives outside the machine, so a snapshot
/// would restore the firmware against a circuit at another time. `None` when
/// no model is `adapter: ngspice` or `adapter: analog` with
/// `config.solver: ngspice`.
pub fn runtime_snapshot_refusal(configs: &[CosimModelConfig]) -> Option<&'static str> {
    configs
        .iter()
        .any(|config| match config.adapter {
            labwired_config::CosimAdapter::Ngspice => true,
            labwired_config::CosimAdapter::Analog => {
                super::analog_ngspice::selects_ngspice(config).unwrap_or(false)
            }
            _ => false,
        })
        .then_some("runtime snapshots cannot capture or restore externally hosted ngspice state")
}

/// Validate every `adapter: ngspice` entry of a machine manifest without
/// starting a solver, including [`machine_sampling_refusal`].
/// Issues are prefixed `cosim_models[i]` like [`super::validate_analog_models`].
pub fn validate_ngspice_models(configs: &[CosimModelConfig], base_dir: &Path) -> Vec<String> {
    configs
        .iter()
        .enumerate()
        .filter(|(_, config)| config.adapter == labwired_config::CosimAdapter::Ngspice)
        .filter_map(|(index, config)| {
            NgspiceModelSpec::from_config(config, base_dir)
                .err()
                .or_else(|| machine_sampling_refusal(config))
                .map(|err| format!("cosim_models[{index}] (id '{}'): {err}", config.id))
        })
        .collect()
}
