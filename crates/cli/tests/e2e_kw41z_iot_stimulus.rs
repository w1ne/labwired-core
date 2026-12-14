// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.
//
// End-to-end coverage for schema 1.2 stimuli in examples/kw41z-iot-activity.
// Run the same FRDM-KW41Z firmware and scripts as the CLI example. With the
// FXOS8700 at rest, UART should report only MOOD=CALM. Driving X to +2 g
// mid-run should produce MOOD=ACTIVE after the initial CALM reading.

use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

struct ActivityRun {
    exit_code: Option<i32>,
    stderr: String,
    uart: String,
    status: String,
}

/// Run one IoT activity scenario script (relative to the repo root) through the
/// `labwired test` CLI and collect its result + UART log.
fn run_activity(script_rel: &str) -> ActivityRun {
    let root = repo_root();
    let out_dir = labwired_cli::test_support::unique_temp_dir("labwired-iot");
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(&root)
        .args([
            "test",
            "--script",
            script_rel,
            "--no-uart-stdout",
            "--output-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("execute labwired");

    let uart = std::fs::read_to_string(out_dir.join("uart.log")).unwrap_or_default();
    let result_json =
        std::fs::read_to_string(out_dir.join("result.json")).expect("read result.json");
    let result: serde_json::Value = serde_json::from_str(&result_json).expect("parse result.json");
    let status = result["status"].as_str().unwrap_or("").to_string();

    let _ = std::fs::remove_dir_all(&out_dir);
    ActivityRun {
        exit_code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        uart,
        status,
    }
}

#[test]
fn monitor_stays_calm_without_a_stimulus() {
    let run = run_activity("examples/kw41z-iot-activity/calm.yaml");
    assert_eq!(
        run.exit_code,
        Some(0),
        "expected exit 0 (assertions pass); stderr: {}",
        run.stderr
    );
    assert_eq!(run.status, "pass", "expected result.json status=pass");

    assert!(
        run.uart.contains("MOOD=CALM"),
        "baseline should report CALM\n--- uart ---\n{}",
        run.uart
    );
    assert!(
        !run.uart.contains("MOOD=ACTIVE"),
        "baseline (no stimulus) must never go ACTIVE\n--- uart ---\n{}",
        run.uart
    );
}

#[test]
fn stimulus_activates_the_monitor_mid_run() {
    let run = run_activity("examples/kw41z-iot-activity/stimulus-shake.yaml");
    assert_eq!(
        run.exit_code,
        Some(0),
        "expected exit 0 (both MOOD assertions pass); stderr: {}",
        run.stderr
    );
    assert_eq!(run.status, "pass", "expected result.json status=pass");

    // The stimulus was actually applied (logged by the runner), not silently
    // swallowed by a bad channel name.
    assert!(
        run.stderr.contains("stimulus: x = 2"),
        "expected the runner to log the applied stimulus\n--- stderr ---\n{}",
        run.stderr
    );

    assert!(
        run.uart.contains("MOOD=CALM"),
        "expected CALM before the stimulus\n--- uart ---\n{}",
        run.uart
    );
    assert!(
        run.uart.contains("MOOD=ACTIVE"),
        "expected ACTIVE after the X=+2 g stimulus\n--- uart ---\n{}",
        run.uart
    );

    // The first transition must be from CALM to ACTIVE.
    let first_calm = run.uart.find("MOOD=CALM").unwrap();
    let first_active = run.uart.find("MOOD=ACTIVE").unwrap();
    assert!(
        first_calm < first_active,
        "CALM should appear before ACTIVE (stimulus drove the transition)"
    );
}
