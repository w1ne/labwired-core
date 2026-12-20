// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-S3 + GC9A01 + rotary encoder + button, compiled Arduino firmware,
//! booted from its flash image through the real mask ROM on the `labwired`
//! binary.
//!
//! This is the shape of the hosted Architect proof that used to need 6-12 min:
//! the encoder's only clock is its own timers, so it used to pin the whole bus
//! to the per-cycle tick walk. It is now serviced at its next timer deadline
//! instead. What this locks down:
//!
//! * the firmware sees every real stimulus (button press, three encoder
//!   detents) and repaints the panel with a colour that encodes its state;
//! * every contact edge lands on exactly the cycle the every-cycle service
//!   put it — the golden below was recorded from the build BEFORE deadline
//!   service, so any drift in the clock anchoring fails here;
//! * the negative control (same firmware, same system, NO stimuli) fails the
//!   same oracle, so the pass above is evidence rather than an echo.
//!
//! `tests/fixtures/esp32s3-gc9a01-encoder/controller.ino` is the firmware
//! source of `flash.bin` (PlatformIO `arduino` framework, esp32-s3-zero).

use std::path::{Path, PathBuf};
use std::process::Command;

const STATE_DONE: &str = "STATE presses=1 detents=3 colour=0x0861";

/// Contact edges `(cycle, level)` per pin, recorded with the every-cycle
/// encoder/button service (before deadline service) on this exact script.
const GOLDEN_EDGES: &[(&str, &[(u64, &str)])] = &[
    (
        "1",
        &[
            (1, "1"),
            (14_480_001, "0"),
            (15_440_001, "1"),
            (20_480_001, "0"),
            (21_440_001, "1"),
            (26_480_001, "0"),
            (27_440_001, "1"),
        ],
    ),
    (
        "2",
        &[
            (1, "1"),
            (14_960_001, "0"),
            (15_920_001, "1"),
            (20_960_001, "0"),
            (21_920_001, "1"),
            (26_960_001, "0"),
            (27_920_001, "1"),
        ],
    ),
    ("5", &[(8_000_001, "0"), (10_000_001, "1")]),
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

const STIMULI: &str = "\
stimuli:
  - { target: { component: btn_pwr, channel: pressed }, trigger: !after_cycles { cycles: 8000000 }, value: 1 }
  - { target: { component: btn_pwr, channel: pressed }, trigger: !after_cycles { cycles: 10000000 }, value: 0 }
  - { target: { component: enc1, channel: position }, trigger: !after_cycles { cycles: 14000000 }, value: 1 }
  - { target: { component: enc1, channel: position }, trigger: !after_cycles { cycles: 20000000 }, value: 2 }
  - { target: { component: enc1, channel: position }, trigger: !after_cycles { cycles: 26000000 }, value: 3 }
";

/// Run the fixture with or without the stimuli; returns (exit ok, result.json, uart).
fn run(root: &Path, with_stimuli: bool, tag: &str) -> (bool, serde_json::Value, String) {
    let fixture = root.join("tests/fixtures/esp32s3-gc9a01-encoder");
    let tmp = std::env::temp_dir().join(format!("lw-s3-encoder-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create tmp dir");
    let script = tmp.join("script.yaml");
    std::fs::write(
        &script,
        format!(
            "schema_version: \"1.2\"\ninputs:\n  firmware: \"\"\n  system: \"{}\"\n\
             limits:\n  max_steps: 32000000\n{}assertions:\n  - uart_contains: \"{STATE_DONE}\"\n",
            fixture.join("system.yaml").display(),
            if with_stimuli { STIMULI } else { "" },
        ),
    )
    .expect("write script");
    let out = tmp.join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(root)
        .env("LABWIRED_ESP32S3_FLASH", fixture.join("flash.bin"))
        .env_remove("LABWIRED_ESP32S3_FASTBOOT")
        // The contact edges are the equivalence evidence: arm their channels.
        .args(["test", "--script"])
        .arg(&script)
        .args([
            "--rom-boot",
            "--watch-gpio",
            "gpio:1",
            "--watch-gpio",
            "gpio:2",
            "--watch-gpio",
            "gpio:5",
            "--no-uart-stdout",
            "--no-key",
            "--output-dir",
        ])
        .arg(&out)
        .output()
        .expect("spawn labwired");
    let result = std::fs::read_to_string(out.join("result.json")).unwrap_or_else(|e| {
        panic!(
            "no result.json ({e}); stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let uart = std::fs::read_to_string(out.join("uart.log")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    (
        output.status.success(),
        serde_json::from_str(&result).expect("result.json parses"),
        uart,
    )
}

fn edges(result: &serde_json::Value, pin: &str) -> Vec<(u64, String)> {
    result["logic_edges"]["channels"]
        .as_array()
        .expect("logic_edges.channels")
        .iter()
        .find(|c| c["pin"].as_u64().map(|p| p.to_string()).as_deref() == Some(pin))
        .map(|c| {
            c["states"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| {
                    (
                        s["cycle"].as_u64().unwrap(),
                        s["state"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn encoder_and_button_drive_the_display_firmware_with_exact_edge_cycles() {
    let root = repo_root();
    let (ok, result, uart) = run(&root, true, "pos");
    assert!(ok, "verdict must pass:\n{result:#}\nUART:\n{uart}");
    assert_eq!(result["status"], "pass", "{result:#}");
    assert!(
        uart.contains("GC9A01_READY"),
        "firmware never started:\n{uart}"
    );
    for state in [
        "presses=0 detents=0",
        "presses=1 detents=0",
        "presses=1 detents=1",
        "presses=1 detents=2",
        "presses=1 detents=3",
    ] {
        assert!(uart.contains(state), "missing `{state}` in UART:\n{uart}");
    }
    for (pin, golden) in GOLDEN_EDGES {
        let golden: Vec<(u64, String)> = golden.iter().map(|(c, s)| (*c, s.to_string())).collect();
        assert_eq!(
            edges(&result, pin),
            golden,
            "gpio {pin}: contact edges moved off the every-cycle service cycles"
        );
    }
}

#[test]
fn without_stimuli_the_same_firmware_fails_the_same_oracle() {
    let root = repo_root();
    let (ok, result, uart) = run(&root, false, "neg");
    assert!(!ok, "no input must not satisfy the oracle:\n{result:#}");
    assert_eq!(result["status"], "fail", "{result:#}");
    assert!(
        uart.contains("STATE presses=0 detents=0") && !uart.contains("presses=1"),
        "firmware reacted without any stimulus:\n{uart}"
    );
    for pin in ["1", "2", "5"] {
        assert!(
            edges(&result, pin).len() <= 1,
            "gpio {pin} moved with nobody touching it"
        );
    }
}
