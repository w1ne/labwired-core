// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! `pwm_servo` calibration is descriptor data, and descriptor data that is
//! misspelled must fail loudly.
//!
//! A servo pack states the pulse range it drives. If `defaults` could be
//! omitted, an empty block would silently drive the engine's built-in
//! 1000–2000 µs range; if unknown keys were ignored, `max_uss` would be
//! discarded and the servo would run at whatever endpoint the author did not
//! mean. Both are silent hardware misbehaviour, so both are parse errors.

use labwired_config::PwmServoSpec;

fn parse(yaml: &str) -> Result<PwmServoSpec, String> {
    serde_yaml::from_str::<PwmServoSpec>(yaml).map_err(|e| e.to_string())
}

fn err(yaml: &str, why: &str) -> String {
    match parse(yaml) {
        Ok(_) => panic!("{why}"),
        Err(e) => e,
    }
}

const FULL_DEFAULTS: &str =
    "{ min_us: 500.0, max_us: 2500.0, min_angle: 0.0, max_angle: 180.0, frame_hz: 50.0 }";

#[test]
fn an_empty_calibration_block_is_rejected() {
    let msg = err(
        "{}",
        "a calibration block with no `defaults` must not parse",
    );
    assert!(
        msg.contains("defaults"),
        "the error must name the missing `defaults` field, got: {msg}"
    );
}

#[test]
fn a_misspelled_defaults_key_is_rejected() {
    let msg = err(
        &format!("defualts: {FULL_DEFAULTS}"),
        "a misspelled `defaults` key must not parse as an empty calibration",
    );
    assert!(
        msg.contains("defualts"),
        "the error must name the offending key, got: {msg}"
    );
}

#[test]
fn a_misspelled_key_inside_defaults_is_rejected() {
    let msg = err(
        "{ defaults: { min_us: 500.0, max_uss: 2500.0, min_angle: 0.0, max_angle: 180.0, frame_hz: 50.0 } }",
        "a misspelled endpoint must not be discarded",
    );
    assert!(
        msg.contains("max_uss"),
        "the error must name the offending key, got: {msg}"
    );
}

#[test]
fn a_misspelled_key_inside_a_preset_is_rejected() {
    let msg = err(
        &format!("{{ defaults: {FULL_DEFAULTS}, presets: {{ narrow: {{ max_uss: 1200.0 }} }} }}"),
        "a misspelled preset key must not be discarded",
    );
    assert!(
        msg.contains("max_uss"),
        "the error must name the offending key, got: {msg}"
    );
}

#[test]
fn defaults_alone_parse_and_leave_presets_empty() {
    let spec = parse(&format!("defaults: {FULL_DEFAULTS}"))
        .expect("`defaults` without `presets` is the minimal legal calibration");
    assert_eq!(spec.defaults.min_us, 500.0);
    assert_eq!(spec.defaults.max_us, 2500.0);
    assert!(
        spec.presets.is_empty(),
        "omitted presets must be empty, not a phantom entry"
    );
}

#[test]
fn a_preset_may_override_a_single_field() {
    let spec = parse(&format!(
        "{{ defaults: {FULL_DEFAULTS}, presets: {{ narrow: {{ max_us: 1200.0 }} }} }}"
    ))
    .expect("a preset that overrides one endpoint is legal");
    let narrow = spec.presets.get("narrow").expect("preset is present");
    assert_eq!(narrow.max_us, Some(1200.0));
    assert_eq!(
        narrow.min_us, None,
        "an unstated preset field inherits the default rather than zeroing it"
    );
}
