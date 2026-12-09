// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Every example and Flex fixture `adapter: analog` model, run on the native
//! ngspice host.
//!
//! `analog_decks_vs_ngspice` compares operating points of the decks. This test
//! runs the models themselves: each one, with `config.solver: ngspice`, is
//! built by the co-sim registry through `labwired_core::cosim::analog_ngspice`
//! and stepped through the same `CosimAdapter` boundaries as its in-core
//! adapter, over a transient with a step on every routed input. Both must report the same outputs at every
//! boundary. A model the translation refuses must be in [`REFUSED`], so a new
//! example cannot silently fall off this path, and a model that moves to
//! ngspice must leave the list.
//!
//! Requires python3 with libngspice. Local runs skip with a message; set
//! `LABWIRED_REQUIRE_NGSPICE=1` to make a missing libngspice fail the test.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use labwired_config::CosimModelConfig;
use labwired_core::analog::{AnalogTrace, AnalogTraceHandle};
use labwired_core::cosim::analog_ngspice::translate_analog_model;
use labwired_core::cosim::{build_cosim_adapter_with_base, CosimSignalValue, CosimStep};
use std::sync::{Arc, Mutex};

/// Boundaries at the netlist's own values, then boundaries after the step.
const SETTLE_STEPS: u64 = 20;
const STEPPED_STEPS: u64 = 20;

/// Largest allowed difference at a boundary: `ABS_V + REL · |in-core|`.
const ABS_V: f64 = 1e-3;
const REL: f64 = 1e-3;

/// Models the translation refuses today, by origin: the regulator deck uses
/// the in-core AMS1117/MP1584/LM317 macros, which have no exact ngspice
/// subcircuit yet. The macro deck (LM358/LM393/1N4733A) now translates.
const REFUSED: [&str; 1] = ["crates/wasm/tests/fixtures/analog-regulator/system.yaml#power"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn libngspice_ready() -> bool {
    let probe = Command::new("python3")
        .arg("-c")
        .arg(
            "import ctypes, ctypes.util, os;\
             ctypes.CDLL(os.environ.get('LABWIRED_NGSPICE_LIB') or \
             ctypes.util.find_library('ngspice') or 'libngspice.so.0')",
        )
        .output();
    let ready = matches!(probe, Ok(output) if output.status.success());
    if !ready {
        assert!(
            std::env::var_os("LABWIRED_REQUIRE_NGSPICE").is_none(),
            "LABWIRED_REQUIRE_NGSPICE is set, but python3 cannot load libngspice"
        );
    }
    ready
}

/// Every `.yaml` under `dir`, recursively.
fn yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            yaml_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "yaml") {
            out.push(path);
        }
    }
}

/// `(origin, manifest dir, model)` for every `adapter: analog` model under
/// `examples/` and the Flex fixtures in `crates/wasm/tests/fixtures/`.
fn collect_models() -> Vec<(String, PathBuf, CosimModelConfig)> {
    let root = repo_root();
    let mut files = Vec::new();
    yaml_files(&root.join("examples"), &mut files);
    yaml_files(&root.join("crates/wasm/tests/fixtures"), &mut files);
    files.sort();
    let mut models = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path).expect("read yaml");
        if !text.contains("analog") {
            continue;
        }
        let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
            continue;
        };
        let Some(entries) = doc.get("cosim_models").and_then(|m| m.as_sequence()) else {
            continue;
        };
        for entry in entries {
            if entry.get("adapter").and_then(|a| a.as_str()) != Some("analog") {
                continue;
            }
            let model: CosimModelConfig = serde_yaml::from_value(entry.clone())
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let origin = format!(
                "{}#{}",
                path.strip_prefix(&root).unwrap_or(&path).display(),
                model.id
            );
            models.push((origin, path.parent().unwrap().to_path_buf(), model));
        }
    }
    models
}

/// The stepped value for one routed input, from the ngspice translation's
/// default: a logic level toggles, a temperature rises 25 °C, anything else
/// halves (or becomes 1 when it was 0).
fn stepped(default: &serde_yaml::Value, is_temperature: bool) -> CosimSignalValue {
    match default {
        serde_yaml::Value::Bool(level) => CosimSignalValue::Bool(!level),
        value => {
            let value = value.as_f64().expect("numeric default");
            CosimSignalValue::F64(if is_temperature {
                value + 25.0
            } else if value == 0.0 {
                1.0
            } else {
                value * 0.5
            })
        }
    }
}

fn volts(value: &CosimSignalValue) -> f64 {
    match value {
        CosimSignalValue::F64(v) => *v,
        CosimSignalValue::I64(v) => *v as f64,
        CosimSignalValue::Bool(level) => f64::from(u8::from(*level)),
        CosimSignalValue::Text(text) => panic!("text output {text}"),
    }
}

#[test]
fn every_example_analog_model_runs_on_native_ngspice() {
    if !libngspice_ready() {
        eprintln!("SKIP: python3 cannot load libngspice; no model was compared");
        return;
    }
    let models = collect_models();
    assert!(
        !models.is_empty(),
        "no adapter: analog model under examples/"
    );

    let mut seen = BTreeMap::new();
    let mut refused = Vec::new();
    let mut failures = Vec::new();
    for (origin, dir, model) in &models {
        let translation = match translate_analog_model(model, dir) {
            Ok(translation) => translation,
            Err(reason) => {
                eprintln!("refused: {origin}: {reason}");
                refused.push(origin.clone());
                continue;
            }
        };
        // Identical decks with identical routes are one comparison.
        let key = format!(
            "{}|{}|{:?}",
            translation.netlist, model.step_ns, translation.config.config
        );
        if let Some(first) = seen.get(&key) {
            eprintln!("{origin}: same model as {first}");
            continue;
        }
        seen.insert(key, origin.clone());

        let sources = translation.config.config["input_sources"]
            .as_mapping()
            .expect("input_sources")
            .clone();
        let inputs: BTreeMap<String, CosimSignalValue> = sources
            .iter()
            .map(|(name, entry)| {
                let element = entry["element"].as_str().unwrap();
                (
                    name.as_str().unwrap().to_string(),
                    stepped(&entry["default_value"], element.ends_with("_degc")),
                )
            })
            .collect();

        let mut in_core = build_cosim_adapter_with_base(model, dir)
            .unwrap_or_else(|e| panic!("{origin}: in-core: {e}"));
        // The same model with `solver: ngspice`, built by the registry as a
        // manifest that selects ngspice is.
        let mut selected = model.clone();
        selected.config.insert("solver".into(), "ngspice".into());
        let mut spiced = match build_cosim_adapter_with_base(&selected, dir) {
            Ok(adapter) => adapter,
            Err(err) => {
                failures.push(format!("{origin}: ngspice host: {err}"));
                continue;
            }
        };
        // Flex sends this initialization step; previous_boundary sampling
        // in-core requires it.
        let mut failed = false;
        if model.config.get("input_sampling").and_then(|v| v.as_str()) == Some("previous_boundary")
        {
            let init = CosimStep {
                time_ns: 0,
                dt_ns: 0,
                inputs: BTreeMap::new(),
            };
            for (engine, adapter) in [("in-core", &mut in_core), ("ngspice", &mut spiced)] {
                if let Err(err) = adapter.step(init.clone()) {
                    failures.push(format!("{origin}: {engine} initialization: {err}"));
                    failed = true;
                }
            }
        }
        let mut worst = (0.0f64, String::new());
        for k in (1..=SETTLE_STEPS + STEPPED_STEPS).filter(|_| !failed) {
            let step = CosimStep {
                time_ns: k * model.step_ns,
                dt_ns: model.step_ns,
                inputs: if k > SETTLE_STEPS {
                    inputs.clone()
                } else {
                    BTreeMap::new()
                },
            };
            let expected = match in_core.step(step.clone()) {
                Ok(result) => result.outputs,
                Err(err) => {
                    failures.push(format!("{origin}: in-core step {k}: {err}"));
                    break;
                }
            };
            let actual = match spiced.step(step) {
                Ok(result) => result.outputs,
                Err(err) => {
                    failures.push(format!("{origin}: ngspice step {k}: {err}"));
                    break;
                }
            };
            for (name, value) in &expected {
                let (a, n) = (volts(value), volts(&actual[name]));
                let error = (a - n).abs();
                if error > worst.0 {
                    worst = (
                        error,
                        format!("{name} step {k}: in-core {a} vs ngspice {n}"),
                    );
                }
                if error > ABS_V + REL * a.abs() {
                    failures.push(format!(
                        "{origin}: {name} step {k}: in-core {a} vs ngspice {n}"
                    ));
                }
            }
        }
        eprintln!("{origin}: worst {:.3e} ({})", worst.0, worst.1);
    }
    eprintln!(
        "{} models, {} distinct compared, {} refused",
        models.len(),
        seen.len(),
        refused.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(
        refused, REFUSED,
        "the refused models changed; update REFUSED (and say why in the PR)"
    );
}

/// The macro deck's whole trace, not only its routed `v_g` output: the LM358
/// amplifier, the 1N4733A zener and the LM393 comparator must read the same on
/// ngspice as in-core at every boundary. This is the proof that writing the
/// in-core library cards out as `.model` and `.subckt` text preserves the
/// circuit, not just the one routed signal.
#[test]
fn the_macros_fixture_trace_matches_in_core_on_ngspice() {
    if !libngspice_ready() {
        eprintln!("SKIP: python3 cannot load libngspice; no model was compared");
        return;
    }
    let origin = "crates/wasm/tests/fixtures/analog-macros/system.yaml";
    let models = collect_models();
    let (_, dir, model) = models
        .iter()
        .find(|(found, _, _)| found.starts_with(origin))
        .expect("the analog-macros fixture is collected");
    let mut in_core = build_cosim_adapter_with_base(model, dir).expect("in-core adapter");
    let mut selected = model.clone();
    selected.config.insert("solver".into(), "ngspice".into());
    let mut spiced = build_cosim_adapter_with_base(&selected, dir).expect("ngspice adapter");
    let core_trace: AnalogTraceHandle = Arc::new(Mutex::new(AnalogTrace::new(4096)));
    let ngspice_trace: AnalogTraceHandle = Arc::new(Mutex::new(AnalogTrace::new(4096)));
    in_core.attach_analog_trace(&core_trace, "macros.");
    spiced.attach_analog_trace(&ngspice_trace, "macros.");
    for k in 1..=40u64 {
        let step = CosimStep {
            time_ns: k * model.step_ns,
            dt_ns: model.step_ns,
            inputs: BTreeMap::new(),
        };
        in_core.step(step.clone()).expect("in-core step");
        spiced.step(step).expect("ngspice step");
    }
    let core = core_trace.lock().expect("core trace").snapshot(0);
    let ngspice = ngspice_trace.lock().expect("ngspice trace").snapshot(0);
    let readings: BTreeMap<(u64, &str), f64> = ngspice
        .samples
        .iter()
        .flat_map(|sample| {
            ngspice
                .channels
                .iter()
                .enumerate()
                .map(move |(slot, channel)| {
                    (
                        (sample.time_ns, channel.name.as_str()),
                        f64::from(sample.values[slot]),
                    )
                })
        })
        .collect();
    let mut compared = 0;
    let mut worst = (0.0f64, String::new());
    for sample in &core.samples {
        for (slot, channel) in core.channels.iter().enumerate() {
            let Some(&actual) = readings.get(&(sample.time_ns, channel.name.as_str())) else {
                continue;
            };
            let expected = f64::from(sample.values[slot]);
            let error = (expected - actual).abs();
            if error > worst.0 {
                worst = (
                    error,
                    format!(
                        "{} at {} ns: in-core {expected} vs ngspice {actual}",
                        channel.name, sample.time_ns
                    ),
                );
            }
            assert!(
                error <= ABS_V + REL * expected.abs(),
                "{} at {} ns: in-core {expected} vs ngspice {actual}",
                channel.name,
                sample.time_ns
            );
            compared += 1;
        }
    }
    assert!(
        compared >= 40 * 5,
        "only {compared} trace readings shared a timestamp; the comparison is too thin \
         (worst {:.3e}: {})",
        worst.0,
        worst.1
    );
}

/// A machine session sends no `(0, 0)` initialization step, so its first
/// boundary already carries the firmware's input. Both engines must still
/// start from the netlist's operating point: an RC driven high from the first
/// boundary charges from 0 V on ngspice as on in-core.
#[test]
fn an_input_driven_from_the_first_boundary_starts_from_the_netlist_operating_point() {
    if !libngspice_ready() {
        eprintln!("SKIP: python3 cannot load libngspice; no model was compared");
        return;
    }
    let model = |solver: &str| -> CosimModelConfig {
        serde_yaml::from_str(&format!(
            "id: rc\nadapter: analog\nstep_ns: 100000\ninputs: {{ gpio: board.gpio.pa5 }}\noutputs: {{ v_out: board.analog.pa0_volts }}\nconfig:\n  solver: {solver}\n  netlist_text: \"Vgpio in 0 dc 0\\nR1 in out 1k\\nC1 out 0 1u\\n\"\n  probes: {{ v_out: \"v(out)\" }}\n  sources: {{ gpio: Vgpio }}\n"
        ))
        .expect("model")
    };
    let dir = repo_root();
    let mut in_core = build_cosim_adapter_with_base(&model("in_core"), &dir).expect("in-core");
    let mut spiced = build_cosim_adapter_with_base(&model("ngspice"), &dir).expect("ngspice");
    for k in 1..=30u64 {
        let step = CosimStep {
            time_ns: k * 100_000,
            dt_ns: 100_000,
            inputs: [("gpio".to_string(), CosimSignalValue::Bool(true))].into(),
        };
        let a = volts(&in_core.step(step.clone()).expect("in-core step").outputs["v_out"]);
        let n = volts(&spiced.step(step).expect("ngspice step").outputs["v_out"]);
        assert!(
            (a - n).abs() <= ABS_V + REL * a.abs(),
            "step {k}: in-core {a} vs ngspice {n}"
        );
        if k == 1 {
            assert!(a < 0.5, "the RC starts charged: {a} V");
        }
    }
}
