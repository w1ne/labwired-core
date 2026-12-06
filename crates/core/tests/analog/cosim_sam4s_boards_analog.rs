// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The five SAM4S profiles solve the generic NTC divider, Shockley diode and
//! plain divider through their chip descriptor's `analog_pins:` map into the
//! part's `sam4s_adc`:
//!
//! | Profile          | Chip descriptor                 | Package |
//! | ---------------- | ------------------------------- | ------- |
//! | `sam4s-xplained` | `sam4s16c.yaml`                 | 100-pin |
//! | `sam4s`          | `onboarding/sam4s.yaml`         | 100-pin |
//! | `sam4s16c`       | `onboarding/sam4s16c.yaml`      | 100-pin |
//! | `sam4s_xplained` | `onboarding/sam4s_xplained.yaml`| 100-pin |
//! | `sam4s8b`        | `onboarding/sam4s8b.yaml`       | 64-pin  |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pad each one names differs: PA17 (AD0), PB1 (AD5) and PA22 (AD9), three
//! pads every package bonds out, on two PIO controllers.
//!
//! This file transcribes the CMSIS `pio/sam4s16c.h` `PIO_PxnnX1_ADn` table, so
//! a map with a missing, extra or swapped pad fails here. The config crate's
//! `chip_analog_pins` gate does not read `configs/chips/onboarding/`.
//!
//! No firmware runs: the test writes PMC_PCER0, ADC_MR, ADC_CHER and ADC_CR
//! and reads ADC_ISR and ADC_CDRn through the production `Machine` bus.

use super::cosim_teensy41_analog::{
    board_machine, diode_load_line_voltage, ntc_resistance_ohms, signal_voltage, DECK,
};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeMap;
use std::path::Path;

/// (profile, package has PIOC).
const PROFILES: [(&str, bool); 5] = [
    ("configs/systems/sam4s-xplained.yaml", true),
    ("configs/systems/onboarding/sam4s.yaml", true),
    ("configs/systems/onboarding/sam4s16c.yaml", true),
    ("configs/systems/onboarding/sam4s_xplained.yaml", true),
    ("configs/systems/onboarding/sam4s8b.yaml", false),
];

/// Parked `b .` guest in SRAM (0x2000_0000).
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const PMC_PCER0: u64 = 0x400E_0410;
const PID_ADC: u32 = 29;
const ADC_BASE: u64 = 0x4003_8000;
const ADC_CR: u64 = ADC_BASE;
const ADC_MR: u64 = ADC_BASE + 0x04;
const ADC_CHER: u64 = ADC_BASE + 0x10;
const ADC_ISR: u64 = ADC_BASE + 0x30;
const ADC_CDR0: u64 = ADC_BASE + 0x50;
const CR_START: u32 = 1 << 1;
/// PRESCAL = 1: ADCCLK = MCK / 4 = 1 MHz on the 4 MHz reset clock.
const MR_PRESCAL_1: u32 = 1 << 8;

/// ADn pads of the 100-pin package (CMSIS `pio/sam4s16c.h`); the first ten
/// are the 64-pin package's.
const AD_PADS: [(&str, u8); 15] = [
    ("PA17", 0),
    ("PA18", 1),
    ("PA19", 2),
    ("PA20", 3),
    ("PB0", 4),
    ("PB1", 5),
    ("PB2", 6),
    ("PB3", 7),
    ("PA21", 8),
    ("PA22", 9),
    ("PC13", 10),
    ("PC15", 11),
    ("PC12", 12),
    ("PC29", 13),
    ("PC30", 14),
];

const NTC_PAD: &str = "PA17";
const NTC_INPUT: u8 = 0;
const DIODE_PAD: &str = "PB1";
const DIODE_INPUT: u8 = 5;
const DIVIDER_PAD: &str = "PA22";
const DIVIDER_INPUT: u8 = 9;
/// An input no deck drives.
const IDLE_INPUT: u8 = 1;
/// A PIOC pad: AD10 on the 100-pin package, absent on the 64-pin one.
const PIOC_PAD: &str = "PC13";

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// floor(mV * 4096 / 3300), clamped: the 12-bit code on a 3.3 V ADVREF. The
/// router hands the converter the solved level rounded to a millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u32).min(3300);
    (millivolts * 4096 / 3300).min(4095)
}

/// Load one profile, overlay the Teensy deck's `cosim_models` with the three
/// probes moved to SAM4S pads, and build the machine and co-simulation.
fn bench(system: &str, divider_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the SAM4S profile");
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
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the SAM4S descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// Start one sequence over `inputs` and step the guest until every EOC flag
/// is up. Returns false when the flags never rise.
fn convert(machine: &mut Machine<CortexM>, inputs: &[u8]) -> bool {
    let mask = inputs.iter().fold(0u32, |mask, input| mask | (1 << input));
    machine.bus.write_u32(ADC_CHER, mask).expect("write CHER");
    machine.bus.write_u32(ADC_CR, CR_START).expect("write CR");
    // 20 ADCCLK at MCK / 4 is 80 CPU cycles per channel.
    for _ in 0..(inputs.len() * 80 + 200) {
        if machine.bus.read_u32(ADC_ISR).expect("read ISR") & mask == mask {
            return true;
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    false
}

fn result(machine: &mut Machine<CortexM>, input: u8) -> u32 {
    machine
        .bus
        .read_u32(ADC_CDR0 + 4 * u64::from(input))
        .expect("read CDR")
}

#[test]
fn sam4s_analog_pins_are_the_package_ad_pads() {
    for (system, has_pioc) in PROFILES {
        let (_machine, _session, chip) = bench(system, DIVIDER_PAD);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let pads = if has_pioc {
            &AD_PADS[..]
        } else {
            &AD_PADS[..10]
        };
        let expected: BTreeMap<&str, (&str, u8)> = pads
            .iter()
            .map(|(pad, input)| (*pad, ("adc", *input)))
            .collect();
        assert_eq!(mapped, expected, "{system}: analog_pins is the ADn pad set");
    }
}

#[test]
fn sam4s_ntc_diode_divider_reach_the_adc_end_to_end() {
    for (system, _) in PROFILES {
        let (mut machine, mut session, _chip) = bench(system, DIVIDER_PAD);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through PA17, PB1 and PA22"
        );
        machine
            .bus
            .write_u32(ADC_MR, MR_PRESCAL_1)
            .expect("write MR");
        let inputs = [NTC_INPUT, IDLE_INPUT, DIODE_INPUT, DIVIDER_INPUT];
        let expected_diode_v = diode_load_line_voltage();
        let expected_divider_v = 3.3 * 4_700.0 / (10_000.0 + 4_700.0);
        let mut samples = Vec::new();
        let mut cycles = 0;

        for (round, temperature_c) in [-20.0_f64, 25.0, 85.0].into_iter().enumerate() {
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

            if round == 0 {
                // PMC_PCSR0 bit 29 is clear after reset: the sequence must
                // not advance until firmware enables the peripheral clock.
                assert!(
                    !convert(&mut machine, &inputs),
                    "{system}: the ADC converts with its peripheral clock off"
                );
                machine
                    .bus
                    .write_u32(PMC_PCER0, 1 << PID_ADC)
                    .expect("enable the ADC peripheral clock");
                // The held sequence now completes; discard its results.
                for _ in 0..600 {
                    machine.run(Some(1)).expect("advance the guest one cycle");
                }
                for input in inputs {
                    result(&mut machine, input);
                }
            }
            assert!(
                convert(&mut machine, &inputs),
                "{system}: EOC never rose for inputs {inputs:?}"
            );
            let ntc_code = result(&mut machine, NTC_INPUT);
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{system}: CDR0 (PA17) reports the solved NTC voltage"
            );
            assert_eq!(
                result(&mut machine, DIODE_INPUT),
                expected_code(diode_v),
                "{system}: CDR5 (PB1) reports the solved diode voltage"
            );
            assert_eq!(
                result(&mut machine, DIVIDER_INPUT),
                expected_code(divider_v),
                "{system}: CDR9 (PA22) reports the solved divider voltage"
            );
            assert_eq!(
                result(&mut machine, IDLE_INPUT),
                0,
                "{system}: AD1 is unrouted and keeps the 0 mV default"
            );
            assert_eq!(
                machine.bus.read_u32(ADC_ISR).expect("read ISR") & 0xffff,
                0,
                "{system}: reading the CDRs clears the EOC flags"
            );
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: ADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 2048,
            "{system}: the 25 C NTC divider is half scale on the 3.3 V ADVREF"
        );
    }
}

/// PC13 is AD10 on the 100-pin package. The 64-pin SAM4S8B has no PIOC, so
/// the router must refuse the pad there and not alias it onto another input.
#[test]
fn sam4s_pioc_pad_binds_only_on_the_100_pin_package() {
    for (system, has_pioc) in PROFILES {
        let (_machine, session, chip) = bench(system, PIOC_PAD);
        if has_pioc {
            assert_eq!(
                session.binding_errors(),
                &[] as &[RoutingError],
                "{system}: {PIOC_PAD} is AD10"
            );
            continue;
        }
        assert!(
            !chip.analog_pin_table().contains_key(PIOC_PAD),
            "{system}: {PIOC_PAD} must not be published as an ADC input"
        );
        assert_eq!(
            session.binding_errors(),
            &[RoutingError::NoAdcChannel {
                path: signal_path(PIOC_PAD),
                pad: PIOC_PAD.to_ascii_lowercase(),
            }],
            "{system}: the 64-pin package has no {PIOC_PAD}"
        );
    }
}
