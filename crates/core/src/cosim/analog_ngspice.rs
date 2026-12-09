// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! An `adapter: analog` model, solved by the native ngspice host.
//!
//! This is the path that retires the in-core engine: the manifest keeps its
//! `adapter: analog` contract (inline `netlist_text`, `probes`, `sources`,
//! `vdd`, `substeps`, `integration`, `input_sampling`), and
//! [`translate_analog_model`] writes the equivalent `adapter: ngspice` model
//! for [`super::ngspice`]. Each rewrite keeps the same circuit:
//!
//! - A title line goes first, because ngspice reads line 1 as a title and an
//!   in-core deck starts with an element.
//! - `.options temp=26.85 tnom=26.85`: the in-core engine evaluates junctions
//!   at 300.00 K.
//! - `integration: be` becomes `method=gear maxord=1` (backward Euler);
//!   `trap` stays trapezoidal.
//! - `.tran` steps and limits the internal step at `step_ns / substeps`, the
//!   in-core substep, and runs to the native host's 1000 s ceiling. The
//!   browser host budgets its WASM heap by `tstop / tstep` (800 MB at 10 us
//!   to 1000 s), so the browser path stops the deck after
//!   [`MAX_BROWSER_OUTPUT_STEPS`] steps
//!   ([`NgspiceTranslation::limit_output_steps`]). The output step stays at
//!   the substep because both hosts prime at the first internal step,
//!   `tstep / 100` (measured on ngspice-42: a 100 us output step put that
//!   point at 1 us, and an RC driven from the first boundary read 2.8 mV low;
//!   a 10 us output step, 0.1 us and 0.17 mV).
//! - A Beta NTC resistor (`R… beta= tnom= temp=`, an in-core extension)
//!   becomes a `B` current source with the same law, read from a control
//!   source that holds the temperature in volts (1 V = 1 °C). A routed
//!   temperature drives that control source.
//! - A `config.thermistors` (beta curve, °C) or `config.photoresistors`
//!   (power law, lx) entry turns its resistor into the same kind of `B`
//!   source, read from `Vlw_<resistor>_degc` or `Vlw_<resistor>_lux`, which
//!   holds the input (1 V = 1 °C or 1 lx) and starts at the curve's
//!   reference. Its `min`/`max` become `config.input_ranges`, so either host
//!   stops on a value outside them, as in-core does.
//! - A routed voltage source on a logic `board.gpio*` route scales a logic
//!   level by `vdd`, as the in-core engine does; other routes, including
//!   `board.gpio_pad_volts`, pass volts, amps or ohms through. An absent
//!   input keeps the netlist value, as in-core.
//! - A switch closed by a routed input (`S… n1 n2 <input> ron= roff=`, an
//!   in-core extension) becomes an `SW` switch with the same `ron`/`roff`,
//!   sensing a control source `Vlw_<input>_ctl` with `vt = vdd/2`, `vh = 0`.
//!   The input drives that source as in-core reads it: a boolean is `vdd` or
//!   0 V, a number is volts. An unrouted control holds 0 V (open). A number
//!   of exactly `vdd/2` closes the in-core switch; ngspice keeps the previous
//!   state there.
//! - A `board.gpio_in` output carries volts, as in-core; the board thresholds
//!   them with the chip's `gpio_input_thresholds`.
//! - Every probe and `trace` expression is an oscilloscope channel, as
//!   in-core: `v(…)` in `trace_volts`, `i(…)` in `trace_amps`. A diode
//!   current probe reads a 0 V source `Vlw_<diode>_i` in series with the
//!   anode.
//! - Directives the in-core engine ignores (`.tran`, `.op`, `.save`,
//!   `.print`, `.plot`, `.probe`, `.width`, `.nodeset`, `.title`, `.options`,
//!   `.end`) are dropped, so ngspice runs only the transient written here. A
//!   route with no `sources` entry is dropped, as in-core ignores it under
//!   `current_boundary`; so is a `sources` entry with no route, after the
//!   same element checks in-core makes.
//!
//! An element that names an in-core library card with no `.model` line is
//! written out: a built-in diode becomes a `.model … D(…)` line with every
//! parameter, and a built-in op-amp, comparator or regulator becomes the
//! documented macro as a `.subckt`. A built-in transistor card and an op-amp
//! card that sets `IOLIM` or `SR` are refused by name.
//!
//! What has no equivalent here is refused by name, not approximated:
//! a `tc1`/`tc2` resistor, a probe or
//! `trace` expression other than `v(node)` or `i(<V, L, E, H or D element>)`,
//! an input that both drives a source and controls a switch, a node named
//! `ground`, a GPIO route on anything but a voltage source, and a GPIO-routed
//! source whose netlist value is neither 0 nor `vdd` (the shared host holds an
//! absent logic input at a level, not at an arbitrary voltage). What in-core
//! refuses is refused too: unsupported model parameters, temperature
//! settings, `.control` blocks, a source with a transient function in
//! `config.sources`, and an input with no target under `previous_boundary`
//! sampling. A probe of ground is refused.
//!
//! A boolean on a non-GPIO route has no shared-host equivalent (the host
//! reads it as 1). [`build_native_analog_adapter`] applies the in-core rule
//! before the host sees it: `vdd` on a voltage source, a refusal elsewhere.
//!
//! [`selects_ngspice`] reads `config.solver` (`in_core`, the default, or
//! `ngspice`). The co-sim registry builds a model that selects `ngspice`
//! through this translation on the native host.

use super::ngspice::{build_native_adapter_from_spec, is_logic_route, NgspiceModelSpec};
use crate::analog::adapter::{PhotoresistorConfig, ThermistorConfig};
use crate::analog::netlist::builtin_model;
use crate::analog::{
    netlist_source_with_registry, parse_netlist, Circuit, ComparatorModel, ComparatorOutput,
    DiodeModel, ModelCard, NodeRef, OpAmpModel, RegulatorKind, RegulatorModel, Switch, Waveform,
    COMPARATOR_PP_GAIN, MACRO_CLAMP_DIODE, MACRO_GAIN_RESISTANCE, POWER_SINK_VMIN,
    REGULATOR_LIMIT_DIODE, REGULATOR_LIMIT_GAIN,
};
use crate::cosim::{
    AnalogTraceHandle, CosimAdapter, CosimInputKind, CosimSignalValue, CosimSourcePin, CosimStep,
    CosimStepResult,
};
use crate::plugin::PartPackRegistry;
use crate::{SimResult, SimulationError};
use labwired_config::{CosimAdapter as ManifestCosimAdapter, CosimModelConfig};
use serde_yaml::{Mapping, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// `config:` keys of an `adapter: analog` model that the translation reads.
const TRANSLATED_KEYS: [&str; 13] = [
    "solver",
    "netlist_text",
    "netlist",
    "probes",
    "sources",
    "vdd",
    "substeps",
    "integration",
    "input_sampling",
    "trace",
    "trace_samples",
    "thermistors",
    "photoresistors",
];

/// Directives the in-core parser accepts and ignores.
/// `.options` other than temperature (refused above) is ignored in-core too.
const IGNORED_DIRECTIVES: [&str; 12] = [
    ".end", ".tran", ".op", ".save", ".print", ".plot", ".probe", ".width", ".nodeset", ".title",
    ".options", ".option",
];

/// The most `.tran` output steps a translated deck asks the browser host to
/// size for (10 s at 10 us, as the committed browser decks use).
pub const MAX_BROWSER_OUTPUT_STEPS: f64 = 1e6;

/// The native host's transient stop time, in seconds.
const NATIVE_TSTOP_S: f64 = 1e3;

/// An `adapter: analog` model rewritten for the ngspice host.
#[derive(Debug, Clone)]
pub struct NgspiceTranslation {
    /// The equivalent `adapter: ngspice` model entry.
    pub config: CosimModelConfig,
    /// The deck ngspice reads.
    pub netlist: String,
    /// How in-core reads each routed input.
    pub inputs: BTreeMap<String, RoutedInput>,
    /// The `.tran` output step, in nanoseconds.
    tstep_ns: f64,
}

impl NgspiceTranslation {
    /// Stop the transient after `max_steps` output steps, not at the native
    /// 1000 s ceiling. A run past that time fails with the host's
    /// "stopped at" error.
    pub fn limit_output_steps(&mut self, max_steps: f64) {
        let tstop_s = (self.tstep_ns * max_steps / 1e9).min(NATIVE_TSTOP_S);
        let old = tran_line(self.tstep_ns, NATIVE_TSTOP_S);
        self.netlist = self
            .netlist
            .replace(&old, &tran_line(self.tstep_ns, tstop_s));
    }
}

/// The deck's `.tran` directive.
fn tran_line(tstep_ns: f64, tstop_s: f64) -> String {
    format!(".tran {tstep_ns}n {tstop_s} 0 {tstep_ns}n\n")
}

/// How the in-core engine reads a routed input; the ngspice host alone does
/// not know these.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedInput {
    /// The unit in-core reports: `V`, `A`, `ohm`, `°C` or `lx`.
    pub unit: &'static str,
    /// The value in-core primes the input with: a resistance, an NTC
    /// temperature or a curve's reference temperature or illuminance.
    pub initial: Option<f64>,
    /// A GPIO route: the host scales its boolean by `vdd` itself.
    pub logic: bool,
    /// Off a GPIO route, the volts a boolean becomes (`vdd` on a voltage
    /// source), or `None` where in-core refuses a boolean.
    pub boolean_volts: Option<f64>,
    /// A switch control: in-core reads it as a boolean.
    pub switch: bool,
}

/// Does this `adapter: analog` model select the ngspice solver?
/// `config.solver` is `in_core` (the default) or `ngspice`.
pub fn selects_ngspice(config: &CosimModelConfig) -> Result<bool, String> {
    match config.config.get("solver").map(Value::as_str) {
        None | Some(Some("in_core")) => Ok(false),
        Some(Some("ngspice")) => Ok(true),
        _ => Err(format!(
            "analog model '{}': config.solver must be `in_core` or `ngspice`",
            config.id
        )),
    }
}

/// Rewrite an `adapter: analog` model as an `adapter: ngspice` model.
/// A `macro:` netlist resolves from no part packs; see
/// [`translate_analog_model_with_registry`].
pub fn translate_analog_model(
    config: &CosimModelConfig,
    base_dir: &Path,
) -> Result<NgspiceTranslation, String> {
    translate_analog_model_with_registry(config, base_dir, &PartPackRegistry::empty())
}

/// [`translate_analog_model`], resolving a `macro:` netlist from `part_packs`.
pub fn translate_analog_model_with_registry(
    config: &CosimModelConfig,
    base_dir: &Path,
    part_packs: &PartPackRegistry,
) -> Result<NgspiceTranslation, String> {
    let fail = |message: String| format!("analog model '{}' on ngspice: {message}", config.id);
    if config.adapter != ManifestCosimAdapter::Analog {
        return Err(fail("is not an `adapter: analog` model".into()));
    }
    if let Some(key) = config
        .config
        .keys()
        .find(|key| !TRANSLATED_KEYS.contains(&key.as_str()))
    {
        return Err(fail(format!("config.{key} has no ngspice translation")));
    }
    let deck = netlist_source_with_registry(&config.config, base_dir, part_packs)
        .map_err(|err| fail(err.to_string()))?;
    let circuit = parse_netlist(&deck).map_err(|err| fail(err.to_string()))?;
    // In-core refuses these; ngspice would honor them and diverge.
    if let Some(item) = circuit.ignored_model_parameters.first() {
        return Err(fail(format!(
            "model `{}` parameter `{}` (line {}) is refused in-core",
            item.model, item.parameter, item.line
        )));
    }
    if let Some(line) = circuit.ignored_temperature_directives.first() {
        return Err(fail(format!(
            "a temperature setting (line {line}) is refused in-core"
        )));
    }
    if let Some(line) = circuit.ignored_control_directives.first() {
        return Err(fail(format!(
            "a .control script (line {line}) is refused in-core"
        )));
    }
    let definitions = library_definitions(&circuit).map_err(fail)?;
    // Both engines read `PULSE(... pw = 0 ...)` differently: the in-core
    // waveform falls over `tf` right after the rise, ngspice holds `v2` to the
    // end of the period. Refuse rather than run two waveforms.
    for source in circuit
        .voltage_sources
        .iter()
        .map(|source| (&source.name, &source.wave))
        .chain(
            circuit
                .current_sources
                .iter()
                .map(|source| (&source.name, &source.wave)),
        )
    {
        if let Waveform::Pulse { width, period, .. } = source.1 {
            if *period > 0.0 && *width <= 0.0 {
                return Err(fail(format!(
                    "source `{}` is a PULSE with `pw = 0`, which ngspice holds to the end of the period and this engine falls through; set a positive width",
                    source.0
                )));
            }
        }
    }
    let vdd = number(&config.config, "vdd", 3.3).map_err(fail)?;
    let substeps = number(&config.config, "substeps", 10.0).map_err(fail)?;
    let tstep_ns = config.step_ns as f64 / substeps;
    let method = match config.config.get("integration").and_then(Value::as_str) {
        None | Some("be" | "backward_euler" | "euler") => "gear maxord=1",
        Some("trap" | "trapezoidal") => "trap",
        Some(other) => return Err(fail(format!("config.integration `{other}` is unknown"))),
    };

    if let Some(resistor) = circuit
        .resistors
        .iter()
        .find(|r| r.temperature_coefficients.is_some())
    {
        return Err(fail(format!(
            "resistor `{}` has tc1/tc2 temperature coefficients",
            resistor.name
        )));
    }
    let routed = string_map(&config.config, "sources").map_err(fail)?;
    let mut input_sources = Mapping::new();
    let mut routed_inputs = BTreeMap::new();
    for (input, element) in &routed {
        let route = config.inputs.get(input);
        let logic = route.is_some_and(|route| is_logic_route(route));
        let transient = |name: &str| {
            fail(format!(
                "config.sources.{input} routes to `{name}`, which the netlist drives with a transient function"
            ))
        };
        let (spice_element, scale, default, reading) = if let Some(source) = circuit
            .voltage_sources
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(element))
        {
            if !source.wave.is_constant() {
                return Err(transient(&source.name));
            }
            let near = |a: f64, b: f64| (a - b).abs() <= 16.0 * f64::EPSILON * a.abs().max(b.abs());
            let default = if logic {
                if !near(source.dc, 0.0) && !near(source.dc, vdd) {
                    return Err(fail(format!(
                        "GPIO input `{input}` drives `{element}` from {} V, which is neither 0 nor vdd",
                        source.dc
                    )));
                }
                Value::Bool(near(source.dc, vdd))
            } else {
                source.dc.into()
            };
            let reading = RoutedInput {
                unit: "V",
                initial: None,
                logic,
                boolean_volts: Some(vdd),
                switch: false,
            };
            (
                source.name.clone(),
                if logic { vdd } else { 1.0 },
                default,
                reading,
            )
        } else if logic {
            return Err(fail(format!(
                "GPIO input `{input}` drives `{element}`, which is not a voltage source"
            )));
        } else if let Some(source) = circuit
            .current_sources
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(element))
        {
            if !source.wave.is_constant() {
                return Err(transient(&source.name));
            }
            let reading = RoutedInput {
                unit: "A",
                initial: None,
                logic,
                boolean_volts: None,
                switch: false,
            };
            (source.name.clone(), 1.0, source.dc.into(), reading)
        } else if let Some((resistor, ntc)) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(element))
            .and_then(|r| r.ntc.map(|ntc| (r, ntc)))
        {
            let reading = RoutedInput {
                unit: "°C",
                initial: Some(ntc.temperature_celsius),
                logic,
                boolean_volts: None,
                switch: false,
            };
            (
                ntc_control_source(&resistor.name),
                1.0,
                ntc.temperature_celsius.into(),
                reading,
            )
        } else if let Some(resistor) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(element))
        {
            if !(resistor.ohms.is_finite() && resistor.ohms > 0.0) {
                return Err(fail(format!(
                    "config.sources.{input} routes to `{}`, which needs a positive finite resistance",
                    resistor.name
                )));
            }
            let reading = RoutedInput {
                unit: "ohm",
                initial: Some(resistor.ohms),
                logic,
                boolean_volts: None,
                switch: false,
            };
            (resistor.name.clone(), 1.0, resistor.ohms.into(), reading)
        } else if route.is_none()
            && circuit
                .switches
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(element))
        {
            continue;
        } else {
            return Err(fail(format!(
                "config.sources.{input} routes to `{element}`, which is not a V, I or R element"
            )));
        };
        // A source no route drives keeps its netlist value on both engines.
        if route.is_none() {
            continue;
        }
        routed_inputs.insert(input.clone(), reading);
        let mut entry = Mapping::new();
        entry.insert("element".into(), spice_element.into());
        entry.insert("scale".into(), scale.into());
        entry.insert("offset".into(), 0.0.into());
        entry.insert("default_value".into(), default);
        input_sources.insert(input.clone().into(), entry.into());
    }
    let curves = resistor_curves(&config.config, &circuit).map_err(fail)?;
    let mut input_ranges = Mapping::new();
    for (resistor, curve) in &curves {
        let input = &curve.input;
        if routed.contains_key(input) {
            return Err(fail(format!("input `{input}` is assigned more than once")));
        }
        if routed
            .values()
            .any(|element| element.eq_ignore_ascii_case(resistor))
        {
            return Err(fail(format!(
                "resistor `{resistor}` has multiple routed owners"
            )));
        }
        // An unrouted curve holds its reference on both engines.
        if !config.inputs.contains_key(input) {
            continue;
        }
        routed_inputs.insert(
            input.clone(),
            RoutedInput {
                unit: curve.unit,
                initial: Some(curve.reference),
                logic: false,
                boolean_volts: None,
                switch: false,
            },
        );
        let mut entry = Mapping::new();
        entry.insert("element".into(), curve.control.clone().into());
        entry.insert("scale".into(), 1.0.into());
        entry.insert("offset".into(), 0.0.into());
        entry.insert("default_value".into(), curve.reference.into());
        input_sources.insert(input.clone().into(), entry.into());
        let mut range = Mapping::new();
        range.insert("min".into(), curve.min.into());
        range.insert("max".into(), curve.max.into());
        range.insert("unit".into(), curve.unit.into());
        input_ranges.insert(input.clone().into(), range.into());
    }
    for switch in digital_switches(&circuit) {
        let input = &switch.ctrl;
        if routed.contains_key(input) || curves.values().any(|curve| &curve.input == input) {
            return Err(fail(format!(
                "input `{input}` both drives a source and controls switch `{}`",
                switch.name
            )));
        }
        let Some(route) = config.inputs.get(input) else {
            continue;
        };
        if input_sources.contains_key(input.as_str()) {
            continue;
        }
        let logic = is_logic_route(route);
        routed_inputs.insert(
            input.clone(),
            RoutedInput {
                unit: "V",
                initial: None,
                logic,
                boolean_volts: Some(vdd),
                switch: true,
            },
        );
        let mut entry = Mapping::new();
        entry.insert("element".into(), switch_control_source(input).into());
        entry.insert("scale".into(), if logic { vdd } else { 1.0 }.into());
        entry.insert("offset".into(), 0.0.into());
        entry.insert(
            "default_value".into(),
            if logic {
                Value::Bool(false)
            } else {
                0.0.into()
            },
        );
        input_sources.insert(input.clone().into(), entry.into());
    }

    // previous_boundary in-core rejects a routed input with no target.
    if config.config.get("input_sampling").and_then(Value::as_str) == Some("previous_boundary") {
        if let Some(input) = config
            .inputs
            .keys()
            .find(|input| !input_sources.contains_key(input.as_str()))
        {
            return Err(fail(format!(
                "input `{input}` has no target, which previous_boundary sampling refuses"
            )));
        }
    }

    let mut output_nodes = Mapping::new();
    let (mut trace_volts, mut trace_amps) = (Vec::<Value>::new(), Vec::<Value>::new());
    let probes = string_map(&config.config, "probes").map_err(fail)?;
    let extra = match config.config.get("trace") {
        None => Vec::new(),
        Some(value) => serde_yaml::from_value::<Vec<String>>(value.clone())
            .map_err(|_| fail("config.trace must be a list of expressions".into()))?,
    };
    let channels = probes.into_iter().chain(
        extra
            .into_iter()
            .map(|expression| (expression.clone(), expression)),
    );
    let mut sensed_diodes = std::collections::BTreeSet::new();
    for (output, probe) in channels {
        let node = probe_vector(&probe, &circuit, &mut sensed_diodes).ok_or_else(|| {
            fail(format!(
                "probe `{probe}` is not v(<node>) or i(<V, L, E, H or D element>)"
            ))
        })?;
        // A `trace` expression named like a probe is one channel only when
        // both read the same vector.
        if let Some(existing) = output_nodes.get(output.as_str()) {
            if existing["node"].as_str() == Some(node.as_str()) {
                continue;
            }
            return Err(fail(format!(
                "trace expression `{output}` is also the name of a probe that reads another vector"
            )));
        }
        // In-core traces every probe and `trace` expression.
        if node.ends_with("#branch") {
            trace_amps.push(output.clone().into());
        } else {
            trace_volts.push(output.clone().into());
        }
        if matches!(node.as_str(), "0" | "gnd" | "ground") {
            return Err(fail(format!(
                "probe `{probe}` reads ground, which is always 0 V"
            )));
        }
        let mut entry = Mapping::new();
        entry.insert("node".into(), node.into());
        entry.insert("scale".into(), 1.0.into());
        entry.insert("offset".into(), 0.0.into());
        output_nodes.insert(output.into(), entry.into());
    }

    let netlist = ngspice_deck(
        &config.id,
        &deck,
        &circuit,
        &DeckContext {
            method,
            tstep_ns,
            vdd,
            sensed_diodes: &sensed_diodes,
            curves: &curves,
            definitions: &definitions,
        },
    )
    .map_err(fail)?;
    let mut translated = config.clone();
    translated.adapter = ManifestCosimAdapter::Ngspice;
    translated.model = Some(format!("{}.cir", config.id));
    translated
        .inputs
        .retain(|input, _| input_sources.contains_key(input.as_str()));
    // In-core sends volts to a `board.gpio_in` route and the board applies
    // the chip's thresholds; the host would demand its own threshold there.
    for route in translated.outputs.values_mut() {
        if let Some(pad) = route.strip_prefix("board.gpio_in.") {
            *route = format!("analog.gpio_in_volts.{pad}");
        }
    }
    translated.config = HashMap::new();
    translated
        .config
        .insert("input_sources".into(), input_sources.into());
    translated
        .config
        .insert("output_nodes".into(), output_nodes.into());
    translated
        .config
        .insert("trace_volts".into(), trace_volts.into());
    translated
        .config
        .insert("trace_amps".into(), trace_amps.into());
    if !input_ranges.is_empty() {
        translated
            .config
            .insert("input_ranges".into(), input_ranges.into());
    }
    if let Some(sampling) = config.config.get("input_sampling") {
        translated
            .config
            .insert("input_sampling".into(), sampling.clone());
    }
    Ok(NgspiceTranslation {
        config: translated,
        netlist,
        inputs: routed_inputs,
        tstep_ns,
    })
}

/// The `.model` and `.subckt` text for every in-core library card the deck
/// names, so ngspice reads each element as the same device.
///
/// A built-in diode card becomes one `.model … D(…)` line with every parameter
/// written out: the in-core cards are calibrated values, not ngspice defaults.
/// A built-in op-amp or comparator becomes a `.subckt` written from the
/// documented macro (`OpAmpModel` and `ComparatorModel`), the same circuit the
/// in-core lowering builds from primitives. What has no exact subcircuit here
/// is refused by name, not approximated.
fn library_definitions(circuit: &Circuit) -> Result<String, String> {
    let mut cards = BTreeMap::<String, (String, ModelCard)>::new();
    for (line, name) in &circuit.library_models {
        let key = name.to_ascii_lowercase();
        if cards.contains_key(&key) {
            continue;
        }
        let card = builtin_model(name).ok_or_else(|| {
            format!(
                "`{name}` (line {line}) is not an in-core built-in card, so ngspice has no \
                 counterpart to write"
            )
        })?;
        cards.insert(key, (name.clone(), card));
    }
    let mut text = String::new();
    let mut clamp = false;
    let mut limit_clamp = false;
    for (name, card) in cards.values() {
        let block = match card {
            ModelCard::Diode(model) => format!(".model {name} D({})\n", diode_parameters(model)?),
            ModelCard::OpAmp(model) => {
                clamp = true;
                opamp_subckt(name, model)?
            }
            ModelCard::Comparator(model) => {
                clamp = true;
                comparator_subckt(name, model)?
            }
            ModelCard::Regulator(model) => {
                clamp = true;
                limit_clamp = true;
                regulator_subckt(name, model)?
            }
            ModelCard::Bjt(_) | ModelCard::Mos(_) | ModelCard::Jfet(_) => {
                return Err(format!(
                    "`{name}` is an in-core built-in transistor card, whose convenience values \
                     have no ngspice translation yet; write a `.model` line"
                ))
            }
            ModelCard::Switch(_) | ModelCard::CurrentSwitch(_) => {
                return Err(format!(
                    "`{name}` is an in-core switch card, which cannot come from a device's \
                     built-in name"
                ))
            }
        };
        text += &block;
    }
    if clamp {
        text += &format!(
            ".model lw_clamp D({})\n",
            diode_parameters(&MACRO_CLAMP_DIODE)?
        );
    }
    if limit_clamp {
        text += &format!(
            ".model lw_limit_clamp D({})\n",
            diode_parameters(&REGULATOR_LIMIT_DIODE)?
        );
    }
    Ok(text)
}

/// A diode card's parameters, in ngspice spelling.
fn diode_parameters(model: &DiodeModel) -> Result<String, String> {
    if model.vp != 0.0 {
        return Err(format!(
            "the card sets `VP = {}`, a soft reverse-recovery parameter ngspice does not model",
            model.vp
        ));
    }
    let mut text = format!(
        "IS={:.17e} N={:.17e} RS={:.17e} TT={:.17e} CJO={:.17e} VJ={:.17e} M={:.17e} FC={:.17e} \
         IBV={:.17e} IK={:.17e} IKR={:.17e} ISR={:.17e} NR={:.17e}",
        model.is,
        model.n,
        model.rs,
        model.tt,
        model.cjo,
        model.vj,
        model.m,
        model.fc,
        model.ibv,
        model.ik,
        model.ikr,
        model.isr,
        model.nr,
    );
    if let Some(bv) = model.bv {
        text += &format!(" BV={bv:.17e}");
    }
    if let Some(nbv) = model.nbv {
        text += &format!(" NBV={nbv:.17e}");
    }
    Ok(text)
}

/// The op-amp macro as an ngspice subcircuit with pins `inp inn vcc vee out`.
fn opamp_subckt(name: &str, model: &OpAmpModel) -> Result<String, String> {
    if model.ilim.is_some() {
        return Err(format!(
            "`{name}` sets `IOLIM`, an output current limit with no exact ngspice subcircuit yet"
        ));
    }
    if model.sr.is_some() {
        return Err(format!(
            "`{name}` sets `SR`, a slew-rate limit with no exact ngspice subcircuit yet"
        ));
    }
    let rg = MACRO_GAIN_RESISTANCE;
    let gm = model.aol / rg;
    let cg = model.aol / (2.0 * core::f64::consts::PI * model.gbw * rg);
    let cm_gain = common_mode_gain(model.cmrr)?;
    let (ibias_plus, ibias_minus) = input_bias_currents(model.ibias, model.ios)?;
    let mut text = format!(".subckt {name} inp inn vcc vee out\n");
    if model.rin > 0.0 {
        text += &format!("Rin inp inn {:.17e}\n", model.rin);
    }
    if model.rin_cm > 0.0 {
        text += &format!(
            "Rinp inp vee {:.17e}\nRinn inn vee {:.17e}\n",
            model.rin_cm, model.rin_cm
        );
    }
    if model.cin_cm > 0.0 {
        text += &format!(
            "Cinp inp vee {:.17e}\nCinn inn vee {:.17e}\n",
            model.cin_cm, model.cin_cm
        );
    }
    if model.cin_diff > 0.0 {
        text += &format!("Cind inp inn {:.17e}\n", model.cin_diff);
    }
    if model.iq > 0.0 {
        text += &format!("Iq vcc vee {:.17e}\n", model.iq);
    }
    text += &format!("G1 0 p inp inn {gm:.17e}\nRg p 0 {rg:.17e}\nCg p 0 {cg:.17e}\n");
    if cm_gain > 0.0 {
        let gcm = 0.5 * gm * cm_gain;
        text += &format!("Gcmp 0 p inp vee {gcm:.17e}\nGcmm 0 p inn vcc {gcm:.17e}\n");
    }
    if model.vos != 0.0 {
        text += &format!("Ios 0 p {:.17e}\n", gm * model.vos);
    }
    if ibias_plus != 0.0 {
        text += &format!("Ibp inp vee {ibias_plus:.17e}\n");
    }
    if ibias_minus != 0.0 {
        text += &format!("Ibn inn vee {ibias_minus:.17e}\n");
    }
    let hi = if model.drop_hi == 0.0 {
        "vcc"
    } else {
        text += &format!("Vhi vcc hi {:.17e}\n", model.drop_hi);
        "hi"
    };
    let lo = if model.drop_lo == 0.0 {
        "vee"
    } else {
        text += &format!("Vlo lo vee {:.17e}\n", model.drop_lo);
        "lo"
    };
    text += &format!("Dhi p {hi} lw_clamp\nDlo {lo} p lw_clamp\n");
    text += &format!(
        "Go 0 out p 0 {:.17e}\nRo out 0 {:.17e}\n.ends\n",
        1.0 / model.rout,
        model.rout
    );
    Ok(text)
}

/// The comparator macro as an ngspice subcircuit with pins
/// `inp inn vcc vee out`.
fn comparator_subckt(name: &str, model: &ComparatorModel) -> Result<String, String> {
    let rg = MACRO_GAIN_RESISTANCE;
    let gm = model.aol / rg;
    let cq = model.aol / (2.0 * core::f64::consts::PI * model.gbw * rg);
    let cm_gain = common_mode_gain(model.cmrr)?;
    let (ibias_plus, ibias_minus) = input_bias_currents(model.ibias, model.ios)?;
    let mut text = format!(".subckt {name} inp inn vcc vee out\n");
    text += &format!("G1 vee q inn inp {gm:.17e}\nRq q vee {rg:.17e}\nCq q vee {cq:.17e}\n");
    if cm_gain > 0.0 {
        let gcm = 0.5 * gm * cm_gain;
        text += &format!("Gcmp q vee inp vee {gcm:.17e}\nGcmm q vee inn vcc {gcm:.17e}\n");
    }
    if model.vos != 0.0 {
        text += &format!("Ios q vee {:.17e}\n", gm * model.vos);
    }
    if ibias_plus != 0.0 {
        text += &format!("Ibp inp vee {ibias_plus:.17e}\n");
    }
    if ibias_minus != 0.0 {
        text += &format!("Ibn inn vee {ibias_minus:.17e}\n");
    }
    if model.vhys != 0.0 {
        text += &format!(
            "Gh vee q q vee {:.17e}\nIh q vee {:.17e}\n",
            gm * model.vhys,
            0.5 * gm * model.vhys
        );
    }
    text += "Vqh qh vee 1\nDqh q qh lw_clamp\nDql vee q lw_clamp\n";
    match model.output {
        ComparatorOutput::OpenCollector => {
            let mname = format!("lw_mout_{}", spice_identifier(name));
            text += &format!(
                "Mo out q vee vee {mname} W=1 L=1\n\
                 .model {mname} NMOS(LEVEL=1 VTO=0.5 KP={:.17e} LAMBDA=0)\n",
                2.0 / model.rout
            );
        }
        ComparatorOutput::PushPull => {
            let gp = COMPARATOR_PP_GAIN / rg;
            text += &format!(
                "Gp p 0 q vee {gp:.17e}\nIp 0 p {:.17e}\nRp p 0 {rg:.17e}\n\
                 Dph p vcc lw_clamp\nDpl vee p lw_clamp\n\
                 Go 0 out p 0 {:.17e}\nRo out 0 {:.17e}\n",
                0.5 * gp,
                1.0 / model.rout,
                model.rout
            );
        }
    }
    text += ".ends\n";
    Ok(text)
}

/// The regulator macro as an ngspice subcircuit.
///
/// The lowering in [`crate::analog::netlist`] builds the same primitives from
/// [`RegulatorModel`]; this writes that circuit once, with the pins the `X`
/// line names (`in out gnd`, `in out adj`, or `in out gnd fb`). It shares
/// `lw_clamp` with the op-amp macro and uses `lw_limit_clamp` for the softer
/// current-limit knee.
fn regulator_subckt(name: &str, model: &RegulatorModel) -> Result<String, String> {
    let adjustable_buck = model.is_adjustable_buck();
    let (pins, reference, feedback) = match model.kind {
        RegulatorKind::Linear => ("in out gnd", "gnd", None),
        RegulatorKind::LinearAdjustable => ("in out adj", "adj", None),
        RegulatorKind::Buck if adjustable_buck => ("in out gnd fb", "gnd", Some("fb")),
        RegulatorKind::Buck => ("in out gnd", "gnd", None),
    };
    let setpoint = if adjustable_buck {
        model.vref
    } else {
        model.setpoint()
    };
    if setpoint <= 0.0 {
        return Err(format!(
            "`{name}` has no positive set point; a regulator needs VOUT or VREF"
        ));
    }
    let ra = MACRO_GAIN_RESISTANCE;
    let mut text = format!(".subckt {name} {pins}\n");
    text += &format!("Rlw_ra lw_a 0 {ra:.17e}\n");
    match feedback {
        // AOL/Ra · (VREF − (v(fb) − v(ref))) into the set point.
        Some(fb) => {
            let gm = model.aol / ra;
            text += &format!(
                "Ilw_ref 0 lw_a {:.17e}\nGlw_err lw_a 0 {fb} {reference} {gm:.17e}\n",
                gm * model.vref
            );
        }
        None => {
            let base = setpoint - model.line * (setpoint + model.vdo);
            text += &format!("Ilw_set 0 lw_a {:.17e}\n", base / ra);
            if model.line != 0.0 {
                text += &format!("Glw_line 0 lw_a in {reference} {:.17e}\n", model.line / ra);
            }
        }
    }
    // Dropout: lw_hd = max(DMAX·(v(in) − v(ref)) − VDO, 0), clamped to ground.
    text += &format!(
        "Elw_h lw_h0 0 in {reference} {:.17e}\n\
         Vlw_h lw_h0 lw_h1 {:.17e}\n\
         Rlw_h lw_h1 lw_hf 1e3\n\
         Dlw_hz 0 lw_hf lw_clamp\n\
         Elw_hd lw_hd 0 lw_hf 0 1\n\
         Dlw_d lw_a lw_hd lw_clamp\n",
        model.dmax, model.vdo
    );
    // Output: v(oi) = v(ref) + v(a), behind ROUT.
    text += &format!(
        "Elw_o lw_oi {reference} lw_a 0 1\nRlw_o lw_oi out {:.17e}\n",
        model.rout
    );
    // Current limit: the clamp conducts once I(out) passes ILIM. The output
    // current is the branch current of the output E, as in-core.
    let k = REGULATOR_LIMIT_GAIN;
    text += &format!(
        "Hlw_m lw_m 0 Elw_o {k:.17e}\n\
         Elw_l lw_l0 lw_m lw_a 0 1\n\
         Vlw_l lw_l1 lw_l0 {:.17e}\n\
         Dlw_l lw_a lw_l1 lw_limit_clamp\n",
        k * model.ilim
    );
    // Input current: a linear part passes the output current back; a buck
    // draws the output power at the converter's efficiency.
    if model.kind == RegulatorKind::Buck {
        text += &format!(
            "Blw_in in {reference} I = -(v(out)-v({reference}))*i(Elw_o)/\
             ({:.17e}*max(v(in)-v({reference}),{POWER_SINK_VMIN:.17e}))\n",
            model.eff
        );
    } else {
        text += &format!("Flw_in in {reference} Elw_o -1\n");
    }
    // Quiescent (or adjust-pin) current, in proportion to regulation.
    if model.iq > 0.0 {
        match feedback {
            Some(fb) => {
                text += &format!(
                    "Glw_q in {reference} {fb} {reference} {:.17e}\n",
                    model.iq / model.vref
                )
            }
            None => text += &format!("Glw_q in {reference} lw_a 0 {:.17e}\n", model.iq / setpoint),
        }
    }
    text += ".ends\n";
    Ok(text)
}

/// `10^(−CMRR/20)`, the in-core rule, or zero for an ideal input.
fn common_mode_gain(cmrr_db: Option<f64>) -> Result<f64, String> {
    let Some(cmrr_db) = cmrr_db else {
        return Ok(0.0);
    };
    if !cmrr_db.is_finite() || cmrr_db < 0.0 {
        return Err(format!(
            "CMRR must be finite and non-negative, got {cmrr_db}"
        ));
    }
    Ok(libm::pow(10.0, -cmrr_db / 20.0))
}

/// `IBIAS ± IOS/2`, the in-core split, as `(in+, in−)`.
fn input_bias_currents(ibias: f64, ios: f64) -> Result<(f64, f64), String> {
    let half = 0.5 * ios;
    let (plus, minus) = (ibias + half, ibias - half);
    if !plus.is_finite() || !minus.is_finite() {
        return Err(format!(
            "IBIAS {ibias} and IOS {ios} produce a non-finite input current"
        ));
    }
    Ok((plus, minus))
}

/// A model or subcircuit name safe to spell inside another identifier.
fn spice_identifier(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Start the native ngspice host for an `adapter: analog` model.
pub fn build_native_analog_adapter(
    config: &CosimModelConfig,
    base_dir: &Path,
    part_packs: &PartPackRegistry,
) -> SimResult<Box<dyn CosimAdapter>> {
    let translation = translate_analog_model_with_registry(config, base_dir, part_packs)
        .map_err(SimulationError::Other)?;
    let spec = NgspiceModelSpec::from_config_and_netlist(
        &translation.config,
        PathBuf::from(translation.config.model.as_deref().unwrap_or_default()),
        translation.netlist.clone(),
    )
    .map_err(SimulationError::Other)?;
    let source_pin = CosimSourcePin::spice_netlist_inline(&translation.netlist);
    let host = build_native_adapter_from_spec(&translation.config, &spec, source_pin)?;
    Ok(analog_on_ngspice_host(config, translation, host))
}

/// Put an ngspice host built from `translation.config` (the native process,
/// or the browser callback) behind the `adapter: analog` input contract of
/// `config`. The run report pins the translated deck.
pub fn analog_on_ngspice_host(
    config: &CosimModelConfig,
    translation: NgspiceTranslation,
    host: Box<dyn CosimAdapter>,
) -> Box<dyn CosimAdapter> {
    Box::new(AnalogOnNgspice {
        host,
        model_id: config.id.clone(),
        source_pin: CosimSourcePin::spice_netlist_inline(&translation.netlist),
        inputs: translation.inputs,
        primed: false,
    })
}

/// The ngspice host behind the `adapter: analog` input contract.
struct AnalogOnNgspice {
    host: Box<dyn CosimAdapter>,
    model_id: String,
    source_pin: CosimSourcePin,
    inputs: BTreeMap<String, RoutedInput>,
    /// The host has seen its `(time_ns = 0, dt_ns = 0)` initialization step.
    primed: bool,
}

impl CosimAdapter for AnalogOnNgspice {
    fn step(&mut self, mut step: CosimStep) -> SimResult<CosimStepResult> {
        // In-core solves the operating point from the netlist's DC values
        // before any input arrives. Flex sends that initialization step; a
        // machine session does not, and its first `.tran` would solve the
        // operating point with the first boundary's inputs instead (an RC
        // node already charged). Prime with no inputs, so either host uses
        // each source's `default_value`, the netlist value.
        if !std::mem::replace(&mut self.primed, true) && (step.time_ns, step.dt_ns) != (0, 0) {
            self.host.step(CosimStep {
                time_ns: 0,
                dt_ns: 0,
                inputs: Default::default(),
            })?;
        }
        for (name, value) in step.inputs.iter_mut() {
            let (CosimSignalValue::Bool(level), Some(input)) = (&*value, self.inputs.get(name))
            else {
                continue;
            };
            if input.logic {
                continue;
            }
            let volts = input.boolean_volts.ok_or_else(|| {
                SimulationError::Other(format!(
                    "analog model '{}' input `{name}` is a boolean, but it does not drive a voltage source",
                    self.model_id
                ))
            })?;
            *value = CosimSignalValue::F64(if *level { volts } else { 0.0 });
        }
        self.host.step(step)
    }

    fn attach_analog_trace(&mut self, trace: &AnalogTraceHandle, channel_prefix: &str) {
        self.host.attach_analog_trace(trace, channel_prefix);
    }

    fn input_initial_value(&self, name: &str) -> Option<CosimSignalValue> {
        self.inputs.get(name)?.initial.map(CosimSignalValue::F64)
    }

    /// A switch control is boolean; every other routed input is numeric.
    fn input_kind(&self, name: &str) -> Option<CosimInputKind> {
        Some(if self.inputs.get(name)?.switch {
            CosimInputKind::Bool
        } else {
            CosimInputKind::Number
        })
    }

    fn input_unit(&self, name: &str) -> Option<&str> {
        Some(self.inputs.get(name)?.unit)
    }

    fn source_pin(&self) -> Option<CosimSourcePin> {
        Some(self.source_pin.clone())
    }
}

/// The control source that holds an NTC resistor's temperature.
fn ntc_control_source(resistor: &str) -> String {
    format!("Vlw_{}_degc", resistor.to_ascii_lowercase())
}

/// The control source that holds a routed switch control, in volts.
fn switch_control_source(input: &str) -> String {
    format!("Vlw_{}_ctl", input.to_ascii_lowercase())
}

/// Switches closed by a routed input rather than by a node voltage.
fn digital_switches(circuit: &Circuit) -> impl Iterator<Item = &Switch> {
    circuit
        .switches
        .iter()
        .filter(|s| s.voltage.is_none() && !s.ctrl.is_empty())
}

/// What [`ngspice_deck`] needs beyond the model, its deck and its nodes.
#[derive(Clone, Copy)]
struct DeckContext<'a> {
    method: &'a str,
    tstep_ns: f64,
    vdd: f64,
    sensed_diodes: &'a std::collections::BTreeSet<String>,
    curves: &'a BTreeMap<String, ResistorCurve>,
    /// `.model` and `.subckt` text for the in-core library cards the deck
    /// names, so ngspice reads the same devices.
    definitions: &'a str,
}

/// The deck as ngspice reads it.
fn ngspice_deck(
    id: &str,
    deck: &str,
    circuit: &Circuit,
    ctx: &DeckContext<'_>,
) -> Result<String, String> {
    let DeckContext {
        method,
        tstep_ns,
        vdd,
        sensed_diodes,
        curves,
        definitions,
    } = *ctx;
    let node = |node: NodeRef| match node {
        None => "0".to_string(),
        Some(index) => circuit.node_name(index).to_ascii_lowercase(),
    };
    let mut out = format!("* labwired analog model {id}\n");
    let mut controls = std::collections::BTreeSet::new();
    let mut lines = deck.lines().peekable();
    while let Some(line) = lines.next() {
        // In-core cuts a `;`/`$` comment anywhere, then reads the head token;
        // ngspice needs a space before the comment.
        let code = line[..line.find([';', '$']).unwrap_or(line.len())].trim_end();
        let name = code.split_whitespace().next().unwrap_or("");
        if IGNORED_DIRECTIVES
            .iter()
            .any(|directive| name.eq_ignore_ascii_case(directive))
        {
            continue;
        }
        if !name.starts_with(['*', '.'])
            && code
                .split_whitespace()
                .any(|token| token.eq_ignore_ascii_case("ground"))
        {
            return Err(format!(
                "`{name}` uses node `ground`, which ngspice does not read as node 0; write `0`"
            ));
        }
        let continued = lines
            .peek()
            .is_some_and(|next| next.trim_start().starts_with('+'));
        if let Some(switch) = digital_switches(circuit).find(|s| s.name.eq_ignore_ascii_case(name))
        {
            if continued {
                return Err(format!(
                    "switch `{name}` continues on a `+` line; write it on one line"
                ));
            }
            let control = switch_control_source(&switch.ctrl);
            let control_node = control[1..].to_ascii_lowercase();
            let model = format!("lw_sw_{}", switch.name.to_ascii_lowercase());
            out += &format!(
                "{name} {a} {b} {control_node} 0 {model}\n\
                 .model {model} sw(vt={vt:e} vh=0 ron={ron:e} roff={roff:e})\n",
                name = switch.name,
                a = node(switch.a),
                b = node(switch.b),
                vt = vdd / 2.0,
                ron = switch.ron,
                roff = switch.roff,
            );
            if controls.insert(control.clone()) {
                out += &format!("{control} {control_node} 0 dc 0\n");
            }
            continue;
        }
        if sensed_diodes.contains(&name.to_ascii_lowercase()) {
            let sense = diode_sense_source(name);
            let sense_node = sense[1..].to_ascii_lowercase();
            let mut tokens: Vec<&str> = code.split_whitespace().collect();
            if tokens.len() < 3 {
                return Err(format!(
                    "probed diode `{name}` continues on a `+` line; write its nodes on one line"
                ));
            }
            let anode = std::mem::replace(&mut tokens[1], &sense_node);
            out += &format!("{}\n{sense} {anode} {sense_node} dc 0\n", tokens.join(" "));
            continue;
        }
        if let Some((resistor, curve)) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .and_then(|r| Some((r, curves.get(&r.name.to_ascii_lowercase())?)))
        {
            if continued {
                return Err(format!(
                    "resistor `{name}` continues on a `+` line; write it on one line"
                ));
            }
            let (a, b) = (node(resistor.a), node(resistor.b));
            let control_node = curve.control[1..].to_ascii_lowercase();
            out += &format!(
                "B{name} {a} {b} I=V({a},{b})/({ohms})\n{control} {control_node} 0 dc {reference:e}\n",
                name = resistor.name,
                ohms = curve.ohms.replace("{v}", &format!("V({control_node})")),
                control = curve.control,
                reference = curve.reference,
            );
            continue;
        }
        let Some((resistor, ntc)) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .and_then(|r| r.ntc.map(|ntc| (r, ntc)))
        else {
            out += code;
            out.push('\n');
            continue;
        };
        if continued {
            return Err(format!(
                "NTC resistor `{name}` continues on a `+` line; write it on one line"
            ));
        }
        let (a, b) = (node(resistor.a), node(resistor.b));
        let control = ntc_control_source(&resistor.name);
        let control_node = control[1..].to_ascii_lowercase();
        out += &format!(
            "B{name} {a} {b} I=V({a},{b})/({ohms:e}*exp({beta:e}*(1/(V({control_node})+273.15)-1/({tnom:e}+273.15))))\n\
             {control} {control_node} 0 dc {temp:e}\n",
            name = resistor.name,
            ohms = resistor.ohms,
            beta = ntc.beta,
            tnom = ntc.nominal_temperature_celsius,
            temp = ntc.temperature_celsius,
        );
    }
    out += definitions;
    out += &format!(".options temp=26.85 tnom=26.85 method={method}\n");
    out += &tran_line(tstep_ns, NATIVE_TSTOP_S);
    out += ".end\n";
    Ok(out)
}

/// A `config.thermistors` or `config.photoresistors` entry as ngspice reads it.
struct ResistorCurve {
    input: String,
    /// The control source that holds the input value in volts.
    control: String,
    /// The resistance in ohms, with `{v}` for the control voltage.
    ohms: String,
    unit: &'static str,
    reference: f64,
    min: f64,
    max: f64,
}

/// Every `config.thermistors` and `config.photoresistors` entry, by
/// lowercase resistor name, after the checks in-core makes.
fn resistor_curves(
    config: &HashMap<String, Value>,
    circuit: &Circuit,
) -> Result<BTreeMap<String, ResistorCurve>, String> {
    fn entries<T: serde::de::DeserializeOwned>(
        config: &HashMap<String, Value>,
        key: &str,
    ) -> Result<BTreeMap<String, T>, String> {
        config.get(key).map_or(Ok(BTreeMap::new()), |value| {
            serde_yaml::from_value(value.clone()).map_err(|error| format!("config.{key}: {error}"))
        })
    }
    let thermistors = entries::<ThermistorConfig>(config, "thermistors")?;
    let photoresistors = entries::<PhotoresistorConfig>(config, "photoresistors")?;
    let mut curves = BTreeMap::new();
    let mut add =
        |kind: &str, input: &str, resistor: &str, r_ref: f64, mut curve: ResistorCurve| {
            let found = circuit
                .resistors
                .iter()
                .find(|r| r.name.eq_ignore_ascii_case(resistor))
                .ok_or_else(|| format!("{kind} `{input}` names missing resistor `{resistor}`"))?;
            if !found.ohms.is_finite() || (found.ohms - r_ref).abs() > r_ref * 1e-9 {
                return Err(format!(
                    "{kind} `{input}` initial resistor must match r_ref_ohms"
                ));
            }
            if found.ntc.is_some() {
                return Err(format!("resistor `{resistor}` has multiple routed owners"));
            }
            curve.control = format!("Vlw_{}_{}", found.name.to_ascii_lowercase(), curve.control);
            if curves
                .values()
                .any(|existing: &ResistorCurve| existing.input == input)
            {
                return Err(format!("input `{input}` is assigned more than once"));
            }
            match curves.insert(found.name.to_ascii_lowercase(), curve) {
                Some(_) => Err(format!("resistor `{resistor}` has multiple routed owners")),
                None => Ok(()),
            }
        };
    for (input, model) in thermistors {
        model.validate().map_err(|error| error.to_string())?;
        let curve = ResistorCurve {
            input: input.clone(),
            control: "degc".into(),
            ohms: format!(
                "{:e}*exp({:e}*(1/({{v}}+273.15)-1/({:e}+273.15)))",
                model.r_ref_ohms, model.beta_kelvin, model.reference_c
            ),
            unit: "°C",
            reference: model.reference_c,
            min: model.min_c,
            max: model.max_c,
        };
        add(
            "thermistor",
            &input,
            &model.resistor,
            model.r_ref_ohms,
            curve,
        )?;
    }
    for (input, model) in photoresistors {
        model.validate().map_err(|error| error.to_string())?;
        let curve = ResistorCurve {
            input: input.clone(),
            control: "lux".into(),
            // ngspice steps sources up from 0 V for the operating point,
            // where `pow(0, -gamma)` fails; `min_lux` holds the base positive
            // and a routed value below it stops the run first.
            ohms: format!(
                "{:e}*pow(max({{v}},{:e})/{:e},{:e})",
                model.r_ref_ohms, model.min_lux, model.reference_lux, -model.gamma
            ),
            unit: "lx",
            reference: model.reference_lux,
            min: model.min_lux,
            max: model.max_lux,
        };
        add(
            "photoresistor",
            &input,
            &model.resistor,
            model.r_ref_ohms,
            curve,
        )?;
    }
    Ok(curves)
}

/// The 0 V source in series with a probed diode's anode.
fn diode_sense_source(diode: &str) -> String {
    format!("Vlw_{}_i", diode.to_ascii_lowercase())
}

/// The ngspice vector a probe reads: `v(node)`, or `i(…)` of a V, L, E or H
/// branch. `i(D…)` reads the diode's sense source and adds the diode to
/// `sensed_diodes`.
fn probe_vector(
    probe: &str,
    circuit: &Circuit,
    sensed_diodes: &mut std::collections::BTreeSet<String>,
) -> Option<String> {
    let probe = probe.trim().to_ascii_lowercase();
    let inner = |prefix: &str| {
        probe
            .strip_prefix(prefix)?
            .strip_suffix(')')
            .map(str::trim)
            .filter(|inner| !inner.is_empty() && !inner.contains(','))
    };
    if let Some(node) = inner("v(") {
        return Some(node.to_string());
    }
    let element = inner("i(")?;
    if element.starts_with(['v', 'l', 'e', 'h']) {
        return Some(format!("{element}#branch"));
    }
    circuit
        .diodes
        .iter()
        .any(|diode| diode.name.eq_ignore_ascii_case(element))
        .then(|| {
            sensed_diodes.insert(element.to_string());
            format!(
                "{}#branch",
                diode_sense_source(element).to_ascii_lowercase()
            )
        })
}

fn number(config: &HashMap<String, Value>, key: &str, default: f64) -> Result<f64, String> {
    match config.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| format!("config.{key} must be a positive number")),
    }
}

fn string_map(
    config: &HashMap<String, Value>,
    key: &str,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let Some(value) = config.get(key) else {
        return Ok(Default::default());
    };
    value
        .as_mapping()
        .ok_or_else(|| format!("config.{key} must be a mapping"))?
        .iter()
        .map(|(k, v)| match (k.as_str(), v.as_str()) {
            (Some(k), Some(v)) => Ok((k.to_string(), v.to_string())),
            _ => Err(format!("config.{key} must map strings to strings")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(yaml: &str) -> CosimModelConfig {
        serde_yaml::from_str(yaml).expect("model yaml")
    }

    #[test]
    fn an_ntc_divider_becomes_a_b_source_with_a_routed_control() {
        let translation = translate_analog_model(
            &model(
                "id: ntc\nadapter: analog\nstep_ns: 1000\ninputs: { temperature: env.c }\noutputs: { v: board.analog.pa1_volts }\nconfig:\n  netlist_text: |\n    Vcc vcc 0 dc 3.3\n    Rntc vcc sense 10k beta=3950 tnom=25 temp=25\n    Rpull sense 0 10k\n  probes: { v: \"v(sense)\" }\n  sources: { temperature: Rntc }\n",
            ),
            Path::new("."),
        )
        .expect("translates");
        let deck = &translation.netlist;
        assert!(deck.starts_with("* labwired analog model ntc\nVcc vcc 0 dc 3.3\n"));
        assert!(deck.contains("BRntc vcc sense I=V(vcc,sense)/(1e4*exp(3.95e3*(1/(V(lw_rntc_degc)+273.15)-1/(2.5e1+273.15))))\n"), "{deck}");
        assert!(
            deck.contains("Vlw_rntc_degc lw_rntc_degc 0 dc 2.5e1\n"),
            "{deck}"
        );
        assert!(
            deck.contains("method=gear maxord=1\n.tran 100n 1000 0 100n\n.end\n"),
            "{deck}"
        );
        // The browser path stops after 1e6 output steps.
        let mut browser = translation.clone();
        browser.limit_output_steps(MAX_BROWSER_OUTPUT_STEPS);
        assert!(
            browser.netlist.contains("\n.tran 100n 0.1 0 100n\n.end\n"),
            "{}",
            browser.netlist
        );
        let source = &translation.config.config["input_sources"]["temperature"];
        assert_eq!(source["element"].as_str(), Some("Vlw_rntc_degc"));
        assert_eq!(source["default_value"].as_f64(), Some(25.0));
        assert_eq!(
            translation.config.config["output_nodes"]["v"]["node"].as_str(),
            Some("sense")
        );
    }

    #[test]
    fn a_gpio_route_scales_a_logic_level_by_vdd() {
        let translation = translate_analog_model(
            &model(
                "id: rc\nadapter: analog\nstep_ns: 1000\ninputs: { gpio: board.gpio.pa5 }\noutputs: { v: board.analog.pa0_volts }\nconfig:\n  netlist_text: \"Vgpio in 0 dc 0\\nR1 in out 10k\\nC1 out 0 100n\\n\"\n  vdd: 5\n  integration: trap\n  probes: { v: \"v(out)\" }\n  sources: { gpio: Vgpio }\n",
            ),
            Path::new("."),
        )
        .expect("translates");
        let source = &translation.config.config["input_sources"]["gpio"];
        assert_eq!(source["scale"].as_f64(), Some(5.0));
        assert_eq!(source["default_value"].as_bool(), Some(false));
        assert!(translation.netlist.contains("method=trap\n"));
    }

    /// The pad pattern board-config compiles: a routed pad drive through a
    /// routed switch, a pad read back on `board.gpio_in`, a probed LED.
    #[test]
    fn a_routed_switch_a_gpio_in_output_and_a_diode_probe_translate() {
        let translation = translate_analog_model(
            &model(
                "id: pad\nadapter: analog\nstep_ns: 1000\ninputs: { drv: board.gpio_pad.pb5, ctl: board.gpio_driven.pb5, touch: ui.touch.pressed, pv: board.gpio_pad_volts.pa5 }\noutputs: { in_pb5: board.gpio_in.pb5 }\nconfig:\n  vdd: 5\n  netlist_text: |\n    Vdrv d 0 dc 0\n    Sdrv d pad ctl ron=25 roff=1e12\n    Stouch pad f touch ron=1k roff=1e12\n    Sidle pad 0 unrouted ron=1 roff=1e12\n    Spv pad 0 pv ron=1 roff=1e12\n    Dled pad 0 LED\n    .model LED D (IS=2e-18 N=2)\n  probes: { in_pb5: \"v(pad)\", led: \"i(Dled)\" }\n  trace: [\"i(Vdrv)\"]\n  sources: { drv: Vdrv }\n",
            ),
            Path::new("."),
        )
        .expect("translates");
        let deck = &translation.netlist;
        for line in [
            "Sdrv d pad lw_ctl_ctl 0 lw_sw_sdrv\n.model lw_sw_sdrv sw(vt=2.5e0 vh=0 ron=2.5e1 roff=1e12)\nVlw_ctl_ctl lw_ctl_ctl 0 dc 0\n",
            "Stouch pad f lw_touch_ctl 0 lw_sw_stouch\n",
            // An unrouted control holds the switch open, as in-core.
            "Sidle pad 0 lw_unrouted_ctl 0 lw_sw_sidle\n",
            "Vlw_unrouted_ctl lw_unrouted_ctl 0 dc 0\n",
            "Dled lw_dled_i 0 LED\nVlw_dled_i pad lw_dled_i dc 0\n",
        ] {
            assert!(deck.contains(line), "{line}\n{deck}");
        }
        let config = &translation.config.config;
        let ctl = &config["input_sources"]["ctl"];
        assert_eq!(ctl["element"].as_str(), Some("Vlw_ctl_ctl"));
        assert_eq!(ctl["scale"].as_f64(), Some(5.0));
        assert_eq!(ctl["default_value"].as_bool(), Some(false));
        let touch = &config["input_sources"]["touch"];
        assert_eq!(touch["scale"].as_f64(), Some(1.0));
        assert_eq!(touch["default_value"].as_f64(), Some(0.0));
        // Pad volts are a number on a board route, not a logic level.
        let pv = &config["input_sources"]["pv"];
        assert_eq!(pv["scale"].as_f64(), Some(1.0));
        assert_eq!(pv["default_value"].as_f64(), Some(0.0));
        assert!(!translation.inputs["pv"].logic);
        // The runtime adapter reads the same route the same way.
        super::super::ngspice::validate_input_sources(&translation.config)
            .expect("the adapter accepts the translated input sources");
        assert!(translation.inputs["touch"].switch);
        assert_eq!(translation.inputs["touch"].boolean_volts, Some(5.0));
        assert!(!translation.inputs["drv"].switch);
        assert!(!config["input_sources"]
            .as_mapping()
            .unwrap()
            .contains_key("unrouted"));
        // Volts reach the board, which applies the chip's input thresholds.
        assert_eq!(
            translation.config.outputs["in_pb5"],
            "analog.gpio_in_volts.pb5"
        );
        assert!(config["output_nodes"]["in_pb5"].get("threshold").is_none());
        assert_eq!(
            config["output_nodes"]["led"]["node"].as_str(),
            Some("vlw_dled_i#branch")
        );
        assert_eq!(
            config["trace_amps"],
            serde_yaml::from_str::<Value>("[led, i(Vdrv)]").unwrap()
        );
        assert_eq!(
            config["trace_volts"],
            serde_yaml::from_str::<Value>("[in_pb5]").unwrap()
        );
    }

    /// Board routes that read a boolean are logic; pad volts are a number.
    #[test]
    fn logic_routes_are_the_boolean_board_reads() {
        use super::super::ngspice::is_logic_route;
        for route in [
            "board.gpio.pa5",
            "board.gpio_output.pa5",
            "board.gpio_in.pa5",
            "board.gpio_pad.pa5",
            "board.gpio_driven.pa5",
        ] {
            assert!(is_logic_route(route), "{route}");
        }
        for route in [
            "board.gpio_pad_volts.pa5",
            "board.analog.pa0_volts",
            "ui.touch.pressed",
        ] {
            assert!(!is_logic_route(route), "{route}");
        }
    }

    /// A `trace` expression named like a probe is that probe's channel, and
    /// never replaces the vector the probe's route reads.
    #[test]
    fn a_trace_expression_named_like_a_probe() {
        let translate = |probe: &str| {
            translate_analog_model(
                &model(&format!("id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ \"v(a)\": x.v }}\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a b 1k\\nR2 b 0 1k\\n\"\n  probes: {{ \"v(a)\": \"{probe}\" }}\n  trace: [\"v(a)\"]\n")),
                Path::new("."),
            )
        };
        let translation = translate("v(a)").expect("one channel");
        assert_eq!(
            translation.config.config["trace_volts"],
            serde_yaml::from_str::<Value>("[v(a)]").unwrap()
        );
        let error = translate("v(b)").unwrap_err();
        assert!(error.contains("reads another vector"), "{error}");
    }

    /// A thermistor or photoresistor curve becomes a B source read from a
    /// control source at the curve's reference, and its range stops the run.
    #[test]
    fn resistor_curves_become_b_sources_with_their_ranges() {
        let translate = |curve: &str| {
            translate_analog_model(
                &model(&format!("id: m\nadapter: analog\nstep_ns: 1000\ninputs: {{ x: env.x }}\noutputs: {{ v: y.v }}\nconfig:\n  netlist_text: \"V1 a 0 dc 3.3\\nR1 a b 10k\\nRS b 0 15k\\n\"\n  probes: {{ v: \"v(b)\" }}\n{curve}")),
                Path::new("."),
            )
        };
        let ldr = translate("  photoresistors: { x: { resistor: RS, r_ref_ohms: 15000, reference_lux: 10, gamma: 0.6, min_lux: 1, max_lux: 100 } }\n")
            .expect("photoresistor translates");
        assert!(
            ldr.netlist.contains("BRS b 0 I=V(b,0)/(1.5e4*pow(max(V(lw_rs_lux),1e0)/1e1,-6e-1))\nVlw_rs_lux lw_rs_lux 0 dc 1e1\n"),
            "{}",
            ldr.netlist
        );
        assert!(!ldr.netlist.contains("RS b 0 15k"), "{}", ldr.netlist);
        assert_eq!(ldr.inputs["x"].unit, "lx");
        assert_eq!(ldr.inputs["x"].initial, Some(10.0));
        assert_eq!(ldr.inputs["x"].boolean_volts, None);
        assert_eq!(
            ldr.config.config["input_ranges"],
            serde_yaml::from_str::<Value>("{ x: { min: 1.0, max: 100.0, unit: lx } }").unwrap()
        );
        assert_eq!(
            ldr.config.config["input_sources"]["x"]["element"],
            Value::from("Vlw_rs_lux")
        );

        let ntc = translate("  thermistors: { x: { resistor: RS, r_ref_ohms: 15000, beta_kelvin: 3380, reference_c: 25, min_c: 10, max_c: 60 } }\n")
            .expect("thermistor translates");
        assert!(
            ntc.netlist.contains("BRS b 0 I=V(b,0)/(1.5e4*exp(3.38e3*(1/(V(lw_rs_degc)+273.15)-1/(2.5e1+273.15))))\nVlw_rs_degc lw_rs_degc 0 dc 2.5e1\n"),
            "{}",
            ntc.netlist
        );
        assert_eq!(ntc.inputs["x"].unit, "°C");

        for (curve, expected) in [
            ("  photoresistors: { x: { resistor: RX, r_ref_ohms: 15000, reference_lux: 10, gamma: 0.6, min_lux: 1, max_lux: 100 } }\n", "names missing resistor `RX`"),
            ("  photoresistors: { x: { resistor: RS, r_ref_ohms: 10000, reference_lux: 10, gamma: 0.6, min_lux: 1, max_lux: 100 } }\n", "initial resistor must match r_ref_ohms"),
            ("  photoresistors: { x: { resistor: RS, r_ref_ohms: 15000, reference_lux: 10, gamma: 0.6, min_lux: 20, max_lux: 100 } }\n", "valid positive illuminance range"),
            ("  sources: { x: RS }\n  photoresistors: { x: { resistor: RS, r_ref_ohms: 15000, reference_lux: 10, gamma: 0.6, min_lux: 1, max_lux: 100 } }\n", "assigned more than once"),
        ] {
            let error = translate(curve).unwrap_err();
            assert!(error.contains(expected), "{curve}: {error}");
        }
    }

    #[test]
    fn what_ngspice_cannot_express_is_refused_by_name() {
        let refused = |config: &str, expected: &str| {
            let yaml = format!(
                "id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ v: board.analog.pa0_volts }}\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a 0 1k\\n\"\n  probes: {{ v: \"v(a)\" }}\n{config}"
            );
            let error = translate_analog_model(&model(&yaml), Path::new(".")).unwrap_err();
            assert!(error.contains(expected), "{error}");
        };
        refused("  trace: [\"i(R1)\"]\n", "probe `i(R1)` is not");
        refused(
            "  untranslated: 1\n",
            "config.untranslated has no ngspice translation",
        );
        let error = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a b 1k\\nR2 b 0 1k\\n\"\n  probes: { v: \"v(a,b)\" }\n"),
            Path::new("."),
        )
        .unwrap_err();
        assert!(error.contains("probe `v(a,b)`"), "{error}");
        let error = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\ninputs: { pin: board.gpio.pa5 }\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"V1 a 0 dc 1.2\\nR1 a 0 1k\\n\"\n  probes: { v: \"v(a)\" }\n  sources: { pin: V1 }\n"),
            Path::new("."),
        )
        .unwrap_err();
        assert!(error.contains("neither 0 nor vdd"), "{error}");
        let error = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"V1 a ground dc 1\\nR1 a ground 1k\\n\"\n  probes: { v: \"v(a)\" }\n"),
            Path::new("."),
        )
        .unwrap_err();
        assert!(error.contains("node `ground`"), "{error}");
        for (netlist, sources, extra, expected) in [
            (".temp 50", "{}", "", "temperature"),
            (
                "V2 b 0 sin(0 1 1k)",
                "{ drive: V2 }",
                "",
                "transient function",
            ),
            (
                "",
                "{}",
                "  input_sampling: previous_boundary\n",
                "no target",
            ),
            ("R2 b 0 -1k", "{ load: R2 }", "", "positive finite"),
            (
                "S1 a 0 other ron=1 roff=1e9",
                "{ other: V1 }",
                "",
                "both drives a source and controls switch `S1`",
            ),
            ("R2 b 0 1e-320", "{ load: R2 }", "", "finite conductance"),
        ] {
            let error = translate_analog_model(
                &model(&format!("id: m\nadapter: analog\nstep_ns: 1000\ninputs: {{ other: bench.x }}\noutputs: {{ v: x.v }}\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a 0 1k\\n{netlist}\\n\"\n  probes: {{ v: \"v(a)\" }}\n  sources: {sources}\n{extra}")),
                Path::new("."),
            )
            .unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }

    /// What in-core ignores, the translation drops: an unrelated route, a
    /// source with no route, and directives such as `.tran` and `.save`.
    #[test]
    fn what_in_core_ignores_is_dropped() {
        let translation = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\ninputs: { other: bench.x }\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a 0 1k$ground return\\n.options reltol=1e-6\\n.tran 1u 1m\\n.save;v(a)\\n.tran$x\\n.end;done\\n\"\n  probes: { v: \"v(a)\" }\n  sources: { drive: V1 }\n"),
            Path::new("."),
        )
        .expect("translates");
        assert!(translation.config.inputs.is_empty());
        assert!(translation.config.config["input_sources"]
            .as_mapping()
            .unwrap()
            .is_empty());
        let deck = &translation.netlist;
        assert!(
            !deck.contains(".save")
                && !deck.contains(".tran 1u")
                && !deck.contains("reltol")
                && deck.contains("R1 a 0 1k\n"),
            "{deck}"
        );
        assert_eq!(deck.matches(".end").count(), 1, "{deck}");
        assert_eq!(deck.matches(".tran").count(), 1, "{deck}");
    }

    /// The in-core library cards become the equivalent ngspice text: a
    /// built-in diode one `.model` line with its calibrated parameters, an
    /// op-amp and a comparator the documented macro as a `.subckt`, and a
    /// regulator its lowering as a `.subckt`.
    #[test]
    fn library_cards_become_models_and_subcircuits() {
        let translation = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"Vcc vcc 0 dc 5\\nVee vee 0 dc -5\\nVin in 0 dc 0\\nRin in inn 10k\\nR2 inn 0 10k\\nXU1 0 inn vcc vee out LM358\\nXU2 out inn vcc 0 cmp LM393\\nRp vcc cmp 10k\\nD1 0 out 1N4733A\\n\"\n  probes: { v: \"v(out)\" }\n"),
            Path::new("."),
        )
        .expect("translates");
        let deck = &translation.netlist;
        assert!(deck.contains(".subckt LM358 inp inn vcc vee out"), "{deck}");
        assert!(deck.contains(".subckt LM393 inp inn vcc vee out"), "{deck}");
        assert!(deck.contains(".model 1N4733A D("), "{deck}");
        assert!(
            deck.contains(".model 1N4733A D(") && deck.contains(" BV="),
            "the zener keeps its breakdown voltage: {deck}"
        );
        assert!(deck.contains(".model lw_clamp D("), "{deck}");
        assert!(deck.contains("Dhi p hi lw_clamp"), "{deck}");
        assert!(
            deck.contains(".model lw_mout_lm393 NMOS(LEVEL=1 VTO=0.5"),
            "{deck}"
        );
    }

    /// Every regulator shape writes the documented lowering: an `LDO`, an
    /// `LDOADJ` and the fixed and adjustable `BUCK`. The pins match the `X`
    /// line the netlist names, and the shared clamps keep their own models.
    #[test]
    fn regulator_cards_become_subcircuits_with_their_pins() {
        let deck_for = |netlist: &str| {
            let translation = translate_analog_model(
                &model(&format!("id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ v: x.v }}\nconfig:\n  netlist_text: \"{netlist}\"\n  probes: {{ v: \"v(out)\" }}\n")),
                Path::new("."),
            )
            .expect("translates");
            translation.netlist
        };
        let ldo = deck_for("Vin in 0 dc 9\\nXU1 in out 0 AMS1117-3.3\\nRl out 0 330\\n");
        assert!(ldo.contains(".subckt AMS1117-3.3 in out gnd"), "{ldo}");
        assert!(ldo.contains("Flw_in in gnd Elw_o -1"), "{ldo}");
        assert!(ldo.contains(".model lw_limit_clamp D("), "{ldo}");
        let adj =
            deck_for("Vin in 0 dc 9\\nXU3 in out adj LM317\\nR1 out adj 240\\nR2 adj 0 720\\n");
        assert!(adj.contains(".subckt LM317 in out adj"), "{adj}");
        let buck = deck_for(
            "Vin in 0 dc 9\\nXU2 in out 0 fb MP1584\\nR1 out fb 52.5k\\nR2 fb 0 10k\\nRl out 0 5\\n",
        );
        assert!(buck.contains(".subckt MP1584 in out gnd fb"), "{buck}");
        assert!(buck.contains("Glw_err lw_a 0 fb gnd"), "{buck}");
        assert!(buck.contains("Blw_in in gnd I = "), "{buck}");
    }

    /// A card whose macro has no exact subcircuit is refused by name, and so
    /// is a waveform the two engines read differently.
    #[test]
    fn macros_and_waveforms_without_a_shared_reading_are_refused() {
        let refused = |netlist: &str, expected: &str| {
            let error = translate_analog_model(
                &model(&format!("id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ v: x.v }}\nconfig:\n  netlist_text: \"{netlist}\"\n  probes: {{ v: \"v(out)\" }}\n")),
                Path::new("."),
            )
            .unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        };
        refused(
            "Vin in 0 dc 9\\nQ1 c b 0 NPN\\nRc c vcc 1k\\n",
            "transistor card",
        );
        refused(
            "V1 out 0 PULSE(0 5 0 1u 1u 0 2u)\\nR1 out 0 1k\\n",
            "pw = 0",
        );
    }

    #[test]
    fn config_solver_selects_ngspice_and_refuses_other_names() {
        let with = |solver: &str| {
            model(&format!(
                "id: m\nadapter: analog\nstep_ns: 1000\nconfig:\n  netlist_text: \"R1 a 0 1k\\n\"\n{solver}"
            ))
        };
        assert_eq!(selects_ngspice(&with("")), Ok(false));
        assert_eq!(selects_ngspice(&with("  solver: in_core\n")), Ok(false));
        assert_eq!(selects_ngspice(&with("  solver: ngspice\n")), Ok(true));
        let error = selects_ngspice(&with("  solver: spice3\n")).unwrap_err();
        assert!(error.contains("`in_core` or `ngspice`"), "{error}");
    }

    /// Records the inputs the host would receive.
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(u64, u64, crate::cosim::CosimSignals)>>>;

    struct Recorder(Seen);

    impl CosimAdapter for Recorder {
        fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
            self.0
                .lock()
                .unwrap()
                .push((step.time_ns, step.dt_ns, step.inputs));
            Ok(CosimStepResult {
                outputs: Default::default(),
            })
        }
    }

    /// In-core gives a boolean `vdd` volts on a voltage source and refuses it
    /// on any other element; the ngspice host would read it as 1. The adapter
    /// applies the in-core rule first. A GPIO route stays a boolean: the host
    /// scales it by `vdd` itself.
    #[test]
    fn a_boolean_on_a_non_gpio_route_follows_the_in_core_rule() {
        let config = model("id: m\nadapter: analog\nstep_ns: 1000\ninputs: { drive: ui.drive, load: ui.load, pin: board.gpio.pa0 }\noutputs: { v: x.v }\nconfig:\n  vdd: 5\n  netlist_text: \"V1 a 0 dc 0\\nR1 a b 1k\\nR2 b 0 1k\\nV2 c 0 dc 0\\nR3 c 0 1k\\n\"\n  probes: { v: \"v(b)\" }\n  sources: { drive: V1, load: R2, pin: V2 }\n");
        let translation = translate_analog_model(&config, Path::new(".")).expect("translates");
        let read = |unit, initial, logic, boolean_volts| RoutedInput {
            unit,
            initial,
            logic,
            boolean_volts,
            switch: false,
        };
        assert_eq!(
            translation.inputs,
            BTreeMap::from([
                ("drive".into(), read("V", None, false, Some(5.0))),
                ("load".into(), read("ohm", Some(1000.0), false, None)),
                ("pin".into(), read("V", None, true, Some(5.0))),
            ])
        );
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let deck = translation.netlist.clone();
        let mut adapter =
            analog_on_ngspice_host(&config, translation, Box::new(Recorder(seen.clone())));
        // The run report pins the translated deck on either host.
        assert_eq!(
            adapter.source_pin(),
            Some(CosimSourcePin::spice_netlist_inline(&deck))
        );
        let step = |inputs: &[(&str, CosimSignalValue)]| CosimStep {
            time_ns: 1000,
            dt_ns: 1000,
            inputs: inputs
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
        };
        adapter
            .step(step(&[
                ("drive", CosimSignalValue::Bool(true)),
                ("pin", CosimSignalValue::Bool(true)),
            ]))
            .expect("steps");
        adapter
            .step(step(&[("drive", CosimSignalValue::Bool(false))]))
            .expect("steps");
        let seen = seen.lock().unwrap();
        // A machine session sends no initialization step: the adapter primes
        // the host with no inputs, so it solves the netlist's operating point.
        assert_eq!(seen[0], (0, 0, Default::default()));
        assert_eq!(seen[1].0, 1000);
        assert_eq!(seen[1].2["drive"], CosimSignalValue::F64(5.0));
        assert_eq!(seen[1].2["pin"], CosimSignalValue::Bool(true));
        assert_eq!(seen[2].2["drive"], CosimSignalValue::F64(0.0));
        assert_eq!(seen.len(), 3);
        drop(seen);
        let error = adapter
            .step(step(&[("load", CosimSignalValue::Bool(true))]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("does not drive a voltage source"), "{error}");
        assert_eq!(adapter.input_kind("load"), Some(CosimInputKind::Number));
        assert_eq!(adapter.input_kind("pin"), Some(CosimInputKind::Number));
        assert_eq!(adapter.input_kind("absent"), None);
        // Priming and unit checks read what in-core reports.
        assert_eq!(
            adapter.input_initial_value("load"),
            Some(CosimSignalValue::F64(1000.0))
        );
        assert_eq!(adapter.input_initial_value("drive"), None);
        assert_eq!(adapter.input_unit("load"), Some("ohm"));
        assert_eq!(adapter.input_unit("drive"), Some("V"));
    }

    /// Flex sends its own initialization step; the adapter adds none.
    #[test]
    fn a_runner_initialization_step_is_not_repeated() {
        let config = model("id: m\nadapter: analog\nstep_ns: 1000\ninputs: { gpio: board.gpio.pa0 }\noutputs: { v: x.v }\nconfig:\n  netlist_text: \"V1 a 0 dc 0\\nR1 a 0 1k\\n\"\n  probes: { v: \"v(a)\" }\n  sources: { gpio: V1 }\n");
        let translation = translate_analog_model(&config, Path::new(".")).expect("translates");
        let seen = Seen::default();
        let mut adapter =
            analog_on_ngspice_host(&config, translation, Box::new(Recorder(seen.clone())));
        for (time_ns, dt_ns) in [(0, 0), (1000, 1000)] {
            adapter
                .step(CosimStep {
                    time_ns,
                    dt_ns,
                    inputs: [("gpio".to_string(), CosimSignalValue::Bool(true))].into(),
                })
                .expect("steps");
        }
        let seen = seen.lock().unwrap();
        let times: Vec<_> = seen.iter().map(|(t, dt, _)| (*t, *dt)).collect();
        assert_eq!(times, [(0, 0), (1000, 1000)]);
        assert_eq!(seen[0].2["gpio"], CosimSignalValue::Bool(true));
    }

    /// The registry checks a model on ngspice by its translation, and the
    /// in-core engine refuses to run a model that selects another solver.
    #[test]
    fn validation_follows_the_selected_solver() {
        let with = |extra: &str| {
            model(&format!("id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ v: x.v }}\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a 0 1k\\n\"\n  probes: {{ v: \"v(a)\" }}\n{extra}"))
        };
        let validate = |config: CosimModelConfig| {
            crate::cosim::validate_analog_models(&[config], Path::new("."))
        };
        assert!(validate(with("  solver: ngspice\n")).is_empty());
        assert!(validate(with("  trace: [\"v(a)\"]\n")).is_empty());
        assert!(validate(with("  solver: ngspice\n  trace: [\"v(a)\"]\n")).is_empty());
        let issues = validate(with(
            "  solver: ngspice\n  photoresistors: { lux: { resistor: R2 } }\n",
        ));
        assert!(issues[0].contains("config.photoresistors"), "{issues:?}");
        let issues = validate(with("  solver: spice3\n"));
        assert!(issues[0].contains("`in_core` or `ngspice`"), "{issues:?}");
        let Err(error) = crate::analog::AnalogCosimAdapter::from_manifest_config(
            &with("  solver: ngspice\n"),
            Path::new("."),
        ) else {
            panic!("in-core runs a model that selects ngspice");
        };
        let error = error.to_string();
        assert!(error.contains("solver: in_core"), "{error}");
    }

    struct MacroPlugin;

    impl crate::plugin::PartPackPlugin for MacroPlugin {
        fn name(&self) -> &str {
            "macro-plugin"
        }

        fn part_packs(&self) -> Vec<crate::plugin::PartPackSource> {
            vec![]
        }

        fn macro_models(&self) -> Vec<crate::plugin::MacroModelSource> {
            vec![crate::plugin::MacroModelSource {
                name: "divider".into(),
                netlist: "V1 a 0 dc 1\nR1 a b 1k\nR2 b 0 1k\n".into(),
            }]
        }
    }

    /// A `macro:` netlist on ngspice resolves from the loaded part packs, as
    /// it does in-core.
    #[test]
    fn a_macro_netlist_on_ngspice_resolves_from_part_packs() {
        let config = model("id: m\nadapter: analog\nstep_ns: 1000\noutputs: { v: x.v }\nconfig:\n  solver: ngspice\n  netlist: \"macro:divider\"\n  probes: { v: \"v(b)\" }\n");
        let packs = PartPackRegistry::from_plugins(&[&MacroPlugin]).expect("registry");
        let issues = crate::cosim::validate_analog_models_with_registry(
            std::slice::from_ref(&config),
            Path::new("."),
            &packs,
        );
        assert!(issues.is_empty(), "{issues:?}");
        let translation = translate_analog_model_with_registry(&config, Path::new("."), &packs)
            .expect("translates");
        assert!(
            translation.netlist.contains("R2 b 0 1k"),
            "{}",
            translation.netlist
        );
        let issues = crate::cosim::validate_analog_models(&[config], Path::new("."));
        assert!(issues[0].contains("unknown macro-model"), "{issues:?}");
    }
}
