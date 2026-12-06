// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Every in-core example deck, solved again by ngspice.
//!
//! `analog_vs_ngspice_differential` compares hand-picked decks. This test
//! finds its decks instead: each `adapter: analog` model in
//! `examples/*/analog-*.yaml` is a circuit that a covered board publishes to
//! firmware, so before the in-core engine can retire, ngspice must give the
//! same operating point for each of them. Identical netlists are solved once.
//!
//! Each deck runs at its own defaults and across its routed input: a voltage
//! source is swept over `VOLTAGE_SWEEP`, a Beta NTC over `TEMPERATURE_SWEEP`.
//! ngspice reads the deck as written, except for two rewrites that keep it
//! the same circuit: the swept voltage source gets its new `dc` value, and a
//! Beta NTC (an in-core extension) becomes a resistor whose value ngspice
//! evaluates from the Beta law `R25 · exp(B · (1/T − 1/T25))`.
//!
//! Requires the `ngspice` executable. Local runs skip with a message; set
//! `LABWIRED_REQUIRE_NGSPICE=1` to make a missing ngspice fail the test.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use labwired_core::analog::{parse_netlist, Integration, Solver};

/// Routed voltage-source values, volts: a JFET gate below pinch-off, a MOSFET
/// and BJT drive through threshold, a Zener supply through breakdown, and the
/// 3.3 V and 5 V rails. A deck whose default lies outside (the 24 V IO-Link
/// L+ rail) is also compared at that default.
const VOLTAGE_SWEEP: [f64; 8] = [-2.2, -1.0, 0.0, 0.8, 1.5, 2.6, 3.3, 5.0];

/// A routed voltage source that supplies more than this, amps, sets a point no
/// board deck operates at: an ideal source that forward-biases a junction with
/// no series resistance. At `Vgate = 1.5 V` the JFET deck's gate draws 1.6e11 A
/// in ngspice, and at 5 V its drain sits above the 3.3 V supply. Neither
/// solver's answer means anything there, so the point is reported and skipped.
const MAX_SOURCE_CURRENT_A: f64 = 1.0;

/// Each routed input must be compared at no fewer than this share of its sweep
/// points; more skipped points mean the sweep left the deck's operating range.
const MIN_COMPARED_SHARE: f64 = 0.5;

/// Routed NTC temperatures, Celsius.
const TEMPERATURE_SWEEP: [f64; 5] = [-20.0, 0.0, 25.0, 50.0, 85.0];

/// Largest allowed difference between the two operating points, volts. Both
/// solvers converge far below this; 10 µV is under one LSB of a 16-bit ADC
/// on a 1 V reference.
const TOLERANCE_V: f64 = 10e-6;

/// The netlists the sweep must find. A drop means a glob or a parse change
/// silently removed decks from the comparison.
const MIN_DISTINCT_NETLISTS: usize = 17;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn ngspice_available() -> bool {
    let available = Command::new("ngspice")
        .arg("-v")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if !available && std::env::var_os("LABWIRED_REQUIRE_NGSPICE").is_some() {
        panic!("LABWIRED_REQUIRE_NGSPICE is set, but the ngspice executable is unavailable");
    }
    available
}

/// One distinct in-core netlist with its probes and routed sources.
struct Deck {
    /// First manifest and model id that declare this netlist.
    origin: String,
    netlist: String,
    /// Probe name -> node name, from `v(<node>)`.
    probes: BTreeMap<String, String>,
    /// Netlist elements a manifest input drives.
    sources: Vec<String>,
}

fn collect_decks() -> Vec<Deck> {
    let root = repo_root();
    let mut manifests = Vec::new();
    for entry in std::fs::read_dir(root.join("examples")).expect("examples dir") {
        let dir = entry.expect("examples entry").path();
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files {
            let path = file.expect("example file").path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("analog-") && name.ends_with(".yaml") {
                manifests.push(path);
            }
        }
    }
    manifests.sort();

    let mut decks: Vec<Deck> = Vec::new();
    for path in manifests {
        let text = std::fs::read_to_string(&path).expect("read manifest");
        let doc: serde_yaml::Value = serde_yaml::from_str(&text)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let Some(models) = doc.get("cosim_models").and_then(|m| m.as_sequence()) else {
            continue;
        };
        for model in models {
            if model.get("adapter").and_then(|a| a.as_str()) != Some("analog") {
                continue;
            }
            let id = model.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            let origin = format!(
                "{}#{id}",
                path.strip_prefix(&root).unwrap_or(&path).display()
            );
            let config = model.get("config").expect("analog model config");
            let netlist = config
                .get("netlist_text")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| {
                    panic!("{origin}: only inline `netlist_text` decks are swept; extend the test")
                })
                .trim()
                .to_string();
            let sources: Vec<String> = string_map(config.get("sources")).into_values().collect();
            // A later manifest can route an input that the first one leaves fixed.
            if let Some(deck) = decks.iter_mut().find(|deck| deck.netlist == netlist) {
                for source in sources {
                    if !deck.sources.contains(&source) {
                        deck.sources.push(source);
                    }
                }
                continue;
            }
            let probes = string_map(config.get("probes"))
                .into_iter()
                .map(|(name, probe)| {
                    let node = probe
                        .trim()
                        .strip_prefix("v(")
                        .and_then(|rest| rest.strip_suffix(')'))
                        .unwrap_or_else(|| panic!("{origin}: probe `{probe}` is not v(<node>)"));
                    (name, node.to_ascii_lowercase())
                })
                .collect();
            decks.push(Deck {
                origin,
                netlist,
                probes,
                sources,
            });
        }
    }
    decks
}

fn string_map(value: Option<&serde_yaml::Value>) -> BTreeMap<String, String> {
    value
        .and_then(|v| v.as_mapping())
        .map(|map| {
            map.iter()
                .map(|(k, v)| {
                    (
                        k.as_str().expect("string key").to_string(),
                        v.as_str().expect("string value").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A routed input value. `Default` keeps the deck's own values.
#[derive(Clone, Copy)]
enum Point {
    Default,
    Volts(f64),
    Celsius(f64),
}

/// Operating-point voltage of every probe node, solved in-core.
fn in_core(deck: &Deck, source: Option<&str>, point: Point) -> BTreeMap<String, f64> {
    let circuit = parse_netlist(&deck.netlist).unwrap_or_else(|e| panic!("{}: {e}", deck.origin));
    let mut solver = Solver::new(circuit, Integration::Trapezoidal)
        .unwrap_or_else(|e| panic!("{}: {e}", deck.origin));
    match (source, point) {
        (Some(name), Point::Volts(volts)) => {
            let index = solver
                .voltage_source_index(name)
                .unwrap_or_else(|| panic!("{}: no voltage source {name}", deck.origin));
            solver.set_voltage_source(index, volts);
        }
        (Some(name), Point::Celsius(celsius)) => {
            let index = solver
                .resistor_index(name)
                .unwrap_or_else(|| panic!("{}: no resistor {name}", deck.origin));
            assert!(
                solver.set_resistor_temperature(index, celsius),
                "{}: {name} refused {celsius} °C",
                deck.origin
            );
        }
        _ => {}
    }
    solver
        .solve_operating_point()
        .unwrap_or_else(|e| panic!("{}: in-core operating point: {e}", deck.origin));
    deck.probes
        .values()
        .map(|node| {
            let node_ref = solver
                .circuit()
                .node(node)
                .unwrap_or_else(|| panic!("{}: no node {node}", deck.origin));
            (node.clone(), solver.node_voltage(node_ref))
        })
        .collect()
}

/// The deck as ngspice reads it at `point`.
fn ngspice_deck(deck: &Deck, source: Option<&str>, point: Point) -> String {
    let circuit = parse_netlist(&deck.netlist).expect("parsed above");
    let mut out = String::from("* in-core example deck\n");
    for line in deck.netlist.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let name = tokens.first().copied().unwrap_or("");
        let routed = source.is_some_and(|s| s.eq_ignore_ascii_case(name));
        let ntc = circuit
            .resistors
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .and_then(|r| r.ntc.map(|ntc| (r.ohms, ntc)));
        match (routed, point, ntc) {
            (true, Point::Volts(volts), _) => {
                out += &format!("{} {} {} dc {volts:e}\n", tokens[0], tokens[1], tokens[2]);
            }
            (_, _, Some((ohms, ntc))) => {
                let celsius = match (routed, point) {
                    (true, Point::Celsius(celsius)) => celsius,
                    _ => ntc.temperature_celsius,
                };
                out += &format!(
                    "{} {} {} {{{ohms:e}*exp({beta:e}*(1/({celsius:e}+273.15)-1/({tnom:e}+273.15)))}}\n",
                    tokens[0],
                    tokens[1],
                    tokens[2],
                    beta = ntc.beta,
                    tnom = ntc.nominal_temperature_celsius,
                );
            }
            _ => out += &format!("{line}\n"),
        }
    }
    // The in-core engine evaluates junctions at 300.00 K.
    out += ".options temp=26.85 tnom=26.85 reltol=1e-9 abstol=1e-15 vntol=1e-12\n.control\nop\n";
    for node in deck.probes.values() {
        out += &format!("print v({node})\n");
    }
    if let (Some(name), Point::Volts(_)) = (source, point) {
        out += &format!("print i({name})\n");
    }
    out += ".endc\n.end\n";
    out
}

/// Operating-point voltage of every probe node, solved by ngspice, and the
/// current through a routed voltage source.
fn ngspice(deck: &Deck, source: Option<&str>, point: Point) -> (BTreeMap<String, f64>, f64) {
    let dir = labwired_cli::test_support::unique_temp_dir("labwired-ngspice-decks");
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let cir = dir.join("deck.cir");
    std::fs::write(&cir, ngspice_deck(deck, source, point)).expect("write deck");
    let output = Command::new("ngspice")
        .arg("-b")
        .arg(&cir)
        .current_dir(&dir)
        .output()
        .expect("ngspice runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}: ngspice failed: {}\n{stdout}",
        deck.origin,
        String::from_utf8_lossy(&output.stderr)
    );
    let printed = |vector: &str| {
        let key = format!("{vector} = ");
        stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix(key.as_str()))
            .and_then(|value| value.trim().parse::<f64>().ok())
            .unwrap_or_else(|| panic!("{}: ngspice printed no {key}\n{stdout}", deck.origin))
    };
    let voltages = deck
        .probes
        .values()
        .map(|node| (node.clone(), printed(&format!("v({node})"))))
        .collect();
    let current = match (source, point) {
        (Some(name), Point::Volts(_)) => printed(&format!("i({})", name.to_ascii_lowercase())),
        _ => 0.0,
    };
    (voltages, current)
}

#[test]
fn every_in_core_example_deck_matches_ngspice() {
    if !ngspice_available() {
        eprintln!("skipping: the ngspice executable is not on PATH");
        return;
    }
    let decks = collect_decks();
    assert!(
        decks.len() >= MIN_DISTINCT_NETLISTS,
        "found {} distinct in-core example netlists, expected at least {MIN_DISTINCT_NETLISTS}",
        decks.len()
    );

    let mut failures = Vec::new();
    let mut compared = 0usize;
    let mut skipped = Vec::new();
    for deck in &decks {
        assert!(!deck.probes.is_empty(), "{}: no probes", deck.origin);
        let circuit =
            parse_netlist(&deck.netlist).unwrap_or_else(|e| panic!("{}: {e}", deck.origin));
        let mut sweeps: Vec<(Option<&str>, Vec<Point>)> = vec![(None, vec![Point::Default])];
        for source in &deck.sources {
            let is_ntc = circuit
                .resistors
                .iter()
                .any(|r| r.name.eq_ignore_ascii_case(source) && r.ntc.is_some());
            let points = if is_ntc {
                TEMPERATURE_SWEEP.map(Point::Celsius).to_vec()
            } else {
                VOLTAGE_SWEEP.map(Point::Volts).to_vec()
            };
            sweeps.push((Some(source.as_str()), points));
        }

        for (source, points) in sweeps {
            let swept = points.len();
            let mut seen = Vec::new();
            for point in points {
                let label = match point {
                    Point::Default => "defaults".to_string(),
                    Point::Volts(v) => format!("{} = {v} V", source.unwrap()),
                    Point::Celsius(c) => format!("{} = {c} °C", source.unwrap()),
                };
                let (expected, current) = ngspice(deck, source, point);
                if current.abs() > MAX_SOURCE_CURRENT_A {
                    skipped.push(format!("{} at {label}: {current:e} A", deck.origin));
                    continue;
                }
                let actual = in_core(deck, source, point);
                for (node, reference) in &expected {
                    let value = actual[node];
                    compared += 1;
                    eprintln!(
                        "{:<70} {label:<18} v({node}) in-core {value:.6} ngspice {reference:.6}",
                        deck.origin
                    );
                    if (value - reference).abs() > TOLERANCE_V || !value.is_finite() {
                        failures.push(format!(
                            "{} at {label}: v({node}) in-core {value} V, ngspice {reference} V",
                            deck.origin
                        ));
                    }
                }
                seen.push(actual);
            }
            let Some(source) = source else {
                continue;
            };
            assert!(
                seen.len() as f64 >= MIN_COMPARED_SHARE * swept as f64,
                "{}: {source} was compared at {} of {swept} points; the rest exceeded {MAX_SOURCE_CURRENT_A} A",
                deck.origin,
                seen.len()
            );
            // A routed input that moves no probe would make its sweep a
            // repeat of the default point.
            let moved = deck.probes.values().any(|node| {
                let values = seen.iter().map(|probes| probes[node]);
                values.clone().fold(f64::NEG_INFINITY, f64::max)
                    - values.fold(f64::INFINITY, f64::min)
                    > 0.01
            });
            assert!(moved, "{}: sweeping {source} moved no probe", deck.origin);
        }
    }
    eprintln!(
        "{} netlists, {compared} probe comparisons, {} points skipped:\n{}",
        decks.len(),
        skipped.len(),
        skipped.join("\n")
    );
    assert!(
        failures.is_empty(),
        "{} of {compared} comparisons differ by more than {TOLERANCE_V} V:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
