use std::path::PathBuf;
use std::process::Command;

#[test]
fn test_cli_json_metrics() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    // `CARGO_BIN_EXE_labwired` is cargo's own path to the built binary. A
    // hardcoded `target/debug/labwired` is wrong whenever the target dir is
    // not the default — a `CARGO_TARGET_DIR` env var or a `[build] target-dir`
    // in .cargo/config.toml, both of which are ordinary things to set when the
    // build tree lives on another disk.
    let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_labwired"));
    let elf_path = root.join("tests/fixtures/uart-ok-thumbv7m.elf");

    let mut cmd = Command::new(bin_path);
    cmd.args(["--firmware", elf_path.to_str().unwrap(), "--json"]);

    let output = cmd.output().expect("Failed to execute command");
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Find the last JSON line (the performance report)
    let last_json = stdout
        .lines()
        .rfind(|l| l.contains("\"status\":\"finished\""));
    assert!(
        last_json.is_some(),
        "Performance report JSON not found in output. Stdout: {}",
        stdout
    );

    let json: serde_json::Value =
        serde_json::from_str(last_json.unwrap()).expect("Failed to parse JSON");
    assert_eq!(json["status"], "finished");
    assert!(json["total_cycles"].as_u64().unwrap() > 0);
}

#[test]
fn test_cli_vcd_generation() {
    let vcd_path = "integration_test.vcd";
    if PathBuf::from(vcd_path).exists() {
        std::fs::remove_file(vcd_path).ok();
    }

    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    // `CARGO_BIN_EXE_labwired` is cargo's own path to the built binary. A
    // hardcoded `target/debug/labwired` is wrong whenever the target dir is
    // not the default — a `CARGO_TARGET_DIR` env var or a `[build] target-dir`
    // in .cargo/config.toml, both of which are ordinary things to set when the
    // build tree lives on another disk.
    let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_labwired"));
    let elf_path = root.join("tests/fixtures/uart-ok-thumbv7m.elf");

    let mut cmd = Command::new(bin_path);
    cmd.args(["--firmware", elf_path.to_str().unwrap(), "--vcd", vcd_path]);

    let output = cmd.output().expect("Failed to execute command");
    assert!(output.status.success());

    let path = PathBuf::from(vcd_path);
    assert!(path.exists(), "VCD file was not generated");

    let content = std::fs::read_to_string(&path).expect("Failed to read VCD");
    assert!(content.contains("$timescale"), "VCD header missing");
    assert!(
        content.contains("$var wire 32"),
        "VCD signal definitions missing"
    );

    // Count $var declarations and # timestamp events.
    let var_count = content.lines().filter(|l| l.starts_with("$var")).count();
    assert!(
        var_count >= 1,
        "VCD must declare at least 1 $var signal, got {var_count}"
    );
    let timestamp_count = content
        .lines()
        .filter(|l| l.starts_with('#') && l[1..].chars().all(|c| c.is_ascii_digit()))
        .count();
    assert!(
        timestamp_count >= 1,
        "VCD must have at least 1 # timestamp event, got {timestamp_count}"
    );
    eprintln!("[vcd] $var count={var_count}, # timestamps={timestamp_count}");

    std::fs::remove_file(vcd_path).ok();
}

#[test]
fn test_asset_init() {
    let output_dir = "test-project-init";
    if PathBuf::from(output_dir).exists() {
        std::fs::remove_dir_all(output_dir).ok();
    }

    // `CARGO_BIN_EXE_labwired` is cargo's own path to the built binary. A
    // hardcoded `target/debug/labwired` is wrong whenever the target dir is
    // not the default — a `CARGO_TARGET_DIR` env var or a `[build] target-dir`
    // in .cargo/config.toml, both of which are ordinary things to set when the
    // build tree lives on another disk.
    let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_labwired"));

    let mut cmd = Command::new(bin_path);
    cmd.args(["asset", "init", "-o", output_dir]);

    let output = cmd.output().expect("Failed to execute command");
    assert!(output.status.success());

    let system_yaml = PathBuf::from(output_dir).join("system.yaml");
    assert!(system_yaml.exists());

    let content = std::fs::read_to_string(system_yaml).expect("Failed to read system.yaml");
    assert!(content.contains("chip: \"stm32f103.yaml\""));

    std::fs::remove_dir_all(output_dir).ok();
}

/// Zephyr keeps initialised data in flash after `.text` and copies it to RAM
/// at startup. Adding a `--flash-image` piece must not move that copy to its
/// RAM address, or the startup code copies erased flash and the image faults.
#[test]
fn flash_image_keeps_the_firmware_data_at_its_flash_load_address() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let piece =
        std::env::temp_dir().join(format!("labwired-flash-piece-{}.bin", std::process::id()));
    std::fs::write(&piece, [0u8; 16]).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .current_dir(&root)
        .arg("run")
        .arg("--chip")
        .arg("configs/chips/amap42kp.yaml")
        .arg("--firmware")
        .arg("tests/fixtures/amap42kp-zephyr-hello.elf")
        .arg("--flash-image")
        .arg(format!("{}@0x1f0000", piece.display()))
        .args(["--max-steps", "20000000"])
        .output()
        .expect("Failed to execute command");
    std::fs::remove_file(&piece).ok();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Hello World! apollo4p_evb/apollo4p"),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `--system` without `--chip` composes `--flash-image` pieces like the
/// `--chip` path: a piece in free flash keeps the firmware booting, and a
/// piece over the firmware is refused instead of being dropped.
#[test]
fn system_run_composes_flash_image_pieces() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let piece = std::env::temp_dir().join(format!(
        "labwired-system-flash-piece-{}.bin",
        std::process::id()
    ));
    std::fs::write(&piece, [0u8; 16]).unwrap();
    let run = |offset: &str| {
        Command::new(env!("CARGO_BIN_EXE_labwired"))
            .current_dir(&root)
            .arg("run")
            .arg("--system")
            .arg("configs/systems/apollo4p-evb.yaml")
            .arg("--firmware")
            .arg("tests/fixtures/amap42kp-zephyr-hello.elf")
            .arg("--flash-image")
            .arg(format!("{}@{offset}", piece.display()))
            .args(["--max-steps", "20000000"])
            .output()
            .expect("Failed to execute command")
    };
    let free = run("0x1f0000");
    let over_firmware = run("0x18000");
    std::fs::remove_file(&piece).ok();

    let stdout = String::from_utf8_lossy(&free.stdout);
    assert!(
        stdout.contains("Hello World! apollo4p_evb/apollo4p"),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&free.stderr)
    );
    let stderr = String::from_utf8_lossy(&over_firmware.stderr);
    assert_eq!(over_firmware.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(
        stderr.contains("overlapping flash segments"),
        "stderr:\n{stderr}"
    );
}
