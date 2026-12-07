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
//! - `.tran` limits the internal step to `step_ns / substeps`, the in-core
//!   substep, and runs to the host's 1000 s ceiling.
//! - A Beta NTC resistor (`R… beta= tnom= temp=`, an in-core extension)
//!   becomes a `B` current source with the same law, read from a control
//!   source that holds the temperature in volts (1 V = 1 °C). A routed
//!   temperature drives that control source.
//! - A routed voltage source on a `board.gpio*` route scales a logic level by
//!   `vdd`, as the in-core engine does; other routes pass volts, amps or ohms
//!   through. An absent input keeps the netlist value, as in-core.
//! - Directives the in-core engine ignores (`.tran`, `.op`, `.save`,
//!   `.print`, `.plot`, `.probe`, `.width`, `.nodeset`, `.title`, `.options`,
//!   `.end`) are dropped, so ngspice runs only the transient written here. A
//!   route with no `sources` entry is dropped, as in-core ignores it under
//!   `current_boundary`; so is a `sources` entry with no route, after the
//!   same element checks in-core makes.
//!
//! What has no equivalent here is refused by name, not approximated:
//! `thermistors`, `photoresistors`, a routed switch control, a `tc1`/`tc2`
//! resistor, extra `trace` expressions, a probe other than `v(node)` or
//! `i(V…)`, a `board.gpio_in` output, a node named `ground`, a GPIO route on
//! anything but a voltage source, and a GPIO-routed source whose netlist value
//! is neither 0 nor `vdd` (the shared host holds an absent logic input at a
//! level, not at an arbitrary voltage). What in-core refuses is refused too:
//! unsupported model parameters, temperature settings, `.control` blocks, a
//! source with a transient function in `config.sources`, and an input with no
//! target under `previous_boundary` sampling. A probe of ground is refused.
//!
//! A boolean on a non-GPIO route has no shared-host equivalent (the host
//! reads it as 1). [`build_native_analog_adapter`] applies the in-core rule
//! before the host sees it: `vdd` on a voltage source, a refusal elsewhere.
//!
//! [`selects_ngspice`] reads `config.solver` (`in_core`, the default, or
//! `ngspice`). The co-sim registry builds a model that selects `ngspice`
//! through this translation on the native host.

use super::ngspice::{build_native_adapter_from_spec, NgspiceModelSpec};
use crate::analog::{netlist_source_with_registry, parse_netlist, Circuit, NodeRef};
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
const TRANSLATED_KEYS: [&str; 10] = [
    "solver",
    "netlist_text",
    "netlist",
    "probes",
    "sources",
    "vdd",
    "substeps",
    "integration",
    "input_sampling",
    "trace_samples",
];

/// Directives the in-core parser accepts and ignores.
/// `.options` other than temperature (refused above) is ignored in-core too.
const IGNORED_DIRECTIVES: [&str; 12] = [
    ".end", ".tran", ".op", ".save", ".print", ".plot", ".probe", ".width", ".nodeset", ".title",
    ".options", ".option",
];

/// An `adapter: analog` model rewritten for the ngspice host.
#[derive(Debug, Clone)]
pub struct NgspiceTranslation {
    /// The equivalent `adapter: ngspice` model entry.
    pub config: CosimModelConfig,
    /// The deck ngspice reads.
    pub netlist: String,
    /// How in-core reads each routed input.
    pub inputs: BTreeMap<String, RoutedInput>,
}

/// How the in-core engine reads a routed input; the ngspice host alone does
/// not know these.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedInput {
    /// The unit in-core reports: `V`, `A`, `ohm` or `°C`.
    pub unit: &'static str,
    /// The netlist value in-core primes the input with: a resistance or an
    /// NTC temperature.
    pub initial: Option<f64>,
    /// A GPIO route: the host scales its boolean by `vdd` itself.
    pub logic: bool,
    /// Off a GPIO route, the volts a boolean becomes (`vdd` on a voltage
    /// source), or `None` where in-core refuses a boolean.
    pub boolean_volts: Option<f64>,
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
        let logic = route.is_some_and(|route| route.starts_with("board.gpio"));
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
    if let Some(switch) = circuit.switches.iter().find(|s| {
        !s.ctrl.is_empty() && config.inputs.contains_key(&s.ctrl) && !routed.contains_key(&s.ctrl)
    }) {
        return Err(fail(format!(
            "input `{}` controls switch `{}`; a routed switch control has no ngspice translation",
            switch.ctrl, switch.name
        )));
    }
    if let Some((output, _)) = config
        .outputs
        .iter()
        .find(|(_, route)| route.starts_with("board.gpio_in."))
    {
        return Err(fail(format!(
            "output `{output}` is a board.gpio_in route, which needs a threshold"
        )));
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
    for (output, probe) in string_map(&config.config, "probes").map_err(fail)? {
        let node = probe_vector(&probe)
            .ok_or_else(|| fail(format!("probe `{probe}` is not v(<node>) or i(<V…>)")))?;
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

    let netlist = ngspice_deck(&config.id, &deck, &circuit, method, tstep_ns).map_err(fail)?;
    let mut translated = config.clone();
    translated.adapter = ManifestCosimAdapter::Ngspice;
    translated.model = Some(format!("{}.cir", config.id));
    translated
        .inputs
        .retain(|input, _| input_sources.contains_key(input.as_str()));
    translated.config = HashMap::new();
    translated
        .config
        .insert("input_sources".into(), input_sources.into());
    translated
        .config
        .insert("output_nodes".into(), output_nodes.into());
    if let Some(sampling) = config.config.get("input_sampling") {
        translated
            .config
            .insert("input_sampling".into(), sampling.clone());
    }
    Ok(NgspiceTranslation {
        config: translated,
        netlist,
        inputs: routed_inputs,
    })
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
    Ok(Box::new(AnalogOnNgspice {
        host,
        model_id: config.id.clone(),
        inputs: translation.inputs,
    }))
}

/// The ngspice host behind the `adapter: analog` input contract.
struct AnalogOnNgspice {
    host: Box<dyn CosimAdapter>,
    model_id: String,
    inputs: BTreeMap<String, RoutedInput>,
}

impl CosimAdapter for AnalogOnNgspice {
    fn step(&mut self, mut step: CosimStep) -> SimResult<CosimStepResult> {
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

    /// Every routed input is numeric, as in-core: translation refuses a
    /// routed switch, the only boolean input.
    fn input_kind(&self, name: &str) -> Option<CosimInputKind> {
        self.inputs
            .contains_key(name)
            .then_some(CosimInputKind::Number)
    }

    fn input_unit(&self, name: &str) -> Option<&str> {
        Some(self.inputs.get(name)?.unit)
    }

    fn source_pin(&self) -> Option<CosimSourcePin> {
        self.host.source_pin()
    }
}

/// The control source that holds an NTC resistor's temperature.
fn ntc_control_source(resistor: &str) -> String {
    format!("Vlw_{}_degc", resistor.to_ascii_lowercase())
}

/// The deck as ngspice reads it.
fn ngspice_deck(
    id: &str,
    deck: &str,
    circuit: &Circuit,
    method: &str,
    tstep_ns: f64,
) -> Result<String, String> {
    let node = |node: NodeRef| match node {
        None => "0".to_string(),
        Some(index) => circuit.node_name(index).to_ascii_lowercase(),
    };
    let mut out = format!("* labwired analog model {id}\n");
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
        if lines
            .peek()
            .is_some_and(|next| next.trim_start().starts_with('+'))
        {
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
    out += &format!(
        ".options temp=26.85 tnom=26.85 method={method}\n\
         .tran {tstep_ns}n 1e3 0 {tstep_ns}n\n.end\n"
    );
    Ok(out)
}

/// The ngspice vector a probe reads: `v(node)` or `i(Vname)`.
fn probe_vector(probe: &str) -> Option<String> {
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
    inner("i(")
        .filter(|element| element.starts_with('v'))
        .map(|element| format!("{element}#branch"))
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
            deck.contains("method=gear maxord=1\n.tran 100n 1e3 0 100n\n.end\n"),
            "{deck}"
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

    #[test]
    fn what_ngspice_cannot_express_is_refused_by_name() {
        let refused = |config: &str, expected: &str| {
            let yaml = format!(
                "id: m\nadapter: analog\nstep_ns: 1000\noutputs: {{ v: board.analog.pa0_volts }}\nconfig:\n  netlist_text: \"V1 a 0 dc 1\\nR1 a 0 1k\\n\"\n  probes: {{ v: \"v(a)\" }}\n{config}"
            );
            let error = translate_analog_model(&model(&yaml), Path::new(".")).unwrap_err();
            assert!(error.contains(expected), "{error}");
        };
        refused(
            "  trace: [\"v(a)\"]\n",
            "config.trace has no ngspice translation",
        );
        refused(
            "  photoresistors: { lux: { resistor: R1 } }\n",
            "config.photoresistors has no ngspice translation",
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
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<crate::cosim::CosimSignals>>>);

    impl CosimAdapter for Recorder {
        fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
            self.0.lock().unwrap().push(step.inputs);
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
        let translation = translate_analog_model(
            &model("id: m\nadapter: analog\nstep_ns: 1000\ninputs: { drive: ui.drive, load: ui.load, pin: board.gpio.pa0 }\noutputs: { v: x.v }\nconfig:\n  vdd: 5\n  netlist_text: \"V1 a 0 dc 0\\nR1 a b 1k\\nR2 b 0 1k\\nV2 c 0 dc 0\\nR3 c 0 1k\\n\"\n  probes: { v: \"v(b)\" }\n  sources: { drive: V1, load: R2, pin: V2 }\n"),
            Path::new("."),
        )
        .expect("translates");
        let read = |unit, initial, logic, boolean_volts| RoutedInput {
            unit,
            initial,
            logic,
            boolean_volts,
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
        let mut adapter = AnalogOnNgspice {
            host: Box::new(Recorder(seen.clone())),
            model_id: "m".into(),
            inputs: translation.inputs,
        };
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
        assert_eq!(seen[0]["drive"], CosimSignalValue::F64(5.0));
        assert_eq!(seen[0]["pin"], CosimSignalValue::Bool(true));
        assert_eq!(seen[1]["drive"], CosimSignalValue::F64(0.0));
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
        let issues = validate(with("  solver: ngspice\n  trace: [\"v(a)\"]\n"));
        assert!(
            issues[0].contains("config.trace has no ngspice translation"),
            "{issues:?}"
        );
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
