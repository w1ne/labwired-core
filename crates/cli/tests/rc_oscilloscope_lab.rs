// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("Failed to canonicalize repo root")
}

fn temp_artifacts_dir(prefix: &str) -> PathBuf {
    let dir = labwired_cli::test_support::unique_temp_dir(&format!("labwired-golden-{prefix}"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

// The example's own test.yaml expects
// `../../target/thumbv7em-none-eabi/release/rc-oscilloscope-lab`, built by
// `cargo build -p rc-oscilloscope-lab --release --target thumbv7em-none-eabi`.
const FIRMWARE_REL: &str = "target/thumbv7em-none-eabi/release/rc-oscilloscope-lab";

/// Largest allowed `tau_us` difference between the two solvers.
const TAU_TOLERANCE_US: u32 = 10;

fn firmware_present(root: &std::path::Path) -> bool {
    if root.join(FIRMWARE_REL).exists() {
        return true;
    }
    labwired_core::test_support::skip_or_fail_missing_firmware(
        "rc-oscilloscope-lab",
        "rc-oscilloscope-lab firmware ELF",
        "cargo build -p rc-oscilloscope-lab --release --target thumbv7em-none-eabi",
    );
    false
}

/// Runs `script` through the real CLI and returns the `tau_us` the firmware
/// printed, after the script's own assertions and `rc_shape=ok` held.
fn run_and_read_tau(root: &std::path::Path, script: &std::path::Path, label: &str) -> u32 {
    let out_dir = temp_artifacts_dir(label);
    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(root)
        .args([
            "test",
            "--script",
            script.to_str().unwrap(),
            "--no-uart-stdout",
            "--output-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("Failed to execute labwired");

    assert_eq!(
        output.status.code(),
        Some(0),
        "{label}: expected exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let result_path = out_dir.join("result.json");
    assert!(result_path.exists(), "{label}: result.json not produced");
    let result_json = std::fs::read_to_string(&result_path).expect("read result.json");
    let result: serde_json::Value = serde_json::from_str(&result_json).expect("parse result.json");
    assert_eq!(
        result["status"], "pass",
        "{label}: expected status=pass in result.json: {result}"
    );

    let uart_log = std::fs::read_to_string(out_dir.join("uart.log")).expect("read uart.log");
    let _ = std::fs::remove_dir_all(&out_dir);

    assert!(
        uart_log.contains("rc_shape=ok"),
        "{label}: uart output missing rc_shape=ok:\n{uart_log}"
    );

    // Only a real RC charge curve produces tau_us in 800..1200 (R1=10k,
    // C1=100n -> tau=1ms); a flat ADC never crosses and a placeholder ramp
    // crosses far too late, so this is the load-bearing physics assertion.
    let tau_us: u32 = uart_log
        .lines()
        .find_map(|line| line.split("tau_us=").nth(1))
        .and_then(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("{label}: no tau_us=<n> found in uart output:\n{uart_log}"));
    assert!(
        (800..1200).contains(&tau_us),
        "{label}: tau_us={tau_us} out of expected range 800..1200"
    );
    tau_us
}

// Runs the RC oscilloscope lab's own test.yaml through the real CLI, the
// same way the golden examples do. That script prints `tau_us=<n>` after
// integrating the RC charge curve in the in-core analog engine and asserts
// it, plus `rc_shape=ok`, itself — but nothing in CI built the firmware it
// needs, so `scripts/example_smokes.sh` (nightly only) reported the missing
// ELF as UNCOVERED rather than a failure. A demo test that never runs is a
// false pass; this makes core-full build the firmware and run it for real.
#[test]
fn rc_oscilloscope_lab_test_yaml_passes() {
    let root = repo_root();
    if !firmware_present(&root) {
        return;
    }
    run_and_read_tau(
        &root,
        std::path::Path::new("examples/rc-oscilloscope-lab/test.yaml"),
        "rc-oscilloscope-lab",
    );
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

/// The same firmware and test script, with the RC model switched to
/// `config.solver: ngspice`. The firmware measures the time constant from
/// its own ADC reads, so this compares the two solvers at the firmware's
/// output, through the full `labwired test` path, not only at the model's
/// boundaries.
#[test]
fn rc_oscilloscope_lab_measures_the_same_tau_on_ngspice() {
    let root = repo_root();
    if !firmware_present(&root) {
        return;
    }
    if !libngspice_ready() {
        eprintln!("SKIP: python3 cannot load libngspice; no run was compared");
        return;
    }
    let example = root.join("examples/rc-oscilloscope-lab");
    let system = std::fs::read_to_string(example.join("system.yaml")).expect("read system.yaml");
    let script = std::fs::read_to_string(example.join("test.yaml")).expect("read test.yaml");
    let spiced_system = system
        .replace("../../configs/", &format!("{}/configs/", root.display()))
        .replace(
            "      vdd: 3.3\n",
            "      vdd: 3.3\n      solver: ngspice\n",
        );
    assert!(
        spiced_system.contains("solver: ngspice\n") && !spiced_system.contains("\"../../"),
        "the example's system.yaml changed shape; update this rewrite:\n{spiced_system}"
    );

    let dir = temp_artifacts_dir("rc-oscilloscope-lab-ngspice-inputs");
    std::fs::write(dir.join("system.yaml"), spiced_system).expect("write system.yaml");
    let spiced_script = script
        .replace("\"../../target/", &format!("\"{}/target/", root.display()))
        .replace(
            "\"./system.yaml\"",
            &format!("\"{}\"", dir.join("system.yaml").display()),
        );
    let spiced_script_path = dir.join("test.yaml");
    std::fs::write(&spiced_script_path, spiced_script).expect("write test.yaml");

    let in_core = run_and_read_tau(
        &root,
        std::path::Path::new("examples/rc-oscilloscope-lab/test.yaml"),
        "rc-oscilloscope-lab-in-core",
    );
    let spiced = run_and_read_tau(&root, &spiced_script_path, "rc-oscilloscope-lab-ngspice");

    // Negative control: the same script with a `python3` that cannot start
    // the ngspice host must fail. A pass here would mean the run above never
    // left the in-core engine.
    let fake_bin = dir.join("bin");
    std::fs::create_dir_all(&fake_bin).expect("create fake bin");
    let fake_python = fake_bin.join("python3");
    std::fs::write(&fake_python, "#!/bin/sh\nexit 1\n").expect("write fake python3");
    std::fs::set_permissions(
        &fake_python,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("chmod fake python3");
    let control_out = dir.join("control-out");
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let control = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(&root)
        .env("PATH", path)
        .args([
            "test",
            "--script",
            spiced_script_path.to_str().unwrap(),
            "--no-uart-stdout",
            "--output-dir",
            control_out.to_str().unwrap(),
        ])
        .output()
        .expect("Failed to execute labwired");
    let control_stderr = String::from_utf8_lossy(&control.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    assert_ne!(
        control.status.code(),
        Some(0),
        "the ngspice run passed without an ngspice host; stderr: {control_stderr}"
    );
    assert!(
        // The fake host dies at start-up or at the first step, by timing.
        control_stderr.contains("co-sim: failed to start the declared models")
            || control_stderr.contains("co-sim step failed"),
        "the control failed for another reason; stderr: {control_stderr}"
    );
    eprintln!("tau_us: in-core {in_core}, ngspice {spiced}");
    assert!(
        in_core.abs_diff(spiced) <= TAU_TOLERANCE_US,
        "tau_us: in-core {in_core} vs ngspice {spiced}"
    );
}
