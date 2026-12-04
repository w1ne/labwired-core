// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The 32F746GDISCOVERY profile solves the generic NTC divider and Shockley
//! diode decks through its Arduino analog header into two converters.
//!
//! The decks are the NUCLEO-F767ZI pair, unchanged. Only the pad the diode
//! names differs: the NTC stays on A0 (PA0, ADC1_IN0) and the diode moves to
//! A1 (PF10, ADC3_IN8). Port F reaches ADC3 only, so the header needs the
//! second converter: a descriptor with ADC1 alone serves one header pin.
//!
//! The pad table is transcribed from ST `STM32_open_pin_data`
//! `STM32F746NGHx.xml`; the header assignment is UM1907.

use super::cosim_nucleo_f767zi_analog::{
    board_machine, diode_load_line_voltage, expected_adc_count, ntc_resistance_ohms,
    signal_voltage, stm32f4_adc_convert_at, ADC1_BASE,
};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::{Bus, Machine};
use std::collections::BTreeMap;
use std::path::Path;

const SYSTEM: &str = "configs/systems/stm32f7-discovery.yaml";
const DECK: &str = "examples/nucleo-f767zi/analog-ntc-diode-system.yaml";

const ADC3_BASE: u64 = 0x4001_2200;
/// ADC_CCR in the common block (RM0385 §15.13.16).
const ADC_CCR: u64 = 0x4001_2304;
/// RCC_APB2ENR clock enables (RM0385 §5.3.14).
const ADC1EN: u32 = 1 << 8;
const ADC3EN: u32 = 1 << 10;

/// Arduino A0 and A1 (UM1907), and the converter input each one is.
const NTC_PAD: &str = "PA0";
const NTC_INPUT: u8 = 0;
const DIODE_PAD: &str = "PF10";
const DIODE_INPUT: u8 = 8;
/// PC6 (Arduino D1) has no ADC input on this part.
const DIGITAL_ONLY_PAD: &str = "PC6";

/// Every ADC1 and ADC3 pad of the TFBGA216 package. A pad both converters
/// reach is published on ADC1.
const ADC_PADS: [(&str, &str, u8); 24] = [
    ("PA0", "adc1", 0),
    ("PA1", "adc1", 1),
    ("PA2", "adc1", 2),
    ("PA3", "adc1", 3),
    ("PA4", "adc1", 4),
    ("PA5", "adc1", 5),
    ("PA6", "adc1", 6),
    ("PA7", "adc1", 7),
    ("PB0", "adc1", 8),
    ("PB1", "adc1", 9),
    ("PC0", "adc1", 10),
    ("PC1", "adc1", 11),
    ("PC2", "adc1", 12),
    ("PC3", "adc1", 13),
    ("PC4", "adc1", 14),
    ("PC5", "adc1", 15),
    ("PF3", "adc3", 9),
    ("PF4", "adc3", 14),
    ("PF5", "adc3", 15),
    ("PF6", "adc3", 4),
    ("PF7", "adc3", 5),
    ("PF8", "adc3", 6),
    ("PF9", "adc3", 7),
    ("PF10", "adc3", 8),
];

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// Load the Discovery profile, overlay the generic decks with the diode
/// published on `diode_pad`, and build the machine and co-simulation.
fn bench(diode_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(SYSTEM);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the Discovery profile");
    assert_eq!(profile.name, "stm32f7-discovery");
    assert!(
        profile.board_io.iter().any(|io| io.id == "led_ld1"),
        "the mixed-signal run keeps the Discovery's LD1"
    );
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog decks");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", NTC_PAD),
            "diode_load_line" => ("v_diode", diode_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the STM32F746 descriptor");

    let bus = SystemBus::from_config(&chip, &profile).expect("build the Discovery bus");
    let machine = board_machine(bus);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries both analog devices");
    (machine, session, chip)
}

#[test]
fn stm32f7_discovery_analog_pins_are_the_package_adc1_and_adc3_inputs() {
    let (_machine, _session, chip) = bench(DIODE_PAD);
    let mapped: BTreeMap<&str, (&str, u8)> = chip
        .analog_pins
        .iter()
        .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
        .collect();
    let expected: BTreeMap<&str, (&str, u8)> = ADC_PADS
        .iter()
        .map(|(pad, adc, input)| (*pad, (*adc, *input)))
        .collect();
    assert_eq!(mapped, expected);
}

#[test]
fn stm32f7_discovery_ntc_and_diode_reach_a0_adc1_and_a1_adc3_end_to_end() {
    let (mut machine, mut session, _chip) = bench(DIODE_PAD);
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "the netlists must resolve through the A0 and A1 header pads"
    );
    // HAL ADC init writes the common prescaler (ADCPRE = /4) first.
    machine
        .bus
        .write_u32(ADC_CCR, 1 << 16)
        .expect("the ADC common block is mapped");
    let expected_diode_v = diode_load_line_voltage();
    let mut cycles = 0;
    let mut samples = Vec::new();

    for temperature_c in [-20.0_f64, 25.0, 85.0] {
        session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .expect("set generic NTC temperature");
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session
            .advance_to(cycles, &mut machine.bus)
            .expect("solve and route both analog netlists");
        assert_eq!(steps.len(), 2, "both netlists cross the 1 us boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&session, &signal_path(NTC_PAD));
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, &signal_path(DIODE_PAD));
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );

        let ntc_code = stm32f4_adc_convert_at(&mut machine, ADC1_BASE, ADC1EN, NTC_INPUT);
        assert_eq!(
            ntc_code,
            u32::from(expected_adc_count(ntc_v)),
            "ADC1 IN0 (A0) DR reports the solved NTC voltage"
        );
        let diode_code = stm32f4_adc_convert_at(&mut machine, ADC3_BASE, ADC3EN, DIODE_INPUT);
        assert_eq!(
            diode_code,
            u32::from(expected_adc_count(diode_v)),
            "ADC3 IN8 (A1) DR reports the solved diode voltage"
        );
        // PF10 is not an ADC1 pad, so ADC1 IN8 (PB0) has no routed level.
        // PA0 is an ADC123 input on silicon, but the descriptor holds one
        // converter per pad and publishes it on ADC1; ADC3 IN0 is a
        // documented gap, not silicon behaviour. Each unrouted input returns
        // the model's fallback: the code after that converter's previous DR.
        assert_eq!(
            stm32f4_adc_convert_at(&mut machine, ADC1_BASE, ADC1EN, DIODE_INPUT),
            (ntc_code + 1) & 0xfff,
            "the diode level on PF10 must not alias onto ADC1 IN8"
        );
        assert_eq!(
            stm32f4_adc_convert_at(&mut machine, ADC3_BASE, ADC3EN, NTC_INPUT),
            (diode_code + 1) & 0xfff,
            "PA0 is published on ADC1 only; ADC3 IN0 keeps the fallback"
        );
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "ADC1 codes track the NTC temperature: {samples:?}"
    );
    assert_eq!(
        samples[1].1, 2047,
        "the 25 C NTC divider is half scale on the 3.3 V reference"
    );
}

/// A pad with no ADC input is refused at binding time, not routed to a
/// converter that happens to have the same channel number.
#[test]
fn stm32f7_discovery_digital_only_pad_is_refused() {
    let (_machine, session, chip) = bench(DIGITAL_ONLY_PAD);
    assert!(!chip.analog_pin_table().contains_key(DIGITAL_ONLY_PAD));
    assert_eq!(
        session.binding_errors(),
        &[RoutingError::NoAdcChannel {
            path: signal_path(DIGITAL_ONLY_PAD),
            pad: DIGITAL_ONLY_PAD.to_ascii_lowercase(),
        }],
        "{DIGITAL_ONLY_PAD} has no ADC input"
    );
}
