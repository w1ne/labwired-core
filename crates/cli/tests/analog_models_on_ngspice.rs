// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Every example `adapter: analog` model, run on the native ngspice host.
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
use labwired_core::cosim::analog_ngspice::translate_analog_model;
use labwired_core::cosim::{build_cosim_adapter_with_base, CosimSignalValue, CosimStep};

/// Boundaries at the netlist's own values, then boundaries after the step.
const SETTLE_STEPS: u64 = 20;
const STEPPED_STEPS: u64 = 20;

/// Largest allowed difference at a boundary: `ABS_V + REL · |in-core|`.
const ABS_V: f64 = 1e-3;
const REL: f64 = 1e-3;

/// Models the translation refuses today, by origin.
const REFUSED: [&str; 3] = [
    // A routed input controls an `S` switch.
    "examples/capacitive-touch-lab/system.yaml#circuit",
    // `config.trace` lists extra in-core expressions.
    "examples/cosim-spice-rc/system-analog.yaml#rc_lowpass",
    // A routed input controls an `S` switch.
    "examples/stm32f411ceu6-climate-node/system.yaml#circuit",
];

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
/// `examples/`.
fn collect_models() -> Vec<(String, PathBuf, CosimModelConfig)> {
    let root = repo_root();
    let mut files = Vec::new();
    yaml_files(&root.join("examples"), &mut files);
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
        let mut worst = (0.0f64, String::new());
        for k in 1..=SETTLE_STEPS + STEPPED_STEPS {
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
