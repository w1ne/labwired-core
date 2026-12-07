// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The two SAM E70 profiles solve the generic NTC divider, Shockley diode and
//! plain divider through their chip descriptor's `analog_pins:` map into the
//! part's two `sam_afec` converters:
//!
//! | Profile            | Chip descriptor            |
//! | ------------------ | -------------------------- |
//! | `sam-e70-xplained` | `same70q21b.yaml`          |
//! | `sam_e70`          | `onboarding/sam_e70.yaml`  |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pad each one names differs: PD30 (AFE0_AD0), PB1 (AFE1_AD0) and PE0
//! (AFE1_AD11). Input 11 is a pad on AFEC1 but the temperature sensor on
//! AFEC0, so the deck also proves the router keeps the two converters apart.
//!
//! This file transcribes the SAME70_DFP `pio/same70q21b.h`
//! `PIN_PxnnX1_AFECk_ADn` table, so a map with a missing, extra or swapped pad
//! fails here (the config crate's `chip_analog_pins` gate does not read
//! `configs/chips/onboarding/`).
//!
//! No firmware runs: the test writes PMC_PCER0/1 and the AFEC registers the
//! way Zephyr's `adc_sam_afec` driver does (MR, COCR = 512 per channel, ACR
//! PGA0EN|PGA1EN, CHER, CR.START, CSELR) and reads ISR and CDR through the
//! production `Machine` bus.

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

const PROFILES: [&str; 2] = [
    "configs/systems/sam-e70-xplained.yaml",
    "configs/systems/onboarding/sam_e70.yaml",
];

/// Parked `b .` guest in SRAM (0x2040_0000).
const SPIN_PC: u32 = 0x2040_0100;
const STACK_TOP: u32 = 0x2040_4000;

const PMC_PCER0: u64 = 0x400E_0610;
const PMC_PCER1: u64 = 0x400E_0700;
const PMC_MCKR: u64 = 0x400E_0630;
/// PMC_MCKR.MDIV = 1: MCK = CPU clock / 2.
const MCKR_MDIV_2: u32 = 1 << 8;
/// AFEC0 is PMC id 29 (PCER0 bit 29), AFEC1 is id 40 (PCER1 bit 8).
const AFEC0: Afec = Afec {
    base: 0x4003_C000,
    pcer: PMC_PCER0,
    pcer_bit: 29,
};
const AFEC1: Afec = Afec {
    base: 0x4006_4000,
    pcer: PMC_PCER1,
    pcer_bit: 8,
};

const CR: u64 = 0x00;
const MR: u64 = 0x04;
const CHER: u64 = 0x14;
const ISR: u64 = 0x30;
const CSELR: u64 = 0x64;
const CDR: u64 = 0x68;
const COCR: u64 = 0x6C;
const ACR: u64 = 0x94;
const CR_START: u32 = 1 << 1;
/// MR.ONE | PRESCAL = 1: fAFE = MCK / 2, 46 CPU cycles per channel while
/// MCK is the CPU clock (PMC_MCKR.MDIV = 0, the reset value).
const MR_ONE_PRESCAL_1: u32 = (1 << 23) | (1 << 8);
/// PGA0EN | PGA1EN | IBCTL = 1, as Zephyr writes it.
const ACR_PGAS: u32 = (1 << 8) | (1 << 3) | (1 << 2);

#[derive(Clone, Copy)]
struct Afec {
    base: u64,
    pcer: u64,
    pcer_bit: u32,
}

/// SAME70_DFP 4.13.292 `pio/same70q21b.h`: pad -> (converter, ADn input).
const AFEC_PADS: [(&str, &str, u8); 23] = [
    ("PD30", "afec0", 0),
    ("PA21", "afec0", 1),
    ("PB3", "afec0", 2),
    ("PE5", "afec0", 3),
    ("PE4", "afec0", 4),
    ("PB2", "afec0", 5),
    ("PA17", "afec0", 6),
    ("PA18", "afec0", 7),
    ("PA19", "afec0", 8),
    ("PA20", "afec0", 9),
    ("PB0", "afec0", 10),
    ("PB1", "afec1", 0),
    ("PC13", "afec1", 1),
    ("PC15", "afec1", 2),
    ("PC12", "afec1", 3),
    ("PC29", "afec1", 4),
    ("PC30", "afec1", 5),
    ("PC31", "afec1", 6),
    ("PC26", "afec1", 7),
    ("PC27", "afec1", 8),
    ("PC0", "afec1", 9),
    ("PE3", "afec1", 10),
    ("PE0", "afec1", 11),
];

const NTC_PAD: &str = "PD30";
const DIODE_PAD: &str = "PB1";
const DIVIDER_PAD: &str = "PE0";
/// (converter, inputs to convert): AFEC0 AD0 (NTC) + AD1 (idle), AFEC1 AD0
/// (diode) + AD11 (divider).
const AFEC0_INPUTS: [u8; 2] = [0, 1];
const AFEC1_INPUTS: [u8; 2] = [0, 11];

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// DS60001527J 51.7.4.2 / Table 51-11 (gain 1, AOFF 512) on a 3.3 V VREFP:
/// round(mV * 4096 / 3300) - 1, clamped. The router hands the converter the
/// solved level rounded to a millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = (volts * 1000.0).round() as u32;
    ((millivolts * 4096 + 1650) / 3300)
        .saturating_sub(1)
        .min(4095)
}

fn bench(system: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the SAM E70 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", NTC_PAD),
            "diode_load_line" => ("v_diode", DIODE_PAD),
            "a12_divider" => ("v_a12", DIVIDER_PAD),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let mut chip = ChipDescriptor::from_file(&chip_path).expect("load the SAM E70 descriptor");
    // The onboarding descriptor's declarative CHIPID names a file relative
    // to its own directory, and only `configs/chips/*.yaml` paths are
    // embedded.
    for peripheral in &mut chip.peripherals {
        if let Some(serde_yaml::Value::String(path)) = peripheral.config.get_mut("path") {
            if path.starts_with("../../") {
                *path = chip_path
                    .parent()
                    .unwrap()
                    .join(&*path)
                    .to_string_lossy()
                    .into_owned();
            }
        }
    }

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// Zephyr `adc_sam_afec` init: MR, AOFF 512 on every channel, both PGAs.
fn init(machine: &mut Machine<CortexM>, afec: Afec) {
    let bus = &mut machine.bus;
    bus.write_u32(afec.base + MR, MR_ONE_PRESCAL_1)
        .expect("write MR");
    for channel in 0..12 {
        bus.write_u32(afec.base + CSELR, channel)
            .expect("write CSELR");
        bus.write_u32(afec.base + COCR, 512).expect("write COCR");
    }
    bus.write_u32(afec.base + ACR, ACR_PGAS).expect("write ACR");
}

/// Start one sequence on each converter and step the guest until every EOC
/// flag is up. Returns false when the flags never rise.
fn convert(machine: &mut Machine<CortexM>) -> bool {
    let mut masks = Vec::new();
    for (afec, inputs) in [(AFEC0, &AFEC0_INPUTS[..]), (AFEC1, &AFEC1_INPUTS[..])] {
        let mask = inputs.iter().fold(0u32, |mask, input| mask | (1 << input));
        machine
            .bus
            .write_u32(afec.base + CHER, mask)
            .expect("write CHER");
        machine
            .bus
            .write_u32(afec.base + CR, CR_START)
            .expect("write CR");
        masks.push((afec, mask));
    }
    // 23 AFE clocks at MCK / 2 is 46 CPU cycles per channel.
    for _ in 0..400 {
        if masks.iter().all(|(afec, mask)| {
            machine.bus.read_u32(afec.base + ISR).expect("read ISR") & mask == *mask
        }) {
            return true;
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    false
}

fn result(machine: &mut Machine<CortexM>, afec: Afec, input: u8) -> u32 {
    let bus = &mut machine.bus;
    bus.write_u32(afec.base + CSELR, u32::from(input))
        .expect("write CSELR");
    bus.read_u32(afec.base + CDR).expect("read CDR")
}

#[test]
fn same70_analog_pins_are_the_afec_pads() {
    for system in PROFILES {
        let (_machine, _session, chip) = bench(system);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = AFEC_PADS
            .iter()
            .map(|(pad, afec, input)| (*pad, (*afec, *input)))
            .collect();
        assert_eq!(mapped, expected, "{system}: analog_pins is the AFE pad set");
    }
}

#[test]
fn same70_ntc_diode_divider_reach_both_afecs_end_to_end() {
    for system in PROFILES {
        let (mut machine, mut session, _chip) = bench(system);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through PD30, PB1 and PE0"
        );
        init(&mut machine, AFEC0);
        init(&mut machine, AFEC1);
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
                // Both PMC_PCSR gate bits are clear after reset: neither
                // sequence may advance until firmware enables the clocks.
                assert!(
                    !convert(&mut machine),
                    "{system}: the AFECs convert with their peripheral clocks off"
                );
                for afec in [AFEC0, AFEC1] {
                    machine
                        .bus
                        .write_u32(afec.pcer, 1 << afec.pcer_bit)
                        .expect("enable the AFEC peripheral clock");
                }
                // The held sequences now complete; discard their results.
                for _ in 0..400 {
                    machine.run(Some(1)).expect("advance the guest one cycle");
                }
                for input in AFEC0_INPUTS {
                    result(&mut machine, AFEC0, input);
                }
                for input in AFEC1_INPUTS {
                    result(&mut machine, AFEC1, input);
                }
            }
            assert!(convert(&mut machine), "{system}: EOC never rose");
            let ntc_code = result(&mut machine, AFEC0, 0);
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{system}: AFEC0 CDR0 (PD30) reports the solved NTC voltage"
            );
            assert_eq!(
                result(&mut machine, AFEC0, 1),
                0,
                "{system}: AFE0_AD1 is unrouted and keeps the 0 mV default"
            );
            assert_eq!(
                result(&mut machine, AFEC1, 0),
                expected_code(diode_v),
                "{system}: AFEC1 CDR0 (PB1) reports the solved diode voltage"
            );
            assert_eq!(
                result(&mut machine, AFEC1, 11),
                expected_code(divider_v),
                "{system}: AFEC1 CDR11 (PE0) reports the solved divider voltage"
            );
            for afec in [AFEC0, AFEC1] {
                assert_eq!(
                    machine.bus.read_u32(afec.base + ISR).expect("read ISR") & 0xfff,
                    0,
                    "{system}: reading the CDRs clears the EOC flags"
                );
            }
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: AFEC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 2047,
            "{system}: the 25 C NTC divider is Table 51-11 mid scale on 3.3 V VREFP"
        );
        // MCK = CPU / 2 doubles the 23 AFE clocks to 92 CPU cycles.
        machine
            .bus
            .write_u32(PMC_MCKR, MCKR_MDIV_2)
            .expect("write PMC_MCKR");
        machine
            .bus
            .write_u32(AFEC1.base + CHER, 1)
            .expect("write CHER");
        machine
            .bus
            .write_u32(AFEC1.base + CR, CR_START)
            .expect("write CR");
        let mut cycles = 0;
        while machine.bus.read_u32(AFEC1.base + ISR).expect("read ISR") & 1 == 0 {
            machine.run(Some(1)).expect("advance the guest one cycle");
            cycles += 1;
            assert!(cycles < 400, "{system}: EOC0 never rose with MDIV = 1");
        }
        assert!(
            (90..100).contains(&cycles),
            "{system}: one channel at MCK = CPU / 2 took {cycles} CPU cycles, not ~92"
        );
        // AFEC0 input 11 is the temperature sensor, not a pad.
        assert!(
            machine.bus.write_u32(AFEC0.base + CHER, 1 << 11).is_err(),
            "{system}: AFEC0 must refuse the sensor channel"
        );
    }
}
