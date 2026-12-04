// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The two imported i.MX RT1064 profiles solve the generic NTC divider,
//! Shockley diode and plain divider through their chip descriptor's
//! `analog_pins:` map into the part's `imxrt_adc` ADC1:
//!
//! | Profile          | Chip descriptor                 |
//! | ---------------- | ------------------------------- |
//! | `imxrt1064`      | `onboarding/imxrt1064.yaml`      |
//! | `mimxrt1064_evk` | `onboarding/mimxrt1064_evk.yaml` |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pad each one names differs: they land on the MIMXRT1064-EVK Arduino header
//! pads A0 (GPIO_AD_B1_10, IN15), A2 (GPIO_AD_B1_04, IN9) and A3
//! (GPIO_AD_B1_05, IN10). The header assignment is the Zephyr
//! `mimxrt1064_evk.dts` `arduino_header` map (GPIO1_IO16..31 are
//! GPIO_AD_B1_00..15).
//!
//! Both descriptors instantiate ADC1 only, so the 16 ADC1 pads of the package
//! are the whole map and an ADC2-only pad is refused at binding time.
//! This file transcribes the reference-manual pad -> input table, so a map
//! with a missing, extra or swapped pad fails here. The config crate's
//! `chip_analog_pins` gate does not read `configs/chips/onboarding/`.
//!
//! The `imxrt1064` profile keeps its smoke fixture, a potentiometer on ADC1
//! IN0. No deck uses IN0 (GPIO_AD_B1_11, A1), so the two do not share an
//! input.

use super::cosim_teensy41_analog::{
    board_machine, diode_load_line_voltage, expected_code, init_adc, ntc_resistance_ohms,
    read_input, signal_voltage, ADC1_BASE, CFG_10BIT, CFG_12BIT, DECK,
};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::Machine;
use std::collections::BTreeMap;
use std::path::Path;

const PROFILES: [&str; 2] = [
    "configs/systems/onboarding/imxrt1064.yaml",
    "configs/systems/onboarding/mimxrt1064_evk.yaml",
];

/// Parked `b .` guest in the imported platforms' RAM window (0x2001_0000).
const SPIN_PC: u32 = 0x2001_0100;
const STACK_TOP: u32 = 0x2001_4000;

/// ADC1 inputs of the MIMXRT1064 package (IMXRT1064RM External Signals).
const ADC1_PADS: [(&str, u8); 16] = [
    ("GPIO_AD_B1_11", 0),
    ("GPIO_AD_B0_12", 1),
    ("GPIO_AD_B0_13", 2),
    ("GPIO_AD_B0_14", 3),
    ("GPIO_AD_B0_15", 4),
    ("GPIO_AD_B1_00", 5),
    ("GPIO_AD_B1_01", 6),
    ("GPIO_AD_B1_02", 7),
    ("GPIO_AD_B1_03", 8),
    ("GPIO_AD_B1_04", 9),
    ("GPIO_AD_B1_05", 10),
    ("GPIO_AD_B1_06", 11),
    ("GPIO_AD_B1_07", 12),
    ("GPIO_AD_B1_08", 13),
    ("GPIO_AD_B1_09", 14),
    ("GPIO_AD_B1_10", 15),
];

/// MIMXRT1064-EVK Arduino header pads for the three decks, and the ADC1
/// input each one is (Zephyr `iomuxc_gpio_ad_b1_10_adc1_in15` and siblings).
const NTC_PAD: &str = "GPIO_AD_B1_10"; // A0
const NTC_INPUT: u8 = 15;
const DIODE_PAD: &str = "GPIO_AD_B1_04"; // A2
const DIODE_INPUT: u8 = 9;
const DIVIDER_PAD: &str = "GPIO_AD_B1_05"; // A3
const DIVIDER_INPUT: u8 = 10;
/// An ADC1 input no deck drives.
const IDLE_INPUT: u8 = 7;
/// ADC2 IN3 only: no ADC1 input exists on this pad.
const ADC2_ONLY_PAD: &str = "GPIO_AD_B1_14";

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// Load one profile, overlay the Teensy deck's `cosim_models` with the
/// divider moved to `divider_pad` and the NTC to the EVK A0 pad, and build
/// the machine and co-simulation.
fn bench(system: &str, divider_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the RT1064 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", NTC_PAD),
            "diode_load_line" => ("v_diode", DIODE_PAD),
            "a12_divider" => ("v_a12", divider_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the RT1064 descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

#[test]
fn rt1064_analog_pins_are_the_package_adc1_inputs() {
    for system in PROFILES {
        let (_machine, _session, chip) = bench(system, DIVIDER_PAD);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = ADC1_PADS
            .iter()
            .map(|(pad, input)| (*pad, ("adc1", *input)))
            .collect();
        assert_eq!(
            mapped, expected,
            "{system}: analog_pins is the ADC1 pad set"
        );
    }
}

#[test]
fn rt1064_ntc_diode_divider_reach_adc1_end_to_end() {
    for system in PROFILES {
        let (mut machine, mut session, _chip) = bench(system, DIVIDER_PAD);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through the A0/A2/A3 header pads"
        );
        init_adc(&mut machine, ADC1_BASE, CFG_12BIT);
        let expected_diode_v = diode_load_line_voltage();
        let expected_divider_v = 3.3 * 4_700.0 / (10_000.0 + 4_700.0);
        let mut samples = Vec::new();
        let mut cycles = 0;

        for temperature_c in [-20.0_f64, 25.0, 85.0] {
            session
                .set_signal_number("ui.ntc.temperature_c", temperature_c)
                .expect("set generic NTC temperature");
            cycles += session.cycles_until_boundary(cycles);
            let (steps, errors) = session
                .advance_to(cycles, &mut machine.bus)
                .expect("solve and route all three analog netlists");
            assert_eq!(steps.len(), 3, "{system}: all three netlists step");
            assert!(errors.is_empty(), "{system}: route errors: {errors:?}");

            let ntc_v = signal_voltage(&session, &signal_path(NTC_PAD));
            let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{system}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&session, &signal_path(DIODE_PAD));
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{system}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
            );
            let divider_v = signal_voltage(&session, &signal_path(DIVIDER_PAD));
            assert!(
                (divider_v - expected_divider_v).abs() < 1e-9,
                "{system}: the divider should be {expected_divider_v} V, got {divider_v} V"
            );

            let ntc_code = read_input(&mut machine, ADC1_BASE, NTC_INPUT);
            assert_eq!(
                ntc_code,
                expected_code(ntc_v, 12),
                "{system}: ADC1 IN15 (A0) R0 reports the solved NTC voltage"
            );
            assert_eq!(
                read_input(&mut machine, ADC1_BASE, DIODE_INPUT),
                expected_code(diode_v, 12),
                "{system}: ADC1 IN9 (A2) R0 reports the solved diode voltage"
            );
            assert_eq!(
                read_input(&mut machine, ADC1_BASE, DIVIDER_INPUT),
                expected_code(divider_v, 12),
                "{system}: ADC1 IN10 (A3) R0 reports the solved divider voltage"
            );
            assert_eq!(
                read_input(&mut machine, ADC1_BASE, IDLE_INPUT),
                0,
                "{system}: ADC1 IN7 is unrouted and keeps the 0 mV default"
            );
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: ADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1,
            expected_code(1.65, 12),
            "{system}: the 25 C NTC divider is half scale on 3.3 V VREFH"
        );

        // The result width follows CFG.MODE, not a fixed scale.
        init_adc(&mut machine, ADC1_BASE, CFG_10BIT);
        assert_eq!(
            read_input(&mut machine, ADC1_BASE, DIVIDER_INPUT),
            expected_code(expected_divider_v, 10),
            "{system}: the same routed level at the 10-bit mode"
        );
    }
}

/// GPIO_AD_B1_14 is an ADC2 input only. These descriptors have no ADC2, so
/// the router must refuse the pad and not alias it onto ADC1 IN3.
#[test]
fn rt1064_adc2_only_pad_is_refused() {
    for system in PROFILES {
        let (_machine, session, chip) = bench(system, ADC2_ONLY_PAD);
        assert!(
            !chip.analog_pin_table().contains_key(ADC2_ONLY_PAD),
            "{system}: {ADC2_ONLY_PAD} must not be published as an ADC input"
        );
        let pad = ADC2_ONLY_PAD.to_ascii_lowercase();
        assert_eq!(
            session.binding_errors(),
            &[RoutingError::NoAdcChannel {
                path: signal_path(ADC2_ONLY_PAD),
                pad,
            }],
            "{system}: {ADC2_ONLY_PAD} has no ADC1 input"
        );
    }
}
