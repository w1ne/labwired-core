use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DISTANCE_TOLERANCE_CM: u32 = 1;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn run_fixture(root: &Path, script: &str, label: &str) -> (Output, String, serde_json::Value) {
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
        .arg(root.join("examples/esp32s3-hcsr04-minimal").join(script))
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
    assert!(
        positive.status.success(),
        "distance-change test failed: {}\nUART:\n{positive_uart}",
        String::from_utf8_lossy(&positive.stderr)
    );
    assert_distance_observed(&positive_uart, 25);
    assert_distance_observed(&positive_uart, 90);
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
        "readings must bracket the applied stimulus"
    );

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
