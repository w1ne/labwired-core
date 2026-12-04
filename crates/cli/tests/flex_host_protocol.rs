// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.

//! Black-box contract tests for `labwired flex-host` request handling.
//!
//! The project is the reusable NTC alarm fixture (behavior adapters only, no
//! ngspice). A request the protocol refuses must not leave a passing result,
//! even when the host program ignores the error reply.

use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn manifest() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    std::fs::canonicalize(root.join("../wasm/tests/fixtures/flex-analog-ntc/system.yaml"))
        .expect("NTC alarm fixture")
}

fn unique_dir(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before Unix epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "labwired-flex-host-{label}-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temporary directory");
    dir
}

/// Run `flex-host` with `requests` on stdin. Returns the exit code, the reply
/// lines and `result.json`.
fn host(label: &str, requests: &[&str]) -> (Option<i32>, Vec<Value>, Value) {
    let dir = unique_dir(label);
    let output_dir = dir.join("out");
    let (code, replies) = spawn(&dir, &output_dir, requests);
    let result = read_result(&output_dir);
    let _ = std::fs::remove_dir_all(&dir);
    (code, replies, result)
}

/// Run `flex-host` with the program in `dir` and the evidence in `output_dir`.
fn spawn(dir: &Path, output_dir: &Path, requests: &[&str]) -> (Option<i32>, Vec<Value>) {
    let program = dir.join("program.jsonl");
    std::fs::write(&program, requests.join("\n")).expect("write program");
    let mut child = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .arg("flex-host")
        .arg("--flex")
        .arg(manifest())
        .arg("--program")
        .arg(&program)
        .arg("--output-dir")
        .arg(output_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn labwired flex-host");
    let mut stdin = child.stdin.take().expect("stdin");
    for request in requests {
        writeln!(stdin, "{request}").expect("write request");
    }
    drop(stdin);
    let output = child.wait_with_output().expect("wait for flex-host");
    let replies = String::from_utf8(output.stdout)
        .expect("UTF-8 replies")
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON reply"))
        .collect();
    (output.status.code(), replies)
}

fn read_result(output_dir: &Path) -> Value {
    let text = std::fs::read_to_string(output_dir.join("result.json")).expect("result.json");
    serde_json::from_str(&text).expect("result.json is JSON")
}

const SESSION_START: [&str; 3] = [
    r#"{"op":"port_id","name":"temperature_c"}"#,
    r#"{"op":"port_id","name":"temperature_mv"}"#,
    r#"{"op":"write","port":0,"value":0}"#,
];

#[test]
fn a_well_formed_session_passes() {
    let mut requests = SESSION_START.to_vec();
    requests.extend([
        r#"{"op":"advance_ns","ns":10000}"#,
        r#"{"op":"read","port":1}"#,
        r#"{"op":"finish","calls":5}"#,
    ]);
    let (code, replies, result) = host("pass", &requests);
    assert_eq!(code, Some(0), "{result}");
    assert_eq!(replies[5], serde_json::json!({ "ok": 756.0 }));
    assert_eq!(result["status"], "pass");
    assert_eq!(result["stop_reason"], "completed");
    assert_eq!(result["time_ns"], 10000);
}

#[test]
fn a_misspelled_argument_fails_the_run_even_when_the_program_ignores_it() {
    let mut requests = SESSION_START.to_vec();
    // `delta_ns` is not the operation's argument name, so the run never
    // advances and the read below is the unsettled initial value.
    requests.extend([
        r#"{"op":"advance_ns","delta_ns":10000}"#,
        r#"{"op":"read","port":1}"#,
        r#"{"op":"finish","calls":5}"#,
    ]);
    let (code, replies, result) = host("misspelled", &requests);
    assert_eq!(
        replies[4],
        serde_json::json!({ "error": "request needs 'ns'" })
    );
    assert_eq!(code, Some(3), "{result}");
    assert_eq!(result["status"], "error");
    assert_eq!(result["stop_reason"], "firmware_trap");
    assert_eq!(result["time_ns"], 0);
    let message = result["message"].as_str().expect("message");
    assert!(
        message.contains("request needs 'ns'") && message.contains("delta_ns"),
        "{message}"
    );
}

#[test]
fn malformed_json_and_unknown_operations_fail_the_run() {
    for (label, bad) in [
        ("json", "{not json"),
        ("op", r#"{"op":"advance","ns":10000}"#),
    ] {
        let mut requests = SESSION_START.to_vec();
        requests.extend([
            bad,
            r#"{"op":"advance_ns","ns":10000}"#,
            r#"{"op":"finish"}"#,
        ]);
        let (code, _, result) = host(label, &requests);
        assert_eq!(code, Some(3), "{label}: {result}");
        assert_eq!(result["stop_reason"], "firmware_trap", "{label}");
    }
}

#[test]
fn a_rejected_port_operation_stays_a_model_error() {
    let mut requests = SESSION_START.to_vec();
    requests.extend([r#"{"op":"write","port":1,"value":5}"#, r#"{"op":"finish"}"#]);
    let (code, _, result) = host("model", &requests);
    assert_eq!(code, Some(3), "{result}");
    assert_eq!(result["stop_reason"], "model_error");
}

#[test]
fn blank_lines_are_skipped_without_a_reply() {
    let mut requests = SESSION_START.to_vec();
    requests.extend([
        "",
        "  \r",
        r#"{"op":"advance_ns","ns":10000}"#,
        r#"{"op":"read","port":1}"#,
        r#"{"op":"finish"}"#,
    ]);
    let (code, replies, result) = host("blank", &requests);
    assert_eq!(code, Some(0), "{result}");
    // `ready`, three session replies, `advance_ns`, `read`, `finish`.
    assert_eq!(replies.len(), 7, "{replies:?}");
    assert_eq!(replies[5], serde_json::json!({ "ok": 756.0 }));
    assert_eq!(result["status"], "pass");
}

#[test]
fn the_first_refused_request_is_reported_before_a_later_program_error() {
    let mut requests = SESSION_START.to_vec();
    requests.extend([
        r#"{"op":"advance","ns":10000}"#,
        r#"{"op":"advance_ns","ns":10000}"#,
        r#"{"op":"finish","error":"program raised later"}"#,
    ]);
    let (code, _, result) = host("first", &requests);
    assert_eq!(code, Some(3), "{result}");
    assert_eq!(result["stop_reason"], "firmware_trap");
    let message = result["message"].as_str().expect("message");
    assert!(message.contains("unknown operation 'advance'"), "{message}");
}

#[test]
fn an_id_past_u32_is_refused_not_truncated() {
    let mut requests = SESSION_START.to_vec();
    // 2^32 truncates to port 0, the writable `temperature_c` input.
    requests.extend([
        r#"{"op":"write","port":4294967296,"value":80}"#,
        r#"{"op":"finish"}"#,
    ]);
    let (code, replies, result) = host("range", &requests);
    assert_eq!(
        replies[4],
        serde_json::json!({ "error": "'port' is out of range" })
    );
    assert_eq!(code, Some(3), "{result}");
    assert_eq!(result["stop_reason"], "firmware_trap");
}

#[test]
fn a_passing_run_without_its_evidence_does_not_pass() {
    let dir = unique_dir("evidence");
    // A file where the output directory should be: no evidence can be written.
    let output_dir = dir.join("out");
    std::fs::write(&output_dir, "not a directory").expect("write blocker");
    let mut requests = SESSION_START.to_vec();
    requests.extend([r#"{"op":"advance_ns","ns":10000}"#, r#"{"op":"finish"}"#]);
    let (code, replies) = spawn(&dir, &output_dir, &requests);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, Some(3), "{replies:?}");
    let last = replies.last().expect("final reply");
    assert_eq!(last["status"], "pass", "{last}");
    assert!(
        last["error"]
            .as_str()
            .is_some_and(|error| error.contains("failed to write the run evidence")),
        "{last}"
    );
}

#[test]
fn a_config_error_replaces_an_earlier_passing_result() {
    let dir = unique_dir("config");
    let output_dir = dir.join("out");
    let mut requests = SESSION_START.to_vec();
    requests.extend([r#"{"op":"advance_ns","ns":10000}"#, r#"{"op":"finish"}"#]);
    let (code, _) = spawn(&dir, &output_dir, &requests);
    assert_eq!(code, Some(0));
    assert_eq!(read_result(&output_dir)["status"], "pass");

    // The same output directory, now with assertions that do not parse.
    let assertions = dir.join("assertions.yaml");
    std::fs::write(&assertions, "not: [a, list").expect("write assertions");
    let output = Command::new(env!("CARGO_BIN_EXE_labwired"))
        .arg("flex-host")
        .arg("--flex")
        .arg(manifest())
        .arg("--program")
        .arg(dir.join("program.jsonl"))
        .arg("--assertions")
        .arg(&assertions)
        .arg("--output-dir")
        .arg(&output_dir)
        .stdin(Stdio::null())
        .output()
        .expect("run labwired flex-host");
    let result = read_result(&output_dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output.status.code(), Some(2), "{result}");
    assert_eq!(result["status"], "error");
    assert_eq!(result["stop_reason"], "config_error");
    let message = result["message"].as_str().expect("message");
    assert!(message.contains("failed to parse assertions"), "{message}");
    assert!(result["config"]["firmware_sha256"].is_string(), "{result}");
}
