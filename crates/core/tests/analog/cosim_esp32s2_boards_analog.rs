// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The ESP32-S2-DevKitC-1 profile solves the generic NTC divider and Shockley
//! diode decks through its descriptor's ADC1 pad map. The deck is the S3 one
//! unchanged: it names only `board.analog.gpio4_volts` /
//! `board.analog.gpio5_volts`, and `chips/esp32s2.yaml` assigns GPIO1..GPIO10
//! to SENS SAR ADC1 channels 0..9, as on the S3.
//!
//! The conversion is the production `esp32s2_sens` RTC one-shot path that
//! ESP-IDF `adc_oneshot_read` drives on the S2 (`SAR1_EN_PAD`,
//! `MEAS1_START_SAR`, `MEAS1_DONE_SAR`, `MEAS1_DATA_SAR`) at the S2 base
//! `0x3F40_8800`. The S2 model converts linearly to 13 bits over 3.3 V; it
//! does not apply an attenuation curve.

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::Bus;
use std::path::Path;

const SYSTEM: &str = "configs/systems/esp32s2-devkitc-1-n8r2.yaml";
const DECK: &str = "examples/esp32s3-devkitc-1/analog-ntc-diode-system.yaml";

const SENS_BASE: u64 = 0x3F40_8800;
const SAR_MEAS1_CTRL2: u64 = SENS_BASE + 0x00C;
const SAR1_EN_PAD_S: u32 = 19;
const MEAS_START_SAR: u32 = 1 << 17;
const MEAS_DONE_SAR: u32 = 1 << 16;
/// The S2 SENS model's 13-bit mid-scale placeholder for an unset channel.
const SENS_UNSET_SAMPLE: u32 = 0x1000;
const FULL_SCALE: u32 = 8191;

const SUPPLY_V: f64 = 3.3;
const LIMIT_OHMS: f64 = 1_000.0;
const DIODE_IS_A: f64 = 2.52e-9;
const DIODE_N: f64 = 1.752;
const DIODE_RS_OHMS: f64 = 0.568;
const THERMAL_V: f64 = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;

fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line at the 3.3 V rail, with series resistance.
fn diode_load_line_voltage() -> f64 {
    let current = |junction_v: f64| DIODE_IS_A * ((junction_v / (DIODE_N * THERMAL_V)).exp() - 1.0);
    let residual = |junction_v: f64| {
        (SUPPLY_V - junction_v - current(junction_v) * DIODE_RS_OHMS) / LIMIT_OHMS
            - current(junction_v)
    };
    let (mut low, mut high) = (0.0, 1.2);
    for _ in 0..100 {
        let mid = (low + high) / 2.0;
        if residual(mid) > 0.0 {
            low = mid;
        } else {
            high = mid;
        }
    }
    let junction_v = (low + high) / 2.0;
    junction_v + current(junction_v) * DIODE_RS_OHMS
}

/// One SENS SAR1 one-shot conversion of `channel`.
fn sample_sens_sar1(bus: &mut SystemBus, channel: u8) -> u32 {
    let en_pad = 1u32 << (SAR1_EN_PAD_S + u32::from(channel));
    bus.write_u32(SAR_MEAS1_CTRL2, en_pad).unwrap();
    bus.write_u32(SAR_MEAS1_CTRL2, en_pad | MEAS_START_SAR)
        .unwrap();
    let word = bus.read_u32(SAR_MEAS1_CTRL2).unwrap();
    assert_ne!(word & MEAS_DONE_SAR, 0, "MEAS1_DONE_SAR is raised");
    word & 0xFFFF
}

/// The 13-bit code the S2 model reports for a routed level.
fn expected_adc_count(voltage_v: f64) -> u32 {
    let millivolts = u32::from((voltage_v * 1000.0).round() as u16);
    (millivolts * FULL_SCALE / 3300).min(FULL_SCALE)
}

fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

fn load() -> (SystemManifest, ChipDescriptor) {
    let system_path = root(SYSTEM);
    let mut profile =
        SystemManifest::from_file(&system_path).expect("load the S2 DevKitC-1 profile");
    let deck =
        SystemManifest::from_file(root(DECK)).expect("load the generic NTC and diode netlists");
    profile.cosim_models = deck.cosim_models;
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the ESP32-S2 descriptor");
    (profile, chip)
}

fn bench() -> (SystemBus, CosimSession) {
    let (profile, chip) = load();
    for channel in 0..10u8 {
        let pad = format!("GPIO{}", channel + 1);
        assert_eq!(
            (
                chip.analog_pins[&pad].peripheral.as_str(),
                chip.analog_pins[&pad].channel
            ),
            ("sens", channel),
            "{pad} is SENS SAR ADC1 channel {channel} on the datasheet"
        );
    }
    assert_eq!(
        chip.analog_pins.len(),
        10,
        "the map publishes exactly the ten ADC1 pads"
    );

    let bus = SystemBus::from_config(&chip, &profile).expect("build the S2 DevKitC-1 bus");
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the selected analog devices");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "GPIO4/GPIO5 must resolve to the SENS SAR ADC1 without naming a channel"
    );
    (bus, session)
}

#[test]
fn esp32s2_devkitc_solves_generic_netlists_on_adc1_pads() {
    let expected_diode_v = diode_load_line_voltage();
    let (mut bus, mut session) = bench();
    let mut cycles = 0;
    let mut codes = Vec::new();

    for temperature_c in [-20.0_f64, 25.0, 85.0] {
        session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .expect("set generic NTC temperature");
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session
            .advance_to(cycles, &mut bus)
            .expect("solve the decks");
        assert_eq!(steps.len(), 2, "both netlists cross the boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&session, "board.analog.gpio4_volts");
        let expected_ntc_v = SUPPLY_V * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider on GPIO4 should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.gpio5_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line on GPIO5 should be {expected_diode_v} V, got {diode_v} V"
        );

        let ntc_code = sample_sens_sar1(&mut bus, 3);
        assert_eq!(
            ntc_code,
            expected_adc_count(ntc_v),
            "GPIO4 (ADC1_CH3) reports the NTC voltage"
        );
        assert_eq!(
            sample_sens_sar1(&mut bus, 4),
            expected_adc_count(diode_v),
            "GPIO5 (ADC1_CH4) reports the diode voltage"
        );
        codes.push(ntc_code);
    }

    assert!(
        codes[2] > codes[1] && codes[1] > codes[0],
        "ADC counts track the solved temperature-dependent voltage: {codes:?}"
    );
    assert_eq!(
        codes[1],
        1650 * FULL_SCALE / 3300,
        "the 25 C divider is the 1650 mV 13-bit code"
    );
    assert_eq!(
        sample_sens_sar1(&mut bus, 2),
        SENS_UNSET_SAMPLE,
        "GPIO3 is not routed by the deck"
    );
}

/// Pads outside the ADC1 table are refused, on the bus and on a deck route.
/// GPIO18 drives the RGB LED and has no ADC1 function; GPIO11 is ADC2_CH0.
#[test]
fn esp32s2_pad_map_refuses_pads_it_does_not_publish() {
    let (mut bus, _session) = bench();
    assert!(
        !bus.set_analog_pad_mv("GPIO18", 1_650),
        "GPIO18 is not an ADC1 pad"
    );
    assert!(
        !bus.set_analog_pad_mv("GPIO11", 1_650),
        "ADC2 is not on the board pad map"
    );
    assert_eq!(
        sample_sens_sar1(&mut bus, 0),
        SENS_UNSET_SAMPLE,
        "a refused level must not alias onto ADC1 channel 0"
    );
    assert!(bus.set_analog_pad_mv("GPIO1", 1_000), "GPIO1 is ADC1_CH0");
    assert_eq!(sample_sens_sar1(&mut bus, 0), 1000 * FULL_SCALE / 3300);

    let (mut profile, chip) = load();
    profile.cosim_models[0].outputs.insert(
        "v_adc2_probe".to_string(),
        "board.analog.gpio11_volts".to_string(),
    );
    let bus = SystemBus::from_config(&chip, &profile).expect("build the S2 DevKitC-1 bus");
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the selected analog devices");
    assert_eq!(
        session.binding_errors(),
        &[RoutingError::NoAdcChannel {
            path: "board.analog.gpio11_volts".to_string(),
            pad: "gpio11".to_string(),
        }],
        "GPIO11 is ADC2_CH0 on silicon but not on the board's ADC1 map"
    );
}
