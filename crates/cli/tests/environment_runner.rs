// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.

//! Black-box contract tests for the released multi-node `labwired test` runner.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn unique_dir(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before Unix epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "labwired-environment-runner-{label}-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temporary environment directory");
    dir
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates directory")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn write_two_node_environment(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    // Deliberately list beta first: the runner contract serializes and captures
    // nodes in lexical id order, not input-manifest order.
    write_two_node_environment_in_order(dir, &["beta", "alpha"])
}

fn write_two_node_environment_in_order(
    dir: &Path,
    node_order: &[&str],
) -> (PathBuf, PathBuf, PathBuf) {
    assert_eq!(node_order.len(), 2, "fixture world must contain two nodes");
    let root = workspace_root();
    let firmware = std::fs::canonicalize(root.join("tests/fixtures/uart-ok-thumbv7m.elf"))
        .expect("fixture firmware");
    let system = std::fs::canonicalize(root.join("configs/systems/ci-fixture-uart1.yaml"))
        .expect("fixture system manifest");
    let environment = dir.join("two-node.yaml");

    let nodes = node_order
        .iter()
        .map(|id| {
            format!(
                "  - id: {id}\n    system: \"{}\"\n    firmware: \"{}\"\n",
                system.display(),
                firmware.display(),
            )
        })
        .collect::<String>();
    std::fs::write(
        &environment,
        format!(
            r#"schema_version: "1.0"
name: fixture-world
nodes:
{}"#,
            nodes,
        ),
    )
    .expect("write environment manifest");

    (environment, firmware, system)
}

/// A valid mixed world: `alpha` writes unmapped UART MMIO, while `beta` runs a
/// supported UART system and deliberately halts. This keeps fidelity evidence
/// and a runtime error independent, rather than relying on an invalid image
/// memory map to manufacture both outcomes.
fn write_fidelity_and_halt_two_node_environment(dir: &Path) -> PathBuf {
    let root = workspace_root();
    let unmapped_uart_firmware =
        std::fs::canonicalize(root.join("tests/fixtures/uart-then-bkpt-thumbv7m.elf"))
            .expect("unmapped UART fixture firmware");
    let halting_firmware =
        std::fs::canonicalize(root.join("tests/fixtures/uart-then-bkpt-thumbv7m.elf"))
            .expect("halting fixture firmware");
    let supported_system =
        std::fs::canonicalize(root.join("configs/systems/ci-fixture-uart1.yaml"))
            .expect("supported UART system fixture");
    let chip = dir.join("tiny-chip.yaml");
    let system = dir.join("tiny-system.yaml");
    let environment = dir.join("tiny-two-node.yaml");

    std::fs::write(
        &chip,
        r#"name: "tiny"
arch: "arm"
core: "cortex-m3"
flash:
  base: 0x0
  size: "128KB"
ram:
  base: 0x20000000
  size: "128KB"
peripherals: []
"#,
    )
    .expect("write tiny chip");
    std::fs::write(
        &system,
        r#"name: "tiny-system"
chip: "tiny-chip.yaml"
"#,
    )
    .expect("write tiny system");
    std::fs::write(
        &environment,
        format!(
            r#"schema_version: "1.0"
name: tiny-world
nodes:
  - id: alpha
    system: "tiny-system.yaml"
    firmware: "{}"
  - id: beta
    system: "{}"
    firmware: "{}"
"#,
            unmapped_uart_firmware.display(),
            supported_system.display(),
            halting_firmware.display(),
        ),
    )
    .expect("write tiny environment manifest");

    environment
}

fn assert_sha256(value: &serde_json::Value) {
    let value = value.as_str().expect("SHA-256 string");
    assert_eq!(value.len(), 64, "SHA-256 must be 64 hex characters");
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "SHA-256 must be lowercase hexadecimal: {value}"
    );
}

fn run_environment_script(dir: &Path, script: &str, extra_args: &[&str]) -> std::process::Output {
    run_environment_script_with_env(dir, script, extra_args, &[])
}

fn run_environment_script_with_env(
    dir: &Path,
    script: &str,
    extra_args: &[&str],
    environment: &[(&str, &str)],
) -> std::process::Output {
    let script_path = dir.join("gate.yaml");
    std::fs::write(&script_path, script).expect("write environment test script");
    let output_dir = dir.join("artifacts");

    let mut command = Command::new(env!("CARGO_BIN_EXE_labwired"));
    command
        .arg("test")
        .arg("--script")
        .arg(&script_path)
        .arg("--no-uart-stdout")
        .arg("--output-dir")
        .arg(&output_dir);
    command.args(extra_args);
    command.envs(environment.iter().copied());
    command.output().expect("run labwired environment test")
}

#[test]
fn unsupported_fd_halt_invalidates_passing_environment_assertion() {
    let dir = unique_dir("unsupported-fd");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let sender = root.join("crates/cli/tests/fixtures/can-fd-halt/sender.elf");
    let receiver = root.join("crates/cli/tests/fixtures/can-fd-halt/receiver.elf");
    std::fs::write(
        dir.join("can.yaml"),
        format!(
            r#"schema_version: "1.0"
name: unsupported-fd
nodes:
  - id: sender
    system: "{system}"
    firmware: "{sender}"
  - id: receiver
    system: "{system}"
    firmware: "{receiver}"
interconnects:
  - type: can_bus
    nodes: [sender, receiver]
    config:
      id: test-bus
      peripheral: fdcan1
"#,
            system = system.display(),
            sender = sender.display(),
            receiver = receiver.display()
        ),
    )
    .unwrap();
    let script = r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 1000
assertions:
  - memory_value:
      node: receiver
      address: 0x4000a490
      expected_value: 0
      size: 32
      mask: 0x7f
"#;
    let output = run_environment_script(&dir, script, &[]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap()).unwrap();
    assert_eq!(result["assertions"][0]["passed"], true);
    assert_eq!(result["status"], "error");
    assert_eq!(result["can_buses"][0]["halted_on_unsupported_fd"], true);
    assert_eq!(result["can_buses"][0]["totals"]["ok"], 0);
    let message = result["message"].as_str().unwrap();
    assert!(
        message.contains("test-bus") && message.contains("unsupported CAN FD"),
        "{message}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
    assert!(
        junit.contains("<error")
            && junit.contains("test-bus")
            && junit.contains("unsupported CAN FD"),
        "{junit}"
    );
    let snapshot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/snapshot.json")).unwrap())
            .unwrap();
    assert_eq!(snapshot["status"], "error");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn busy_can_bus_pending_fd_is_inconclusive_but_classic_is_valid() {
    let dir = unique_dir("busy-can-pending");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let fixture = root.join("crates/cli/tests/fixtures/can-busy-pending");
    for (variant, fd) in [("delayed-fd.elf", true), ("delayed-classic.elf", false)] {
        std::fs::write(
            dir.join("can.yaml"),
            format!(
                r#"schema_version: "1.0"
name: busy-can
nodes:
  - id: starter
    system: "{system}"
    firmware: "{starter}"
  - id: delayed
    system: "{system}"
    firmware: "{delayed}"
interconnects:
  - type: can_bus
    nodes: [starter, delayed]
    config:
      id: test-bus
      peripheral: fdcan1
"#,
                system = system.display(),
                starter = fixture.join("starter.elf").display(),
                delayed = fixture.join(variant).display(),
            ),
        )
        .unwrap();
        let output = run_environment_script(
            &dir,
            r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 2
assertions:
  - memory_value:
      node: starter
      address: 0x4000a4c8
      expected_value: 1
      size: 32
      mask: 1
  - memory_value:
      node: delayed
      address: 0x4000a4c8
      expected_value: 1
      size: 32
      mask: 1
"#,
            &[],
        );
        let result: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap())
                .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if fd { 3 } else { 0 }),
            "{result}"
        );
        assert!(
            result["assertions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["passed"] == true),
            "{result}"
        );
        assert_eq!(result["can_buses"][0]["pending_unsupported_fd"], fd);
        assert_eq!(result["can_buses"][0]["halted_on_unsupported_fd"], false);
        assert_eq!(result["can_buses"][0]["totals"]["ok"], 0);
        if fd {
            assert_eq!(result["status"], "error");
            assert!(result["message"]
                .as_str()
                .unwrap()
                .contains("pending unsupported CAN FD"));
            let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
            assert!(junit.contains("<error") && junit.contains("pending unsupported CAN FD"));
        } else {
            assert_eq!(result["status"], "pass");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn active_fd_then_init_before_round_is_inconclusive() {
    let dir = unique_dir("can-mode-transition");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let fixture = root.join("crates/cli/tests/fixtures/can-mode-transition");
    let receiver = root.join("crates/cli/tests/fixtures/can-queued-fd/receiver.elf");
    for (variant, inconclusive) in [
        ("active-fd.elf", true),
        ("active-classic.elf", false),
        ("off-bus-fd.elf", false),
    ] {
        std::fs::write(
            dir.join("can.yaml"),
            format!(
                "schema_version: \"1.0\"\nname: mode-transition\nnodes:\n  - id: sender\n    system: \"{system}\"\n    firmware: \"{sender}\"\n  - id: receiver\n    system: \"{system}\"\n    firmware: \"{receiver}\"\ninterconnects:\n  - type: can_bus\n    nodes: [sender, receiver]\n    config:\n      id: test-bus\n      peripheral: fdcan1\n",
                system = system.display(),
                sender = fixture.join(variant).display(),
                receiver = receiver.display(),
            ),
        ).unwrap();
        let output = run_environment_script(
            &dir,
            r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 2
assertions:
  - memory_value:
      node: sender
      address: 0x4000a418
      expected_value: 1
      size: 32
      mask: 1
  - memory_value:
      node: sender
      address: 0x4000a4c8
      expected_value: 1
      size: 32
      mask: 1
"#,
            &[],
        );
        let result: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap())
                .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if inconclusive { 3 } else { 0 }),
            "{variant}: {result}"
        );
        assert!(
            result["assertions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["passed"] == true),
            "{variant}: {result}"
        );
        assert_eq!(
            result["can_buses"][0]["pending_unsupported_fd"], false,
            "{variant}: {result}"
        );
        assert_eq!(
            result["can_buses"][0]["halted_on_unsupported_fd"],
            inconclusive
        );
        let sender = result["can_buses"][0]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["node"] == "sender")
            .unwrap();
        assert_eq!(sender["on_bus"], false, "{variant}: {result}");
        assert_eq!(result["can_buses"][0]["totals"]["ok"], 0);
        if inconclusive {
            assert_eq!(result["status"], "error");
            assert!(result["message"]
                .as_str()
                .unwrap()
                .contains("halted on unsupported CAN FD"));
            let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
            assert!(junit.contains("<error") && junit.contains("halted on unsupported CAN FD"));
        } else {
            assert_eq!(result["status"], "pass");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hidden_fd_blocks_later_classic_traffic_in_exported_evidence() {
    let dir = unique_dir("can-hidden-fd-later-classic");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let transitions = root.join("crates/cli/tests/fixtures/can-mode-transition");
    let classic = root.join("crates/cli/tests/fixtures/can-busy-pending/delayed-classic.elf");
    let receiver = root.join("crates/cli/tests/fixtures/can-queued-fd/receiver.elf");
    for (variant, hidden_fd) in [
        ("active-fd.elf", true),
        ("off-bus-fd.elf", false),
        ("active-classic.elf", false),
    ] {
        std::fs::write(dir.join("can.yaml"), format!(
            "schema_version: \"1.0\"\nname: hidden-fd\nnodes:\n  - id: transition\n    system: \"{system}\"\n    firmware: \"{transition}\"\n  - id: classic\n    system: \"{system}\"\n    firmware: \"{classic}\"\n  - id: receiver\n    system: \"{system}\"\n    firmware: \"{receiver}\"\ninterconnects:\n  - type: can_bus\n    nodes: [transition, classic, receiver]\n    config:\n      id: test-bus\n      peripheral: fdcan1\n",
            system = system.display(), transition = transitions.join(variant).display(),
            classic = classic.display(), receiver = receiver.display(),
        )).unwrap();
        let script = format!(
            r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 1000
assertions:
  - memory_value:
      node: transition
      address: 0x4000a418
      expected_value: 1
      size: 32
      mask: 1
  - memory_value:
      node: classic
      address: 0x4000a4c8
      expected_value: {}
      size: 32
      mask: 1
"#,
            u8::from(hidden_fd)
        );
        let output = run_environment_script(&dir, &script, &[]);
        let result: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap())
                .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if hidden_fd { 3 } else { 0 }),
            "{variant}: {result}"
        );
        let bus = &result["can_buses"][0];
        assert_eq!(
            bus["halted_on_unsupported_fd"], hidden_fd,
            "{variant}: {bus}"
        );
        if hidden_fd {
            assert_eq!(bus["totals"]["ok"], 0, "{bus}");
            assert!(
                bus["frames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|f| f["result"] != "ok"),
                "{bus}"
            );
            assert_eq!(result["status"], "error");
            assert!(
                result["assertions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|a| a["passed"] == true),
                "{result}"
            );
            let snapshot: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join("artifacts/snapshot.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(snapshot["status"], "error");
            let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
            assert!(junit.contains("<error") && junit.contains("unsupported CAN FD"));
        } else {
            assert!(
                bus["totals"]["ok"].as_u64().unwrap() > 0,
                "{variant}: {bus}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn simultaneous_queued_fd_and_classic_are_inconclusive() {
    let dir = unique_dir("queued-can-fd");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let fixture = root.join("crates/cli/tests/fixtures/can-queued-fd");
    for (variant, fd) in [("queued-fd.elf", true), ("queued-classic.elf", false)] {
        std::fs::write(
            dir.join("can.yaml"),
            format!(
                "schema_version: \"1.0\"\nname: queued-can\nnodes:\n  - id: sender\n    system: \"{system}\"\n    firmware: \"{sender}\"\n  - id: receiver\n    system: \"{system}\"\n    firmware: \"{receiver}\"\ninterconnects:\n  - type: can_bus\n    nodes: [sender, receiver]\n    config:\n      id: test-bus\n      peripheral: fdcan1\n",
                system = system.display(),
                sender = fixture.join(variant).display(),
                receiver = fixture.join("receiver.elf").display(),
            ),
        ).unwrap();
        let output = run_environment_script(
            &dir,
            r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 2
assertions:
  - memory_value:
      node: sender
      address: 0x4000a4c8
      expected_value: 3
      size: 32
      mask: 3
"#,
            &[],
        );
        let result: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap())
                .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if fd { 3 } else { 0 }),
            "{result}"
        );
        assert_eq!(result["assertions"][0]["passed"], true, "{result}");
        assert_eq!(result["can_buses"][0]["pending_unsupported_fd"], false);
        assert_eq!(result["can_buses"][0]["halted_on_unsupported_fd"], fd);
        assert_eq!(result["can_buses"][0]["totals"]["ok"], 0);
        if fd {
            assert_eq!(result["status"], "error");
            assert!(result["message"]
                .as_str()
                .unwrap()
                .contains("halted on unsupported CAN FD"));
            let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
            assert!(junit.contains("<error") && junit.contains("halted on unsupported CAN FD"));
        } else {
            assert_eq!(result["status"], "pass");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unfinished_mixed_can_round_is_inconclusive() {
    let dir = unique_dir("unfinished-can-round");
    let root = workspace_root();
    let system = root.join("crates/core/tests/fixtures/h563-can-world-system.yaml");
    let sender = root.join("crates/cli/tests/fixtures/can-fd-halt/sender.elf");
    let receiver = root.join("crates/cli/tests/fixtures/can-fd-halt/receiver.elf");
    let write_environment = |sender: &Path| {
        std::fs::write(
            dir.join("can.yaml"),
            format!(
                r#"schema_version: "1.0"
name: mixed-can
nodes:
  - id: sender
    system: "{system}"
    firmware: "{sender}"
  - id: receiver
    system: "{system}"
    firmware: "{receiver}"
interconnects:
  - type: can_bus
    nodes: [sender, receiver]
    config:
      id: test-bus
      peripheral: fdcan1
  - type: egress
    nodes: [sender]
    config:
      uart: uart2
      url: "127.0.0.1:9"
"#,
                system = system.display(),
                sender = sender.display(),
                receiver = receiver.display(),
            ),
        )
        .unwrap();
    };
    write_environment(&sender);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: sender
      address: 0x4000a4c8
      expected_value: 1
      size: 32
      mask: 1
  - memory_value:
      node: receiver
      address: 0x4000a490
      expected_value: 0
      size: 32
      mask: 0x7f
"#,
        &[],
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap()).unwrap();
    assert_eq!(result["status"], "error");
    assert!(result["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["passed"] == true));
    assert_eq!(result["can_buses"][0]["halted_on_unsupported_fd"], false);
    assert_eq!(result["can_buses"][0]["now_ps"], 0);
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("CAN round unfinished"), "{message}");
    assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    let snapshot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/snapshot.json")).unwrap())
            .unwrap();
    assert_eq!(snapshot["status"], "error");
    let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).unwrap();
    assert!(
        junit.contains("<error") && junit.contains("CAN round unfinished"),
        "{junit}"
    );

    // The same mixed topology can still pass when the round completes. An
    // initially passing assertion must not stop it on the first slice.
    write_environment(&receiver);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: can.yaml
limits:
  max_steps: 1000
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 0
assertions:
  - memory_value:
      node: receiver
      address: 0x4000a490
      expected_value: 0
      size: 32
      mask: 0x7f
"#,
        &[],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap()).unwrap();
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "assertions_passed");
    assert!(result["steps_executed"].as_u64().unwrap() > 1);
    assert!(result["can_buses"][0]["now_ps"].as_u64().unwrap() > 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn environment_exports_world_signals_from_firmware() {
    let dir = unique_dir("world-signals");
    let env = workspace_root().join("examples/gpio-net-buses/env-signals.yaml");
    let script = format!(
        "schema_version: \"1.0\"\ninputs: {{env: \"{}\"}}\nlimits: {{max_steps: 30000}}\nassertions: []\n",
        env.display()
    );
    let output = run_environment_script(&dir, &script, &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(dir.join("artifacts/result.json")).unwrap();
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let signals = result.get("world_signals").expect("missing world_signals");
    assert_eq!(signals["truncated"], false);
    assert_eq!(signals["nodes"]["ctl"]["gpio_truncated"], false);
    assert_eq!(signals["spi"].as_array().unwrap().len(), 4);
    assert_eq!(signals["spi"][0]["bus"], "display");
    assert_eq!(signals["spi"][0]["mosi"], 0xa5);
    assert_eq!(signals["spi"][0]["miso"], 0x81);
    assert_eq!(signals["i2c"].as_array().unwrap().len(), 19);
    assert_eq!(signals["i2c"][0]["address"], 0x42);
    assert_eq!(signals["i2c"][18]["ack"], false);
    assert_eq!(signals["pwm"].as_array().unwrap().len(), 1);
    assert_eq!(signals["pwm"][0]["bus"], "pulses");
    assert!(signals["pwm"][0]["high_ps"].as_u64().unwrap() > 0);
    // Each analog link reports its latest sample, even after thousands of updates.
    assert_eq!(signals["analog"].as_array().unwrap().len(), 2);
    assert_eq!(signals["analog"][0]["mv"], 2476);
    assert!(signals["analog"][1]["samples"].as_u64().unwrap() > 1000);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn environment_observations_keep_revision_and_unknown_gpio() {
    let dir = unique_dir("world-evidence");
    write_two_node_environment(&dir);
    let script = "schema_version: \"1.0\"\ninputs:\n  env: two-node.yaml\nlimits:\n  max_steps: 20\nassertions: []\n";
    let revision = format!("sha256:{}", "a".repeat(64));
    let output = run_environment_script(
        &dir,
        script,
        &[
            "--graph-revision",
            &revision,
            "--world-gpio",
            "alpha:missing_gpio:1",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap()).unwrap();
    assert_eq!(result["graph_revision"], revision);
    assert!(result["fidelity"].is_array());
    assert_eq!(result["world_gpio"][0]["ref"], "alpha:missing_gpio:1");
    assert!(result["world_gpio"][0]["level"].is_null());
    assert!(result["world_gpio"][0]["gpio_output_mode"].is_null());
    assert!(result["world_gpio"][0]["initial"].is_null());
    assert!(result["world_gpio"][0]["error"].is_string());
    assert_eq!(
        result["world_gpio"][0]["transitions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        !run_environment_script(&dir, script, &["--graph-revision", "bad"])
            .status
            .success()
    );
    assert!(
        !run_environment_script(&dir, script, &["--world-gpio", "ghost:gpioa:1"])
            .status
            .success()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn world_gpio_rejects_duplicate_and_excess_channels() {
    let dir = unique_dir("world-gpio-limits");
    write_two_node_environment(&dir);
    let script = "schema_version: \"1.0\"\ninputs:\n  env: two-node.yaml\nlimits:\n  max_steps: 20\nassertions: []\n";
    let duplicate = run_environment_script(
        &dir,
        script,
        &[
            "--world-gpio",
            "alpha:gpioa:1",
            "--world-gpio",
            "alpha:gpioa:01",
        ],
    );
    assert!(!duplicate.status.success());
    let mut args = Vec::new();
    let specs: Vec<String> = (0..65).map(|i| format!("alpha:gpioa:{i}")).collect();
    for spec in &specs {
        args.extend(["--world-gpio", spec.as_str()]);
    }
    assert!(!run_environment_script(&dir, script, &args).status.success());
    let _ = std::fs::remove_dir_all(dir);
}

fn gpio_bridge_system(root: &Path) -> String {
    format!(
        r#"name: bridge
chip: "{}"
external_devices:
  - id: wheel
    type: dc-motor
    connection: gpio
    config:
      resistance_ohm: 1.2
      inductance_h: 0.002
      torque_constant_nm_per_a: 0.08
      back_emf_constant_v_per_rad_s: 0.08
      rotor_inertia_kg_m2: 0.00004
      viscous_friction_nm_per_rad_s: 0.00001
      supply_voltage_v: 12.0
      load_torque_nm: 0.0
      encoder_cpr: 1024
      simulation_clock_hz: 64000000
      in1_pin: PA1
      in2_pin: PA2
      pwm_pin: PA0
"#,
        root.join("configs/chips/stm32g071.yaml").display()
    )
}

#[test]
fn bad_motor_attachment_cannot_be_reported_as_an_idle_world() {
    let dir = unique_dir("invalid-world-motor");
    let root = workspace_root();
    let system = gpio_bridge_system(&root).replace("in1_pin: PA1", "in1_pin: UNKNOWN_PAD");
    std::fs::write(dir.join("invalid.yaml"), system).unwrap();
    std::fs::write(
        dir.join("world.yaml"),
        format!(
            "name: invalid-motor\nnodes:\n  - {{id: bridge, system: invalid.yaml, firmware: \"{}\"}}\n",
            root.join("examples/gpio-net-buses/firmware/signals.elf").display()
        ),
    )
    .unwrap();
    let output = run_environment_script(
        &dir,
        "schema_version: \"1.0\"\ninputs: {env: world.yaml}\nlimits: {max_steps: 30000}\nassertions: []\n",
        &[],
    );
    assert!(!output.status.success());
    let snapshot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/snapshot.json")).unwrap())
            .unwrap();
    assert_eq!(snapshot["status"], "error");
    assert!(snapshot["message"]
        .as_str()
        .unwrap()
        .contains("UNKNOWN_PAD"));
    let node = &snapshot["nodes"][0];
    assert_eq!(node["gpio_truncated"], true);
    assert_eq!(node["gpio_transitions"], serde_json::json!([]));
    assert_eq!(node["motors"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn node_snapshots_include_device_only_outputs_and_attached_motors() {
    let dir = unique_dir("world-outputs");
    let root = workspace_root();
    let pulses = root.join("examples/gpio-net-buses/firmware/signals.elf");
    let chip = root.join("configs/chips/stm32g071.yaml");
    std::fs::write(dir.join("bridge.yaml"), gpio_bridge_system(&root)).unwrap();
    // signals.c produces ten pulses on PA0, ending low. Only a local STEP/DIR
    // device sees them. Its unpowered twin runs the identical firmware.
    for (id, powered) in [("axis", true), ("off", false)] {
        std::fs::write(
            dir.join(format!("{id}.yaml")),
            format!(
                r#"name: {id}
chip: "{}"
external_devices:
  - id: shaft
    type: stepper
    connection: gpio
    config: {{step_pin: PA0, dir_pin: PA1, powered: {powered}}}
"#,
                chip.display()
            ),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("world.yaml"),
        format!(
            r#"name: device-outputs
nodes:
  - {{id: off, system: off.yaml, firmware: "{0}"}}
  - {{id: bridge, system: bridge.yaml, firmware: "{0}"}}
  - {{id: axis, system: axis.yaml, firmware: "{0}"}}
"#,
            pulses.display()
        ),
    )
    .unwrap();
    let output = run_environment_script(
        &dir,
        "schema_version: \"1.0\"\ninputs: {env: world.yaml}\nlimits: {max_steps: 30000}\nassertions: []\n",
        &["--world-gpio", "axis:gpioa:0"],
    );
    let read = |file: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.join("artifacts").join(file)).unwrap()).unwrap()
    };
    let result = read("result.json");
    assert!(output.status.success(), "{result}");
    let snapshot = read("snapshot.json");
    let nodes = snapshot["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    let probe = &result["world_gpio"][0];
    assert_eq!(probe["level"], false);
    let measured = probe["transitions"].as_array().unwrap();
    assert_eq!(measured.len(), 20);
    assert!(
        result["node_motors"]["bridge"][0]["speed_rpm"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    assert_eq!(result["node_motors"]["off"][0]["faults"][0], "unpowered");
    for node in nodes {
        let id = node["id"].as_str().unwrap();
        assert_eq!(node["motors"], result["node_motors"][id], "{id}");
        assert_eq!(node["gpio_truncated"], false, "{id}");
        let edges = node["gpio_transitions"].as_array().unwrap();
        assert!(edges
            .windows(2)
            .all(|p| p[0]["time_ns"].as_u64().unwrap() <= p[1]["time_ns"].as_u64().unwrap()));
        if id == "bridge" {
            assert!(edges
                .iter()
                .any(|e| e["port"] == "gpioa" && e["pin"] == 0 && e["high"] == true));
            continue;
        }
        let position = node["motors"][0]["position_rad"].as_f64().unwrap();
        let expected = if id == "axis" {
            std::f64::consts::PI / 10.0
        } else {
            0.0
        };
        assert!((position.abs() - expected).abs() < 1e-8, "{id} {position}");
        let pulses: Vec<_> = edges
            .iter()
            .filter(|e| e["port"] == "gpioa" && e["pin"] == 0)
            .collect();
        assert_eq!(pulses.len(), measured.len());
        for (edge, sample) in pulses.iter().zip(measured) {
            assert_eq!(edge["high"], sample["value"]);
            assert_eq!(edge["time_ns"], sample["t_ps"].as_u64().unwrap() / 1000);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn environment_exports_node_gpio_trace_and_timed_can_report() {
    let dir = unique_dir("world-gpio-can");
    let root = workspace_root();
    let system = root.join("configs/systems/stm32f103-bare.yaml");
    let sensor = root.join("examples/f103-can-dashboard/prebuilt/sensor_500k.elf");
    let engine = root.join("examples/f103-can-dashboard/prebuilt/engine.elf");
    let environment = format!(
        r#"schema_version: "1.0"
name: evidence
nodes:
  - id: alpha
    system: "{}"
    firmware: "{}"
  - id: beta
    system: "{}"
    firmware: "{}"
interconnects:
  - type: can_bus
    nodes: [alpha, beta]
    config:
      peripheral: bxcan1
      bitrate: 500000
"#,
        system.display(),
        sensor.display(),
        system.display(),
        engine.display()
    );
    std::fs::write(dir.join("can.yaml"), environment).unwrap();
    let script = "schema_version: \"1.0\"\ninputs:\n  env: can.yaml\nlimits:\n  max_steps: 20000\nassertions: []\n";
    let output = run_environment_script(
        &dir,
        script,
        &[
            "--world-gpio",
            "alpha:gpioc:13",
            "--world-gpio",
            "beta:gpioc:13",
            "--world-gpio",
            "alpha:gpioa:9",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("artifacts/result.json")).unwrap()).unwrap();
    let uart_pin = &result["world_gpio"][2];
    assert_eq!(uart_pin["ref"], "alpha:gpioa:9");
    assert_eq!(uart_pin["gpio_output_mode"], false);
    assert!(uart_pin.get("output_enabled").is_none());
    let bus = &result["can_buses"][0];
    assert_eq!(bus["timed"], true);
    assert_eq!(bus["bitrate"], 500000);
    assert_eq!(bus["frames_dropped"], 0);
    assert!(bus["frames"]
        .as_array()
        .unwrap()
        .iter()
        .any(|frame| frame["from"] == "beta"
            && frame["id"] == 0x100
            && frame["result"] == "ok"
            && frame["t_ps"]
                .as_u64()
                .zip(frame["end_ps"].as_u64())
                .is_some_and(|(start, end)| end > start)));
    for (index, node) in ["alpha", "beta"].iter().enumerate() {
        let pin = &result["world_gpio"][index];
        assert_eq!(pin["ref"], format!("{node}:gpioc:13"));
        assert!(pin["error"].is_null(), "{pin}");
        let transitions = pin["transitions"].as_array().unwrap();
        if *node == "alpha" {
            assert!(!transitions.is_empty(), "{pin}");
        } else {
            assert!(transitions.is_empty(), "{pin}");
        }
        assert!(transitions.iter().all(|edge| {
            let cycle = edge["cycle"].as_u64().unwrap();
            edge["t_ps"].as_u64() == Some(((cycle as u128 * 1_000_000_000_000) / 72_000_000) as u64)
        }));
        assert_eq!(pin["capture_dropped"], 0);
        assert_eq!(pin["observer_dropped"], 0);
        assert_eq!(pin["transitions_dropped"], 0);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[derive(Debug)]
struct CapturedApiRequest {
    path: String,
    body: serde_json::Value,
}

struct MeteringApiServer {
    base: String,
    shutdown_tx: mpsc::Sender<()>,
    request_started_rx: mpsc::Receiver<()>,
    handle: Option<thread::JoinHandle<Vec<CapturedApiRequest>>>,
}

impl MeteringApiServer {
    fn base_url(&self) -> &str {
        &self.base
    }

    fn wait_until_request_started(&self) {
        self.request_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("wait for local metering API request to start");
    }

    fn shutdown_and_join(&mut self) -> Option<thread::Result<Vec<CapturedApiRequest>>> {
        let _ = self.shutdown_tx.send(());
        self.handle.take().map(|handle| handle.join())
    }

    fn stop_and_join(mut self) -> Vec<CapturedApiRequest> {
        self.shutdown_and_join()
            .expect("local metering API thread handle")
            .expect("local metering API thread")
    }
}

impl Drop for MeteringApiServer {
    fn drop(&mut self) {
        // On an assertion panic, wait for the helper to release its listener
        // and any bounded in-flight read before unwinding the test.
        let _ = self.shutdown_and_join();
    }
}

/// Starts a tiny, deliberately strict API double. It must see key validation
/// before the run record, validates only the known test key, and stays alive
/// until the caller signals that its client process has completed.
fn start_metering_api_server() -> MeteringApiServer {
    const TEST_KEY: &str = "environment-metering-test-key";

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind local metering API");
    listener
        .set_nonblocking(true)
        .expect("make local metering API nonblocking");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("local API address")
    );
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (request_started_tx, request_started_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        ready_tx
            .send(())
            .expect("signal local metering API thread started");
        let mut requests = Vec::new();

        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Accepted sockets inherit the listener's nonblocking
                    // mode on this platform. The listener needs polling, but
                    // a complete HTTP request needs blocking reads bounded by
                    // `read_api_request`'s timeout.
                    stream
                        .set_nonblocking(false)
                        .expect("make accepted local API stream blocking");
                    request_started_tx
                        .send(())
                        .expect("signal local metering API request start");
                    let request = read_api_request(&mut stream);
                    let is_valid_key =
                        request.path == "/v1/keys/validate" && request.body["api_key"] == TEST_KEY;
                    let response = if request.path == "/v1/keys/validate" && is_valid_key {
                        r#"{"valid":true,"workspace_id":"test-workspace","plan":"pro","cycles_quota":1000,"cycles_used_mtd":0}"#
                    } else if request.path == "/v1/keys/validate" {
                        r#"{"valid":false}"#
                    } else {
                        r#"{}"#
                    };
                    write_api_response(&mut stream, response);
                    requests.push(request);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    match shutdown_rx.recv_timeout(Duration::from_millis(10)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                Err(error) => panic!("accept local metering API request: {error}"),
            }
        }

        requests
    });

    ready_rx
        .recv()
        .expect("wait for local metering API thread to start");

    MeteringApiServer {
        base,
        shutdown_tx,
        request_started_rx,
        handle: Some(handle),
    }
}

fn read_api_request(stream: &mut TcpStream) -> CapturedApiRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set local API read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone local API stream"));
    let mut request_line = String::new();
    reader
        .read_line(&mut request_line)
        .expect("read local API request line");
    let path = request_line
        .split_whitespace()
        .nth(1)
        .expect("local API request path")
        .to_string();

    let mut content_length = 0_usize;
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("read local API request header");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().expect("parse request content length");
            }
        }
    }

    let mut body = vec![0_u8; content_length];
    reader
        .read_exact(&mut body)
        .expect("read local API request body");
    CapturedApiRequest {
        path,
        body: serde_json::from_slice(&body).expect("parse local API request JSON"),
    }
}

fn write_api_response(stream: &mut TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream
        .write_all(response.as_bytes())
        .expect("write local API response");
    stream.flush().expect("flush local API response");
}

#[test]
fn metering_api_server_waits_for_the_client_instead_of_an_elapsed_deadline() {
    const TEST_KEY: &str = "environment-metering-test-key";

    let server = start_metering_api_server();
    let api_base = server.base_url().to_owned();
    // A busy test machine can schedule the child after the old two-second
    // listener deadline. The server must remain available until this test has
    // completed its client work, rather than treating elapsed time as a
    // completion signal.
    thread::sleep(Duration::from_millis(2_500));

    let address = api_base
        .strip_prefix("http://")
        .expect("local metering API base URL");
    let body = format!(r#"{{"api_key":"{TEST_KEY}"}}"#);
    let request = format!(
        "POST /v1/keys/validate HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut client =
        TcpStream::connect(address).expect("metering API must still accept a delayed test client");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set delayed client response timeout");
    client
        .write_all(request.as_bytes())
        .expect("send delayed metering API request");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read delayed metering API response");
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    let requests = server.stop_and_join();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/keys/validate");
    assert_eq!(requests[0].body["api_key"], TEST_KEY);
}

#[test]
fn metering_api_server_drop_waits_for_an_inflight_request() {
    const TEST_KEY: &str = "environment-metering-test-key";

    let server = start_metering_api_server();
    let address = server
        .base_url()
        .strip_prefix("http://")
        .expect("local metering API base URL")
        .to_owned();
    let body = format!(r#"{{"api_key":"{TEST_KEY}"}}"#);
    let initial_request = format!(
        "POST /v1/keys/validate HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    let mut client = TcpStream::connect(&address).expect("connect delayed local API client");
    client
        .write_all(initial_request.as_bytes())
        .expect("send incomplete local API request");
    server.wait_until_request_started();

    let (finisher_ready_tx, finisher_ready_rx) = mpsc::sync_channel(0);
    let finisher = thread::spawn(move || {
        finisher_ready_tx
            .send(())
            .expect("signal delayed client readiness");
        thread::sleep(Duration::from_millis(250));
        client
            .write_all(format!("\r\n{body}").as_bytes())
            .expect("finish delayed local API request");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set delayed client response timeout");
        let mut response = String::new();
        client
            .read_to_string(&mut response)
            .expect("read delayed local API response");
        assert!(response.starts_with("HTTP/1.1 200 OK"));
    });
    finisher_ready_rx
        .recv()
        .expect("wait for delayed client readiness");

    let started = Instant::now();
    drop(server);
    let elapsed = started.elapsed();
    finisher.join().expect("delayed client thread");
    assert!(
        elapsed >= Duration::from_millis(150),
        "dropping the helper must join the in-flight request thread; elapsed={elapsed:?}"
    );
}

#[test]
fn environment_runner_writes_sorted_real_world_artifacts() {
    let dir = unique_dir("artifacts");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 100
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
      size: 8
      mask: 0xff
  - memory_value:
      node: beta
      address: 0x20000000
      expected_value: 0
      size: 16
      mask: 0xffff
"#,
        &[],
    );

    assert!(
        output.status.success(),
        "environment run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["result_schema_version"], "1.0-environment");
    assert_eq!(result["run_type"], "environment");
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "max_steps");
    assert_eq!(result["steps_executed"], 100);
    assert_eq!(result["instructions"], 200);
    assert!(result["config"].get("firmware").is_none());
    assert!(result["config"]["environment"]
        .as_str()
        .expect("environment provenance")
        .ends_with("two-node.yaml"));
    let nodes = result["config"]["nodes"]
        .as_array()
        .expect("per-node provenance");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["id"], "alpha");
    assert_eq!(nodes[1]["id"], "beta");
    assert!(nodes
        .iter()
        .all(|node| node["firmware_hash"].as_str().is_some()));
    assert!(nodes
        .iter()
        .all(|node| node["system_hash"].as_str().is_some()));
    assert_sha256(&result["config"]["world_firmware_hash"]);

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "environment");
    let snapshot_nodes = snapshot["nodes"].as_array().expect("environment nodes");
    assert_eq!(snapshot_nodes[0]["id"], "alpha");
    assert_eq!(snapshot_nodes[1]["id"], "beta");
    // Both CPUs have clocks but their system exposes only a UART. An empty
    // GPIO history on such a machine cannot certify inactivity.
    for node in snapshot_nodes {
        assert_eq!(node["gpio_truncated"], true);
        assert_eq!(node["gpio_transitions"], serde_json::json!([]));
        assert_eq!(node["motors"], serde_json::json!([]));
    }
    assert!(snapshot_nodes[0]["state"]["cpu"].is_object());
    assert_eq!(snapshot_nodes[0]["cycles"], result["cycles"]);
    assert_eq!(snapshot_nodes[1]["cycles"], result["cycles"]);
    assert!(snapshot_nodes
        .iter()
        .all(|node| node["cycles"].as_u64().is_some_and(|cycles| cycles > 0)));

    let uart = std::fs::read_to_string(output_dir.join("uart.log")).expect("read uart.log");
    assert!(uart.starts_with("[node:alpha]\n"));
    let beta = uart.find("[node:beta]\n").expect("beta UART section");
    assert!(
        beta > 0,
        "UART sections must be sorted by node id: {uart:?}"
    );
    assert_eq!(uart.matches("[node:").count(), 2);
    assert!(uart.contains("OK\n"));

    let junit = std::fs::read_to_string(output_dir.join("junit.xml")).expect("read junit.xml");
    assert!(junit.contains("name=\"run\""));
    assert!(junit.contains("name=\"assertion 1:"));
    assert!(junit.contains("name=\"assertion 2:"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_stops_when_world_assertions_pass_durably() {
    let dir = unique_dir("assertions-passed");
    write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 100
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 2
  stop_when_assertions_pass_min_steps: 4
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert!(
        output.status.success(),
        "early-completion world failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "assertions_passed");
    assert_eq!(result["steps_executed"], 6);
    assert!(result["steps_executed"].as_u64().unwrap() < 100);
    assert_eq!(result["assertions"][0]["passed"], true);
    assert_eq!(result["limits"]["stop_when_assertions_pass"], true);
    assert_eq!(
        result["limits"]["stop_when_assertions_pass_settle_steps"],
        2
    );
    assert_eq!(result["limits"]["stop_when_assertions_pass_min_steps"], 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_can_complete_on_the_final_allowed_world_round() {
    let dir = unique_dir("assertions-passed-final-round");
    write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 0
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert!(
        output.status.success(),
        "final-round completion failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "assertions_passed");
    assert_eq!(result["steps_executed"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_records_aggregate_world_metering_after_key_validation() {
    const TEST_KEY: &str = "environment-metering-test-key";

    let dir = unique_dir("api-metering");
    write_two_node_environment(&dir);
    let server = start_metering_api_server();
    let api_base = server.base_url().to_owned();
    let output = run_environment_script_with_env(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 10
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
        &[
            ("LABWIRED_API_KEY", TEST_KEY),
            ("LABWIRED_API_BASE", &api_base),
        ],
    );
    assert!(
        output.status.success(),
        "environment run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    let requests = server.stop_and_join();
    assert_eq!(
        requests.len(),
        2,
        "expected key validation followed by a run meter record, got {requests:?}"
    );
    assert_eq!(requests[0].path, "/v1/keys/validate");
    assert_eq!(requests[0].body["api_key"], TEST_KEY);
    assert_eq!(requests[1].path, "/v1/runs");
    assert_eq!(
        requests[1].body["firmware_hash"], result["config"]["world_firmware_hash"],
        "metering must use the aggregate world firmware hash"
    );
    assert_eq!(requests[1].body["cycles"], result["cycles"]);
    assert_eq!(requests[1].body["exit_status"], 0);
    assert_eq!(requests[1].body["api_key"], TEST_KEY);
    assert!(requests[1].body["duration_ms"].as_u64().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_unknown_assertion_node_is_a_config_error_with_environment_artifacts() {
    let dir = unique_dir("unknown-node");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: missing
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert!(result.get("world_signals").is_none());
    assert_eq!(result["status"], "error");
    assert_eq!(result["stop_reason"], "config_error");
    assert!(result["message"]
        .as_str()
        .expect("config error message")
        .contains("nonexistent node 'missing'"));
    assert!(result["config"].get("firmware").is_none());
    assert_eq!(result["config"]["nodes"][0]["id"], "alpha");
    assert_eq!(result["config"]["nodes"][1]["id"], "beta");

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "environment");
    assert_eq!(snapshot["status"], "error");
    assert_eq!(snapshot["nodes"][0]["id"], "alpha");
    assert_eq!(snapshot["nodes"][1]["id"], "beta");
    assert_eq!(snapshot["nodes"][0]["cycles"], 0);
    assert_eq!(snapshot["nodes"][1]["cycles"], 0);

    let uart = std::fs::read_to_string(output_dir.join("uart.log")).expect("read uart.log");
    assert_eq!(uart, "[node:alpha]\n[node:beta]\n");
    let junit = std::fs::read_to_string(output_dir.join("junit.xml")).expect("read junit.xml");
    assert!(junit.contains("name=\"run\""));
    assert!(junit.contains("config error"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_parser_config_error_keeps_environment_provenance() {
    let dir = unique_dir("parser-config-error");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
  no_progress_steps: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["stop_reason"], "config_error");
    assert!(result["config"].get("firmware").is_none());
    assert!(result["config"]["environment"]
        .as_str()
        .expect("environment provenance")
        .ends_with("two-node.yaml"));
    assert_eq!(result["config"]["nodes"][0]["id"], "alpha");
    assert_eq!(result["config"]["nodes"][1]["id"], "beta");

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "environment");
    assert_eq!(
        std::fs::read_to_string(output_dir.join("uart.log")).expect("read uart.log"),
        "[node:alpha]\n[node:beta]\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_unusable_explicit_env_values_keep_environment_artifacts() {
    let mut empty_world_hashes = Vec::new();

    for (label, env_value) in [("null", "null"), ("number", "42")] {
        let dir = unique_dir(&format!("invalid-env-{label}"));
        let output = run_environment_script(
            &dir,
            &format!(
                r#"schema_version: "1.0"
inputs:
  env: {env_value}
limits:
  max_steps: 1
assertions: []
"#
            ),
            &[],
        );

        assert_eq!(
            output.status.code(),
            Some(2),
            "{label} env value: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output_dir = dir.join("artifacts");
        let result: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
        )
        .expect("parse result.json");
        assert_eq!(result["stop_reason"], "config_error");
        assert!(result["config"].get("firmware").is_none());
        assert!(result["config"]["environment"]
            .as_str()
            .expect("placeholder environment provenance")
            .ends_with("__labwired_invalid_inputs_env__.yaml"));
        assert!(result["config"]["nodes"]
            .as_array()
            .expect("environment nodes")
            .is_empty());
        assert_sha256(&result["config"]["world_firmware_hash"]);
        empty_world_hashes.push(
            result["config"]["world_firmware_hash"]
                .as_str()
                .expect("world firmware hash")
                .to_owned(),
        );

        let snapshot: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
        )
        .expect("parse snapshot.json");
        assert_eq!(snapshot["type"], "environment");
        assert_eq!(snapshot["status"], "error");
        assert!(snapshot["nodes"]
            .as_array()
            .expect("snapshot nodes")
            .is_empty());
        assert_eq!(
            std::fs::read_to_string(output_dir.join("uart.log")).expect("read uart.log"),
            ""
        );
        let junit = std::fs::read_to_string(output_dir.join("junit.xml")).expect("read junit.xml");
        assert!(junit.contains("config error"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    assert_eq!(
        empty_world_hashes[0], empty_world_hashes[1],
        "an empty environment world has deterministic provenance"
    );
}

#[test]
fn environment_runner_world_firmware_hash_is_order_independent() {
    let first_dir = unique_dir("world-firmware-hash-first");
    let second_dir = unique_dir("world-firmware-hash-second");
    let (_, first_firmware, _) =
        write_two_node_environment_in_order(&first_dir, &["beta", "alpha"]);
    let (_, second_firmware, _) =
        write_two_node_environment_in_order(&second_dir, &["alpha", "beta"]);
    for (dir, source) in [(&first_dir, first_firmware), (&second_dir, second_firmware)] {
        let copied = dir.join("firmware.elf");
        std::fs::copy(&source, &copied).expect("copy firmware into temporary world");
        let manifest = dir.join("two-node.yaml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let moved = text.replace(&source.display().to_string(), &copied.display().to_string());
        assert_ne!(moved, text, "manifest must point at the copied firmware");
        std::fs::write(&manifest, moved).unwrap();
    }
    let script = r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#;

    let first_output = run_environment_script(&first_dir, script, &[]);
    let second_output = run_environment_script(&second_dir, script, &[]);
    assert!(
        first_output.status.success(),
        "first world run failed: {}",
        String::from_utf8_lossy(&first_output.stderr)
    );
    assert!(
        second_output.status.success(),
        "second world run failed: {}",
        String::from_utf8_lossy(&second_output.stderr)
    );

    let first: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(first_dir.join("artifacts/result.json"))
            .expect("read first result.json"),
    )
    .expect("parse first result.json");
    let second: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(second_dir.join("artifacts/result.json"))
            .expect("read second result.json"),
    )
    .expect("parse second result.json");
    assert_sha256(&first["config"]["world_firmware_hash"]);
    assert_sha256(&second["config"]["world_firmware_hash"]);
    assert_eq!(
        first["config"]["world_firmware_hash"], second["config"]["world_firmware_hash"],
        "manifest order and temporary firmware paths must not change the world firmware identity"
    );

    let _ = std::fs::remove_dir_all(&first_dir);
    let _ = std::fs::remove_dir_all(&second_dir);
}

#[test]
fn environment_runner_rejects_single_machine_firmware_and_system_overrides() {
    let dir = unique_dir("overrides");
    let (_environment, firmware, system) = write_two_node_environment(&dir);
    let firmware_text = firmware.display().to_string();
    let system_text = system.display().to_string();
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &["--firmware", &firmware_text, "--system", &system_text],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["stop_reason"], "config_error");
    let message = result["message"].as_str().expect("config error message");
    assert!(message.contains("--firmware"));
    assert!(message.contains("--system"));
    assert!(message.contains("topology comes exclusively from inputs.env"));
    assert!(result["config"].get("firmware").is_none());
    assert_eq!(result["config"]["nodes"].as_array().unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_memory_assertions_keep_single_node_u32_mask_semantics() {
    let dir = unique_dir("memory-mask-semantics");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0x100
      size: 8
"#,
        &[],
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "an 8-bit zero must not equal an unmasked u32 expected value: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["assertions"][0]["passed"], false);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_reports_the_value_a_memory_assertion_read() {
    // A world prints no "expected/got" line: result.json carries what each
    // node's memory held, as `evidence.observed`, pass or fail.
    let dir = unique_dir("memory-evidence");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 100
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
      size: 8
      mask: 0xff
  - memory_value:
      node: beta
      address: 0x20000000
      expected_value: 0x5a
      size: 8
      mask: 0xff
  - memory_value:
      node: beta
      address: 0xfffffff0
      expected_value: 0
      size: 32
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts").join("result.json"))
            .expect("read result.json"),
    )
    .expect("parse result.json");
    let assertions = result["assertions"].as_array().expect("assertions");
    assert_eq!(assertions[0]["passed"], true);
    assert_eq!(assertions[0]["evidence"]["type"], "memory_value");
    assert_eq!(assertions[0]["evidence"]["observed"], 0);
    assert_eq!(assertions[1]["passed"], false);
    assert_eq!(assertions[1]["evidence"]["observed"], 0);
    assert_eq!(assertions[2]["passed"], false);
    assert!(assertions[2]["evidence"]["observed"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_rejects_explicit_default_trace_max() {
    let dir = unique_dir("explicit-trace-max");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &["--trace-max", "100000"],
    );

    assert_eq!(output.status.code(), Some(2));
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["stop_reason"], "config_error");
    assert!(result["message"]
        .as_str()
        .expect("config error message")
        .contains("--trace/--vcd/--trace-max"));
    assert!(result["config"].get("firmware").is_none());
    assert_eq!(result["config"]["nodes"].as_array().unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_environment_script_with_recognizable_env_keeps_environment_artifacts() {
    let dir = unique_dir("malformed-environment-script");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: [1
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["stop_reason"], "config_error");
    assert!(result["config"].get("firmware").is_none());
    assert!(result["config"]["environment"]
        .as_str()
        .expect("environment provenance")
        .ends_with("two-node.yaml"));
    assert_eq!(result["config"]["nodes"][0]["id"], "alpha");
    assert_eq!(result["config"]["nodes"][1]["id"], "beta");

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "environment");
    assert_eq!(
        std::fs::read_to_string(output_dir.join("uart.log")).expect("read uart.log"),
        "[node:alpha]\n[node:beta]\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_inline_environment_script_keeps_environment_artifacts() {
    let dir = unique_dir("malformed-inline-environment-script");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs: { env: "two-node.yaml" }
limits:
  max_steps: [1
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["run_type"], "environment");
    assert_eq!(result["stop_reason"], "config_error");
    assert!(result["config"].get("firmware").is_none());
    assert!(result["config"]["environment"]
        .as_str()
        .expect("environment provenance")
        .ends_with("two-node.yaml"));

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "environment");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_script_without_a_direct_inputs_env_keeps_legacy_artifacts() {
    let dir = unique_dir("ambiguous-malformed-script");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"notes: |
  inputs:
    env: "two-node.yaml"
limits:
  max_steps: [1
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let output_dir = dir.join("artifacts");
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert!(
        result["config"].get("firmware").is_some(),
        "a scalar mentioning inputs.env must not be reclassified as an environment run"
    );

    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("parse snapshot.json");
    assert_eq!(snapshot["type"], "config_error");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_reports_world_cycle_and_total_uart_limits_truthfully() {
    let cycle_dir = unique_dir("max-cycles");
    let (_environment, _firmware, _system) = write_two_node_environment(&cycle_dir);
    let cycle_output = run_environment_script(
        &cycle_dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 100
  max_cycles: 2
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );
    assert!(
        cycle_output.status.success(),
        "cycle-limited world failed: {}",
        String::from_utf8_lossy(&cycle_output.stderr)
    );
    let cycle_result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(cycle_dir.join("artifacts/result.json"))
            .expect("read cycle result"),
    )
    .expect("parse cycle result");
    assert_eq!(cycle_result["stop_reason"], "max_cycles");
    assert_eq!(
        cycle_result["stop_reason_details"]["triggered_limit"]["name"],
        "max_cycles"
    );
    assert_eq!(
        cycle_result["stop_reason_details"]["triggered_limit"]["value"],
        2
    );
    assert!(cycle_result["cycles"].as_u64().unwrap() >= 2);
    assert_eq!(cycle_result["instructions"], 4);

    let uart_dir = unique_dir("max-uart");
    let (_environment, _firmware, _system) = write_two_node_environment(&uart_dir);
    let uart_output = run_environment_script(
        &uart_dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1000
  max_uart_bytes: 1
assertions:
  - memory_value:
      node: beta
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );
    assert_eq!(
        uart_output.status.code(),
        Some(1),
        "a max_uart_bytes safety stop must fail even when memory assertions pass: {}",
        String::from_utf8_lossy(&uart_output.stderr)
    );
    let uart_result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(uart_dir.join("artifacts/result.json")).expect("read UART result"),
    )
    .expect("parse UART result");
    assert_eq!(uart_result["status"], "fail");
    assert_eq!(uart_result["stop_reason"], "max_uart_bytes");
    assert_eq!(
        uart_result["stop_reason_details"]["triggered_limit"]["name"],
        "max_uart_bytes"
    );
    assert_eq!(
        uart_result["stop_reason_details"]["triggered_limit"]["value"],
        1
    );
    assert!(
        uart_result["stop_reason_details"]["observed"]["value"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert!(uart_result["instructions"].as_u64().unwrap() >= 2);
    let junit =
        std::fs::read_to_string(uart_dir.join("artifacts/junit.xml")).expect("read UART junit");
    assert!(junit.contains("failures=\"1\""));
    assert!(junit.contains("errors=\"0\""));

    let _ = std::fs::remove_dir_all(&cycle_dir);
    let _ = std::fs::remove_dir_all(&uart_dir);
}

#[test]
fn environment_runner_enforces_uart_safety_limit_on_the_final_world_round() {
    let dir = unique_dir("max-uart-final-round");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 21
  max_uart_bytes: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "the UART safety limit must fail even when it is crossed on the final allowed world round: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["stop_reason"], "max_uart_bytes");
    assert_eq!(result["steps_executed"], 21);
    assert!(
        result["stop_reason_details"]["observed"]["value"]
            .as_u64()
            .is_some_and(|bytes| bytes >= 1),
        "the result must report the bytes that crossed the safety limit: {result}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_enforces_cycle_limit_on_the_final_world_round() {
    let dir = unique_dir("max-cycles-final-round");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 1
  max_cycles: 1
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 0
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert!(
        output.status.success(),
        "a cycle-limited world must preserve its normal passing status: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "max_cycles");
    assert_eq!(result["steps_executed"], 1);
    assert_eq!(result["cycles"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_wall_time_safety_stop_fails_even_when_assertions_pass() {
    let dir = unique_dir("wall-time-safety-stop");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 100
  wall_time_ms: 0
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 0
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["stop_reason"], "wall_time");
    assert_eq!(result["assertions"][0]["passed"], true);
    let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).expect("read junit");
    assert!(junit.contains("failures=\"1\""));
    assert!(junit.contains("errors=\"0\""));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_prioritizes_failed_assertions_over_runtime_errors() {
    let dir = unique_dir("assertion-before-runtime-error");
    write_fidelity_and_halt_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "tiny-two-node.yaml"
limits:
  max_steps: 100
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 1
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["stop_reason"], "halt");
    assert_eq!(result["assertions"][0]["passed"], false);
    let junit = std::fs::read_to_string(dir.join("artifacts/junit.xml")).expect("read junit");
    assert!(junit.contains("failures=\"1\""));
    assert!(junit.contains("errors=\"0\""));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_surfaces_fidelity_gaps_from_world_execution() {
    let dir = unique_dir("fidelity");
    write_fidelity_and_halt_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "tiny-two-node.yaml"
limits:
  max_steps: 100
  stop_when_assertions_pass: true
  stop_when_assertions_pass_settle_steps: 50
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(3));
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    let fidelity = result["fidelity"]
        .as_array()
        .expect("environment result must surface fidelity gaps");
    let mmio = fidelity
        .iter()
        .find(|gap| gap["kind"] == "unmapped_mmio")
        .expect("tiny world must report its unmapped UART MMIO access");
    assert!(mmio["address"]
        .as_str()
        .is_some_and(|address| address.starts_with("0x")));
    assert_eq!(mmio["detail"], "write");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Write a two-node world where one node's firmware is NOT an ELF.
///
/// A flash image is exactly how an Arduino ESP32 sketch reaches a world node:
/// core classifies firmware by magic bytes, so the file itself selects the
/// mask-ROM boot path. The bytes here need not be a valid image — the budget
/// check runs before the world is built, which is precisely what these tests
/// isolate.
fn write_flash_image_environment(dir: &Path) -> PathBuf {
    let root = workspace_root();
    let elf = std::fs::canonicalize(root.join("tests/fixtures/uart-ok-thumbv7m.elf"))
        .expect("fixture firmware");
    let system = std::fs::canonicalize(root.join("configs/systems/ci-fixture-uart1.yaml"))
        .expect("fixture system manifest");
    let flash = dir.join("app.bin");
    std::fs::write(&flash, b"\xe9\x00\x00\x00not an elf").expect("write flash image");

    let environment = dir.join("flash-world.yaml");
    std::fs::write(
        &environment,
        format!(
            r#"schema_version: "1.0"
name: flash-world
nodes:
  - id: alpha
    system: "{system}"
    firmware: "{elf}"
  - id: beta
    system: "{system}"
    firmware: "{flash}"
"#,
            system = system.display(),
            elf = elf.display(),
            flash = flash.display(),
        ),
    )
    .expect("write environment manifest");
    environment
}

fn budget_error_message(dir: &Path) -> String {
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts").join("result.json"))
            .expect("read result.json"),
    )
    .expect("parse result.json");
    result["message"].as_str().unwrap_or_default().to_string()
}

#[test]
fn all_elf_world_keeps_the_fast_boot_step_ceiling() {
    let dir = unique_dir("budget-elf");
    write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 60000000
assertions: []
"#,
        &[],
    );
    assert!(
        !output.status.success(),
        "60M steps must exceed the fast-boot ceiling"
    );
    let message = budget_error_message(&dir);
    assert!(
        message.contains("between 1 and 50000000"),
        "expected the fast-boot ceiling, got: {message}"
    );
}

#[test]
fn a_flash_image_node_gets_the_rom_boot_step_ceiling() {
    // The whole point of the exception: a node that replays the genuine mask ROM
    // spends ~150M steps there before its app runs one instruction, so a flat
    // 50M ceiling would stop every ESP32 world mid-boot and report it as a step
    // limit rather than as the misconfiguration it is not.
    let dir = unique_dir("budget-flash");
    write_flash_image_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "flash-world.yaml"
limits:
  max_steps: 60000000
assertions: []
"#,
        &[],
    );
    // This world still fails — the fixture chip is Cortex-M and cannot boot a
    // flash image — but it must fail on THAT, never on the step budget.
    let message = budget_error_message(&dir);
    assert!(
        !message.contains("max_steps must be between"),
        "a flash-image world was refused on its step budget: {message}"
    );
    assert!(
        !output.status.success(),
        "the fixture world cannot actually boot; it must not report success"
    );
}

#[test]
fn the_rom_boot_ceiling_is_still_a_ceiling() {
    let dir = unique_dir("budget-flash-over");
    write_flash_image_environment(&dir);
    run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "flash-world.yaml"
limits:
  max_steps: 600000000
assertions: []
"#,
        &[],
    );
    let message = budget_error_message(&dir);
    assert!(
        message.contains("between 1 and 500000000"),
        "expected the rom-boot ceiling to still bound the run, got: {message}"
    );
}

/// A world could assert only on memory. Both gates that enforced that said so
/// loudly, so nothing was silently wrong — but `uart_regex` is the repo's
/// primary assertion contract and a multi-MCU world could not use it at all,
/// even though every node's TX is already captured into a sink.
///
/// Covers both directions in one run, because a test that only shows a UART
/// assertion passing cannot tell "evaluated correctly" from "returns true".
#[test]
fn environment_runner_evaluates_uart_assertions_against_every_node() {
    let dir = unique_dir("uart-assertions");
    write_two_node_environment(&dir);

    // The fixture firmware prints "OK" on both nodes.
    let matching = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 200000
assertions:
  - uart_contains: "OK"
  - uart_regex: "O+K"
"#,
        &[],
    );
    assert!(
        output_is_pass(&matching),
        "a UART assertion the world satisfies must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&matching.stdout),
        String::from_utf8_lossy(&matching.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "pass");
    assert_eq!(result["assertions"][0]["passed"], true);
    assert_eq!(result["assertions"][1]["passed"], true);

    // The negative control. Exit 2 here would mean the script was refused
    // rather than evaluated, which is the state this test exists to move off.
    let absent = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 200000
assertions:
  - uart_contains: "NOTHING PRINTS THIS"
"#,
        &[],
    );
    assert_eq!(
        absent.status.code(),
        Some(1),
        "an unsatisfied UART assertion must FAIL the world, not error or pass: stdout={} stderr={}",
        String::from_utf8_lossy(&absent.stdout),
        String::from_utf8_lossy(&absent.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["assertions"][0]["passed"], false);

    let _ = std::fs::remove_dir_all(&dir);
}

fn output_is_pass(output: &std::process::Output) -> bool {
    output.status.success()
}

/// `labwired test` on an environment steps its nodes through the world, which
/// runs no co-simulation session. A node system that declares `cosim_models`
/// is a config error rather than a run whose models silently never step.
#[test]
fn environment_runner_refuses_a_node_that_declares_cosim_models() {
    let dir = unique_dir("cosim-node");
    let root = workspace_root();
    let firmware = std::fs::canonicalize(root.join("tests/fixtures/uart-ok-thumbv7m.elf"))
        .expect("fixture firmware");
    let chip = std::fs::canonicalize(root.join("configs/chips/ci-fixture-cortex-m3-uart1.yaml"))
        .expect("fixture chip descriptor");
    std::fs::write(
        dir.join("plant-node.yaml"),
        format!(
            r#"name: "plant-node"
chip: "{}"
external_devices: []
cosim_models:
  - id: plant
    adapter: mock
    step_ns: 100000
    inputs: {{}}
    outputs: {{ v: plant.v }}
    config:
      outputs: {{ v: 1.0 }}
"#,
            chip.display()
        ),
    )
    .expect("write node system manifest");
    std::fs::write(
        dir.join("world.yaml"),
        format!(
            r#"schema_version: "1.0"
name: cosim-world
nodes:
  - id: plant
    system: "plant-node.yaml"
    firmware: "{}"
"#,
            firmware.display()
        ),
    )
    .expect("write environment manifest");

    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "world.yaml"
limits:
  max_steps: 1
assertions:
  - memory_value:
      node: plant
      address: 0x20000000
      expected_value: 0
"#,
        &[],
    );

    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts/result.json")).expect("read result.json"),
    )
    .expect("parse result.json");
    assert_eq!(result["stop_reason"], "config_error");
    let message = result["message"].as_str().expect("config error message");
    assert!(
        message.contains(
            "node-level co-simulation models are not supported in worlds; node 'plant' declares 1"
        ),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn read_result(dir: &Path) -> serde_json::Value {
    serde_json::from_str(
        &std::fs::read_to_string(dir.join("artifacts").join("result.json"))
            .expect("read result.json"),
    )
    .expect("parse result.json")
}

#[test]
fn environment_runner_admits_a_wall_bounded_step_budget_above_the_default_ceiling() {
    // 60M rounds is above the 50M default ceiling; a wall-clock cap admits it,
    // as it does for a single-machine script. The 1 ms cap ends the run.
    let dir = unique_dir("wall-bounded-budget");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 60000000
  wall_time_ms: 1
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
      size: 8
      mask: 0xff
"#,
        &[],
    );

    let result = read_result(&dir);
    assert_eq!(
        result["stop_reason"],
        "wall_time",
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn environment_runner_refuses_an_unbounded_step_budget_above_the_default_ceiling() {
    let dir = unique_dir("unbounded-budget");
    let (_environment, _firmware, _system) = write_two_node_environment(&dir);
    let output = run_environment_script(
        &dir,
        r#"schema_version: "1.0"
inputs:
  env: "two-node.yaml"
limits:
  max_steps: 60000000
assertions:
  - memory_value:
      node: alpha
      address: 0x20000000
      expected_value: 0
      size: 8
      mask: 0xff
"#,
        &[],
    );

    assert_eq!(output.status.code(), Some(2));
    let result = read_result(&dir);
    assert_eq!(result["stop_reason"], "config_error");
    let message = result["message"].as_str().expect("config error message");
    assert!(
        message.contains("environment max_steps must be between 1 and 50000000 (got 60000000)")
            && message.contains("limits.wall_time_ms may use up to 20000000000"),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
