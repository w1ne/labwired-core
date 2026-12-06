use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DISTANCE_TOLERANCE_CM: u32 = 1;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn run_script_path(
    root: &Path,
    script_path: &Path,
    label: &str,
) -> (Output, String, serde_json::Value) {
    let out_dir = root
        .join("target")
        .join(format!("esp32s3-hcsr04-minimal-{label}"));
    let _ = std::fs::remove_dir_all(&out_dir);
    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(root)
        // The S3 fast-boot harness reads DROM even though it uses ROM thunks.
        // Pin it to the checked-in Espressif image, independent of the host.
        .env(
            "LABWIRED_ESP32S3_DROM",
            root.join("crates/core/roms/esp32s3/esp32s3_drom.bin"),
        )
        .env_remove("LABWIRED_ESP32S3_FLASH")
        .env_remove("LABWIRED_ESP32C3_FLASH")
        .arg("test")
        .arg("--script")
        .arg(script_path)
        .arg("--output-dir")
        .arg(&out_dir)
        .arg("--no-uart-stdout")
        .output()
        .expect("run LabWired fixture script");
    let uart = std::fs::read_to_string(out_dir.join("uart.log")).unwrap_or_default();
    let result = std::fs::read(out_dir.join("result.json")).expect("test result");
    (
        output,
        uart,
        serde_json::from_slice(&result).expect("valid test result JSON"),
    )
}

fn run_fixture(root: &Path, script: &str, label: &str) -> (Output, String, serde_json::Value) {
    run_script_path(
        root,
        &root.join("examples/esp32s3-hcsr04-minimal").join(script),
        label,
    )
}

fn reported_distances(uart: &str) -> Vec<u32> {
    uart.lines()
        .filter_map(|line| line.strip_prefix("SONAR_CM="))
        .filter_map(|value| value.parse().ok())
        .collect()
}

fn assert_distance_observed(uart: &str, expected_cm: u32) {
    let readings = reported_distances(uart);
    assert!(
        readings
            .iter()
            .any(|actual| actual.abs_diff(expected_cm) <= DISTANCE_TOLERANCE_CM),
        "no firmware measurement within {DISTANCE_TOLERANCE_CM} cm of {expected_cm}; readings={readings:?}\nUART:\n{uart}"
    );
}

fn assert_bracketing_25_to_90(
    output: &Output,
    uart: &str,
    result: &serde_json::Value,
    label: &str,
) {
    assert!(
        output.status.success(),
        "{label} failed: {}\nUART:\n{uart}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_distance_observed(uart, 25);
    assert_distance_observed(uart, 90);
    let stimulus = &result["stimuli"][0];
    assert_eq!(stimulus["component"], "sonar");
    assert_eq!(stimulus["channel"], "distance");
    assert_eq!(stimulus["value"], 90.0);
    assert_eq!(stimulus["outcome"], "applied");
    let at = stimulus["at_cycle"].as_u64().expect("stimulus cycle");
    let lines = result["uart_lines"]["lines"]
        .as_array()
        .expect("UART lines");
    let reading_cycle = |expected: u32| {
        lines
            .iter()
            .find(|line| {
                line["text"]
                    .as_str()
                    .and_then(|text| text.strip_prefix("SONAR_CM="))
                    .and_then(|value| value.parse::<u32>().ok())
                    .is_some_and(|value| value.abs_diff(expected) <= DISTANCE_TOLERANCE_CM)
            })
            .and_then(|line| line["end_cycle"].as_u64())
            .expect("timestamped distance reading")
    };
    assert!(
        reading_cycle(25) < at && at < reading_cycle(90),
        "{label}: readings must bracket the applied stimulus"
    );
}

#[test]
fn generic_hcsr04_firmware_observes_distance_change_and_miswire_timeout() {
    let root = workspace_root();
    let fixture = root.join("tests/fixtures/esp32s3-hcsr04-minimal/firmware.elf");
    assert!(
        fixture.is_file(),
        "run examples/esp32s3-hcsr04-minimal/ci/build-firmware.sh first"
    );

    let (positive, positive_uart, result) =
        run_fixture(&root, "sonar-distance-change.yaml", "positive");
    assert_bracketing_25_to_90(&positive, &positive_uart, &result, "distance-change test");

    let (negative, negative_uart, _) =
        run_fixture(&root, "sonar-miswired-negative-control.yaml", "negative");
    assert!(
        negative.status.success(),
        "miswired negative control failed: {}\nUART:\n{negative_uart}",
        String::from_utf8_lossy(&negative.stderr)
    );
    assert!(
        !negative_uart.contains("SONAR_CM"),
        "miswired sensor produced a distance reading:\n{negative_uart}"
    );
    assert!(
        negative_uart.matches("SONAR_TIMEOUT").count() >= 2,
        "miswired sensor must produce multiple timeouts:\n{negative_uart}"
    );
}

#[test]
fn generic_hcsr04_inherits_system_and_chip_cpu_hz_without_device_clock() {
    let root = workspace_root();
    let fixture = root.join("tests/fixtures/esp32s3-hcsr04-minimal/firmware.elf");
    assert!(
        fixture.is_file(),
        "run examples/esp32s3-hcsr04-minimal/ci/build-firmware.sh first"
    );

    // 1. Checked-in default-clock variant: top-level `cpu_hz: 240_000_000` is
    //    present, device-level `cpu_hz` is omitted (exact issue #2410 repro).
    //    Pre-fix, the device silently fell back to 80 MHz and the firmware
    //    reported ~8 cm and ~30 cm instead of 25 cm and 90 cm.
    let (default_clock, default_uart, default_result) = run_fixture(
        &root,
        "sonar-distance-change-default-clock.yaml",
        "default-clock",
    );
    assert_bracketing_25_to_90(
        &default_clock,
        &default_uart,
        &default_result,
        "default-clock (system cpu_hz) variant",
    );

    // Helper to run an ephemeral variant with a custom top-level `cpu_hz:` line
    // (or none at all) and no device-level `cpu_hz`.
    let tmp_dir = root.join("target/esp32s3-hcsr04-minimal-clock-variants");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create clock-variant temp dir");
    let chip_path = root.join("configs/chips/esp32s3.yaml");
    let run_variant = |label: &str, top_cpu_hz_line: &str| {
        let sys_path = tmp_dir.join(format!("system-{label}.yaml"));
        let script_path = tmp_dir.join(format!("script-{label}.yaml"));
        std::fs::write(
            &sys_path,
            format!(
                "name: \"esp32s3-hcsr04-{label}\"\nchip: \"{}\"\n{top_cpu_hz_line}debug_uart: \"uart0\"\nexternal_devices:\n  - id: \"sonar\"\n    type: \"hc-sr04\"\n    connection: \"gpio\"\n    config:\n      trig_pin: \"GPIO4\"\n      echo_pin: \"GPIO5\"\n      distance_cm: 25.0\nboard_io: []\n",
                chip_path.display()
            ),
        )
        .expect("write variant system manifest");
        std::fs::write(
            &script_path,
            format!(
                "schema_version: \"1.2\"\ninputs:\n  profile: \"arduino-esp32\"\n  firmware: \"{}\"\n  system: \"{}\"\nlimits:\n  max_steps: 17000000\n  max_uart_bytes: 4096\nstimuli:\n  - target: {{ component: \"sonar\", channel: \"distance\" }}\n    trigger: !after_cycles {{ cycles: 2000000 }}\n    value: 90.0\nassertions:\n  - uart_contains: \"SONAR_READY\"\n",
                fixture.display(),
                sys_path.display()
            ),
        )
        .expect("write variant script");
        run_script_path(&root, &script_path, label)
    };

    // 2. Chip-inherited variant: BOTH top-level `cpu_hz` and device `cpu_hz`
    //    omitted — device must inherit 240 MHz from `configs/chips/esp32s3.yaml`.
    let (chip_only, chip_uart, chip_result) = run_variant("chip-inherited", "");
    assert_bracketing_25_to_90(
        &chip_only,
        &chip_uart,
        &chip_result,
        "chip-inherited (no system or device cpu_hz) variant",
    );

    // 3. Negative control: deliberately set top-level `cpu_hz: 80_000_000` (with
    //    device `cpu_hz` omitted) while running the 240 MHz firmware. Proves
    //    that system `cpu_hz` propagates to the device and that a 3x clock
    //    mismatch is directly observable (~8 cm and ~30 cm, matching the
    //    pre-fix defect).
    let (mismatch, mismatch_uart, _) = run_variant("mismatch-80mhz", "cpu_hz: 80_000_000\n");
    assert!(
        mismatch.status.success(),
        "80 MHz mismatch control failed to run: {}\nUART:\n{mismatch_uart}",
        String::from_utf8_lossy(&mismatch.stderr)
    );
    assert_distance_observed(&mismatch_uart, 8);
    assert_distance_observed(&mismatch_uart, 30);

    // 4. Config-error artifact hygiene: re-running with an unsupported S3 clock
    //    (120 MHz, not an 80 MHz APB multiple) in the same `--output-dir` as a
    //    prior passing run must exit non-zero and overwrite `result.json` with
    //    `stop_reason == "config_error"` rather than leaving stale pass output.
    let reused_out_dir = root.join("target/esp32s3-hcsr04-minimal-mismatch-80mhz");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(reused_out_dir.join("result.json")).expect("prior passing result.json")
        )
        .expect("valid prior result.json")["status"],
        "pass"
    );
    let stale_manifest = reused_out_dir.join("run-manifest.json");
    std::fs::write(&stale_manifest, "{\"results\":{\"status\":\"pass\"}}")
        .expect("seed stale run-manifest.json");
    let invalid_sys = tmp_dir.join("system-invalid-120mhz.yaml");
    let invalid_script = tmp_dir.join("script-invalid-120mhz.yaml");
    std::fs::write(
        &invalid_sys,
        format!(
            "name: \"esp32s3-hcsr04-invalid-120mhz\"\nchip: \"{}\"\ncpu_hz: 120_000_000\ndebug_uart: \"uart0\"\nexternal_devices:\n  - id: \"sonar\"\n    type: \"hc-sr04\"\n    connection: \"gpio\"\n    config:\n      trig_pin: \"GPIO4\"\n      echo_pin: \"GPIO5\"\n      distance_cm: 25.0\nboard_io: []\n",
            chip_path.display()
        ),
    )
    .expect("write invalid-clock system manifest");
    std::fs::write(
        &invalid_script,
        format!(
            "schema_version: \"1.2\"\ninputs:\n  profile: \"arduino-esp32\"\n  firmware: \"{}\"\n  system: \"{}\"\nlimits:\n  max_steps: 17000000\n  max_uart_bytes: 4096\nassertions:\n  - uart_contains: \"SONAR_READY\"\n",
            fixture.display(),
            invalid_sys.display()
        ),
    )
    .expect("write invalid-clock script");
    let invalid_output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(&root)
        .env(
            "LABWIRED_ESP32S3_DROM",
            root.join("crates/core/roms/esp32s3/esp32s3_drom.bin"),
        )
        .env_remove("LABWIRED_ESP32S3_FLASH")
        .env_remove("LABWIRED_ESP32C3_FLASH")
        .arg("test")
        .arg("--script")
        .arg(&invalid_script)
        .arg("--output-dir")
        .arg(&reused_out_dir)
        .arg("--no-uart-stdout")
        .output()
        .expect("run invalid-clock script");
    assert_eq!(
        invalid_output.status.code(),
        Some(2),
        "unsupported 120 MHz S3 clock must exit with CONFIG_ERROR (2)"
    );
    let overwritten_result: serde_json::Value = serde_json::from_slice(
        &std::fs::read(reused_out_dir.join("result.json")).expect("overwritten result.json"),
    )
    .expect("valid overwritten result.json");
    assert_eq!(
        overwritten_result["status"], "error",
        "{overwritten_result}"
    );
    assert_eq!(
        overwritten_result["stop_reason"], "config_error",
        "{overwritten_result}"
    );
    let message = overwritten_result["message"]
        .as_str()
        .expect("config_error message string");
    assert!(
        message.contains("cpu_hz") && message.contains("120000000"),
        "expected ESP32-S3 120 MHz clock validation message, got: {message}"
    );
    assert!(
        !stale_manifest.exists(),
        "stale passing run-manifest.json must be removed on config_error"
    );
}
