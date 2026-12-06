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
//!
//! What has no equivalent here is refused by name, not approximated:
//! `thermistors`, `photoresistors`, a routed switch, a `tc1`/`tc2` resistor,
//! extra `trace` expressions, and a probe other than `v(node)` or `i(V…)`.

use super::ngspice::{build_native_adapter_from_spec, NgspiceModelSpec};
use crate::analog::{netlist_source, parse_netlist, Circuit, NodeRef};
use crate::cosim::{CosimAdapter, CosimSourcePin};
use crate::{SimResult, SimulationError};
use labwired_config::{CosimAdapter as ManifestCosimAdapter, CosimModelConfig};
use serde_yaml::{Mapping, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// `config:` keys of an `adapter: analog` model that the translation reads.
const TRANSLATED_KEYS: [&str; 9] = [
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

/// An `adapter: analog` model rewritten for the ngspice host.
#[derive(Debug, Clone)]
pub struct NgspiceTranslation {
    /// The equivalent `adapter: ngspice` model entry.
    pub config: CosimModelConfig,
    /// The deck ngspice reads.
    pub netlist: String,
}

/// Rewrite an `adapter: analog` model as an `adapter: ngspice` model.
pub fn translate_analog_model(
    config: &CosimModelConfig,
    base_dir: &Path,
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
    let deck = netlist_source(&config.config, base_dir).map_err(|err| fail(err.to_string()))?;
    let circuit = parse_netlist(&deck).map_err(|err| fail(err.to_string()))?;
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
    for (input, element) in &routed {
        let route = config.inputs.get(input).map(String::as_str).unwrap_or("");
        let logic = route.starts_with("board.gpio");
        let (spice_element, scale, default) = if let Some(source) = circuit
            .voltage_sources
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(element))
        {
            let default = if logic {
                Value::Bool(source.dc >= vdd / 2.0)
            } else {
                source.dc.into()
            };
            (source.name.clone(), if logic { vdd } else { 1.0 }, default)
        } else if let Some(source) = circuit
            .current_sources
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(element))
        {
            (source.name.clone(), 1.0, source.dc.into())
        } else if let Some((resistor, ntc)) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(element))
            .and_then(|r| r.ntc.map(|ntc| (r, ntc)))
        {
            (
                ntc_control_source(&resistor.name),
                1.0,
                ntc.temperature_celsius.into(),
            )
        } else if let Some(resistor) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(element))
        {
            (resistor.name.clone(), 1.0, resistor.ohms.into())
        } else {
            return Err(fail(format!(
                "config.sources.{input} routes to `{element}`, which is not a V, I or R element"
            )));
        };
        let mut entry = Mapping::new();
        entry.insert("element".into(), spice_element.into());
        entry.insert("scale".into(), scale.into());
        entry.insert("offset".into(), 0.0.into());
        entry.insert("default_value".into(), default);
        input_sources.insert(input.clone().into(), entry.into());
    }
    if let Some(input) = config
        .inputs
        .keys()
        .find(|input| !routed.contains_key(*input))
    {
        return Err(fail(format!(
            "input `{input}` has no config.sources entry (a routed switch control has no ngspice translation)"
        )));
    }

    let mut output_nodes = Mapping::new();
    for (output, probe) in string_map(&config.config, "probes").map_err(fail)? {
        let node = probe_vector(&probe)
            .ok_or_else(|| fail(format!("probe `{probe}` is not v(<node>) or i(<V…>)")))?;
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
    })
}

/// Start the native ngspice host for an `adapter: analog` model.
pub fn build_native_analog_adapter(
    config: &CosimModelConfig,
    base_dir: &Path,
) -> SimResult<Box<dyn CosimAdapter>> {
    let translation = translate_analog_model(config, base_dir).map_err(SimulationError::Other)?;
    let spec = NgspiceModelSpec::from_config_and_netlist(
        &translation.config,
        PathBuf::from(translation.config.model.as_deref().unwrap_or_default()),
        translation.netlist.clone(),
    )
    .map_err(SimulationError::Other)?;
    let source_pin = CosimSourcePin::spice_netlist_inline(&translation.netlist);
    build_native_adapter_from_spec(&translation.config, &spec, source_pin)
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
        let name = line.split_whitespace().next().unwrap_or("");
        if name.eq_ignore_ascii_case(".end") {
            continue;
        }
        let Some((resistor, ntc)) = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .and_then(|r| r.ntc.map(|ntc| (r, ntc)))
        else {
            out += line;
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
    }
}
