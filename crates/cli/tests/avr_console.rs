// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Exercise both the CPU and bus sinks through the actual CLI.

use std::{fs, path::Path, process::Command};

fn capture(chip: &str, firmware: &str, tap: Option<&str>) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = labwired_cli::test_support::unique_temp_dir("labwired-avr-console");
    fs::create_dir_all(&dir).unwrap();
    let chip = root.join(format!("configs/chips/{chip}.yaml"));
    let firmware = root.join(format!("tests/fixtures/avr/{firmware}.elf"));
    let console = tap.map_or_else(String::new, |name| format!("debug_uart: {name}\n"));
    fs::write(
        dir.join("system.yaml"),
        format!(
            "name: avr-console\nchip: '{}'\ncpu_hz: 16000000\n{console}",
            chip.display()
        ),
    )
    .unwrap();
    let script = dir.join("script.yaml");
    fs::write(
        &script,
        format!(
            "schema_version: '1.0'
inputs:
  system: ./system.yaml
  firmware: '{}'
limits:
  max_steps: 100000
assertions:
  - expected_stop_reason: max_steps
",
            firmware.display()
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .args(["test", "--script"])
        .arg(script)
        .arg("--output-dir")
        .arg(&dir)
        .arg("--no-uart-stdout")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = fs::read_to_string(dir.join("uart.log")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    log
}

#[test]
fn usart0_only_does_not_reach_usart1() {
    // The parity fixture sends R on USART0 then waits for external inputs.
    let run = |tap| capture("atmega1284p", "atmega1284p-parity", tap);
    assert_eq!(run(None), "R");
    assert_eq!(run(Some("usart0")), "R");
    assert_eq!(run(Some("usart1")), "");
}

#[test]
fn named_taps_isolate_concurrent_transmitters() {
    let run = |tap| capture("atmega2560", "arduino-mega-2560-console", Some(tap));
    assert_eq!(run("usart0"), "S0_BOOT\r\nS0_DONE\r\n");
    assert_eq!(run("usart1"), "S1_LINK_DATA\r\n");
    assert_eq!(run("usart2"), "S2_LINK_DATA\r\n");
}
