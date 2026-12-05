// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through all three CC2538SF53 profiles (the
//! CC2538DK board, the imported Renode `cc2538` platform and the Zolertia
//! Firefly) into the part's
//! `cc2538_soc_adc`. The same NTC, Shockley diode and divider decks proven on
//! the SAMD, STM32, nRF52, AVR, RA, RP2040, i.MX RT and EFR32 boards name only
//! `board.analog.<pad>_volts`; the descriptor's `analog_pins:` map turns PA6
//! (the SmartRF06 EB light-sensor pad), PA4 and PA2 into AIN6/AIN4/AIN2. A
//! fourth netlist drives `board.power.vdda_volts`, the AVDD5 reference.
//!
//! Each conversion goes through the register path Contiki-NG's
//! `adc_get()` takes: write ADCCON3 (EREF, EDIV, ECH), wait for
//! ADCCON1.EOC, read ADCL then ADCH.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::Bus;
use std::collections::BTreeSet;
use std::path::Path;

const PROFILES: [&str; 3] = [
    "configs/systems/cc2538dk.yaml",
    "configs/systems/onboarding/cc2538.yaml",
    // Zolertia Firefly (Zoul module): its descriptor includes cc2538sf53, so
    // the same PA0..PA7 pad map arrives through `include:`.
    "configs/systems/onboarding/zolertia-firefly.yaml",
];
const DECK: &str = "examples/cc2538dk/analog-ntc-diode-system.yaml";

/// SOC_ADC register offsets (SWRU319C Table 15-1).
const SOC_ADC_BASE: u64 = 0x400D_7000;
const ADCCON1: u64 = 0x00;
const ADCCON3: u64 = 0x08;
const ADCL: u64 = 0x0C;
const ADCH: u64 = 0x10;
const ADCCON1_EOC: u32 = 1 << 7;
/// ADCCON3.EREF = 10 (AVDD5 pin) and EDIV = 11 (512 decimation, 12 ENOB).
const EREF_AVDD5: u32 = 0b10 << 6;
const EDIV_512: u32 = 0b11 << 4;

const RAIL_MV: i64 = 3_300;
/// Full-scale positive code for 12 ENOB, two's complement (§15.2.5).
const FULL_12: i64 = 2_047;

fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line on the deck's 3.3 V rail, including RS.
fn diode_load_line_voltage() -> f64 {
    const SUPPLY_V: f64 = 3.3;
    const LIMIT_OHMS: f64 = 1_000.0;
    const DIODE_IS_A: f64 = 2.52e-9;
    const DIODE_N: f64 = 1.752;
    const DIODE_RS_OHMS: f64 = 0.568;
    const THERMAL_V: f64 = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;
    let current_at_junction_voltage =
        |junction_v: f64| DIODE_IS_A * ((junction_v / (DIODE_N * THERMAL_V)).exp() - 1.0);
    let residual = |junction_v: f64| {
        let current = current_at_junction_voltage(junction_v);
        (SUPPLY_V - junction_v - current * DIODE_RS_OHMS) / LIMIT_OHMS - current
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
    junction_v + current_at_junction_voltage(junction_v) * DIODE_RS_OHMS
}

fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

/// The §15.2.5 12-bit code against the routed 3.3 V AVDD5 reference:
/// round(Vin / Vref * 2047), half away from zero, on the millivolt input.
fn expected_code(volts: f64) -> i64 {
    let millivolts = (volts * 1000.0).round() as i64;
    ((millivolts * FULL_12 + RAIL_MV / 2) / RAIL_MV).min(FULL_12)
}

/// One ADCCON3 single conversion of AIN`channel`; returns the 12-bit code
/// from the MSB-aligned ADCH:ADCL pair.
fn read_ain(bus: &mut SystemBus, channel: u32) -> i64 {
    bus.write_u32(SOC_ADC_BASE + ADCCON3, EREF_AVDD5 | EDIV_512 | channel)
        .expect("start the ADCCON3 conversion");
    let adccon1 = bus.read_u32(SOC_ADC_BASE + ADCCON1).expect("read ADCCON1");
    assert_ne!(
        adccon1 & ADCCON1_EOC,
        0,
        "AIN{channel}: ADCCON1.EOC never set"
    );
    let low = bus.read_u32(SOC_ADC_BASE + ADCL).expect("read ADCL");
    let high = bus.read_u32(SOC_ADC_BASE + ADCH).expect("read ADCH");
    i64::from((((high << 8) | low) as u16 as i16) >> 4)
}

/// Load a CC2538 profile, overlay the deck's `cosim_models`, and build the
/// bus and co-simulation.
fn bench(profile_path: &str) -> (SystemBus, CosimSession) {
    let system_path = root(profile_path);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the CC2538 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the CC2538SF53 descriptor");

    let bus = SystemBus::from_config(&chip, &profile).expect("build the board bus");
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "{profile_path}: the generic netlists must resolve through PA6/PA4/PA2 to AIN6/4/2 \
         and the rail to the AVDD5 reference"
    );
    (bus, session)
}

#[test]
fn cc2538_analog_pins_are_exactly_ain0_to_ain7() {
    let chip = ChipDescriptor::from_file(root("configs/chips/cc2538sf53.yaml"))
        .expect("load the CC2538SF53 descriptor");
    let mapped: BTreeSet<(&str, &str, u32)> = chip
        .analog_pins
        .iter()
        .map(|(pad, pin)| {
            (
                pad.as_str(),
                pin.peripheral.as_str(),
                u32::from(pin.channel),
            )
        })
        .collect();
    let pads: Vec<String> = (0..8).map(|n| format!("PA{n}")).collect();
    let expected: BTreeSet<(&str, &str, u32)> = pads
        .iter()
        .zip(0..)
        .map(|(pad, channel)| (pad.as_str(), "soc_adc", channel))
        .collect();
    assert_eq!(
        mapped, expected,
        "AIN0..AIN7 are PA0..PA7 (SWRU319C §15.2.1)"
    );
}

#[test]
fn cc2538_ntc_diode_divider_reach_soc_adc_end_to_end() {
    let expected_diode_v = diode_load_line_voltage();
    let expected_divider_v = 3.3 * 4_700.0 / (10_000.0 + 4_700.0);

    for profile_path in PROFILES {
        let (mut bus, mut session) = bench(profile_path);
        let mut samples = Vec::new();
        let mut cycles = 0;

        for temperature_c in [-20.0_f64, 25.0, 85.0] {
            session
                .set_signal_number("ui.ntc.temperature_c", temperature_c)
                .expect("set generic NTC temperature");
            cycles += session.cycles_until_boundary(cycles);
            let (steps, errors) = session
                .advance_to(cycles, &mut bus)
                .expect("solve and route all four analog netlists");
            assert_eq!(steps.len(), 4, "all four netlists cross the 1 us boundary");
            assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

            let ntc_v = signal_voltage(&session, "board.analog.pa6_volts");
            let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&session, "board.analog.pa4_volts");
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
            );
            let divider_v = signal_voltage(&session, "board.analog.pa2_volts");
            assert!(
                (divider_v - expected_divider_v).abs() < 1e-9,
                "the divider should be {expected_divider_v} V, got {divider_v} V"
            );

            let ntc_code = read_ain(&mut bus, 6);
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{profile_path}: PA6 (AIN6) reports the solved NTC voltage"
            );
            assert_eq!(
                read_ain(&mut bus, 4),
                expected_code(diode_v),
                "{profile_path}: PA4 (AIN4) reports the solved diode voltage"
            );
            assert_eq!(
                read_ain(&mut bus, 2),
                expected_code(divider_v),
                "{profile_path}: PA2 (AIN2) reports the solved divider voltage"
            );
            // Neighbouring inputs that no deck drives stay at 0 V.
            for unrouted in [3, 5, 7] {
                assert_eq!(
                    read_ain(&mut bus, unrouted),
                    0,
                    "{profile_path}: AIN{unrouted} is unrouted"
                );
            }
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].0 > samples[1].0 && samples[1].0 > samples[0].0,
            "the divider voltage rises with NTC temperature: {samples:?}"
        );
        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "SOC_ADC codes track the solved temperature-dependent voltage: {samples:?}"
        );
        // 1.65 V on the routed 3.3 V rail is 1024; on the model's 3.0 V
        // default AVDD5 it would be 1126, so this also proves the rail route.
        assert_eq!(
            samples[1].1, 1024,
            "{profile_path}: the 25 C NTC divider is half scale on the routed 3.3 V AVDD5"
        );
    }
}
