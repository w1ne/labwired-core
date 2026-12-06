// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The i.MX RT595 profiles solve the generic NTC divider and Shockley diode
//! decks through their chip descriptor's `analog_pins:` map into the part's
//! `nxp_lpadc` ADC0:
//!
//! | Profile                 | Chip descriptor             |
//! | ----------------------- | --------------------------- |
//! | `mimxrt595-evk`         | `mimxrt595s.yaml`           |
//! | `onboarding/imxrt500`   | `onboarding/imxrt500.yaml`  |
//!
//! The circuits are the Arduino Uno deck's two netlists with the rail moved
//! from 5 V to the EVK's 1.8 V VREFP. The NTC sits on P0_5 (CH0A) and the
//! diode on P0_6 (CH0B): both are CMDL.ADCH 0, so only CMDL.ABSEL tells
//! them apart.
//!
//! This file transcribes the Zephyr hal_nxp MIMXRT595SFFOC-pinctrl.h ADC0
//! signals, so a map with a missing, extra or swapped pad fails here. The
//! config crate's `chip_analog_pins` gate does not read
//! `configs/chips/onboarding/`.
//!
//! No firmware runs: the test programs the LPADC the way the Zephyr
//! `adc_mcux_lpadc` driver does (CTRL.RST, CFG, TCTRL0.TCMD, CMDL1/CMDH1,
//! CTRL.ADCEN, SWTRIG) and reads RESFIFO0 through the production `Machine`
//! bus.

use super::cosim_avr_atmega328p_analog::diode_load_line_voltage;
use super::cosim_teensy41_analog::{board_machine, ntc_resistance_ohms, signal_voltage};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeMap;
use std::path::Path;

const PROFILES: [&str; 2] = [
    "configs/systems/mimxrt595-evk.yaml",
    "configs/systems/onboarding/imxrt500.yaml",
];
const DECK: &str = "examples/arduino-uno-io/analog-ntc-diode-system.yaml";

/// (pad, ADC0 input) of MIMXRT595SFFOC-pinctrl.h; input 8 + n is CHnB.
const PADS: [(&str, u8); 6] = [
    ("P0_12", 1),
    ("P0_13", 9),
    ("P0_19", 2),
    ("P0_5", 0),
    ("P0_6", 8),
    ("P4_18", 6),
];
const NTC_PAD: &str = "P0_5";
const DIODE_PAD: &str = "P0_6";

/// The EVK's VREFP and the rail the decks run from.
const VREF_MV: u32 = 1800;
const ADC0: u64 = 0x4013_A000;

/// Parked `b .` guest in SRAM.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const CTRL: u64 = 0x10;
const CFG: u64 = 0x20;
const SWTRIG: u64 = 0x34;
const TCTRL0: u64 = 0xa0;
const FCTRL0: u64 = 0xe0;
const CMDL1: u64 = 0x100;
const CMDH1: u64 = 0x104;
const RESFIFO0: u64 = 0x300;
const CTRL_ADCEN: u32 = 1;
const CTRL_RST: u32 = 1 << 1;
const CMDL_ABSEL: u32 = 1 << 5;
const CMDL_CSCALE: u32 = 1 << 13;
const RESFIFO_VALID: u32 = 1 << 31;

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// floor(mV * 4096 / 1800), clamped: the 12-bit code. The router hands the
/// converter the solved level rounded to a millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u32).min(VREF_MV);
    (millivolts * 4096 / VREF_MV).min(4095)
}

/// Load one profile, overlay the Arduino deck's `cosim_models` on a 1.8 V
/// rail with the NTC on P0_5 and the diode on `diode_pad`, and build the
/// machine and co-simulation.
fn bench(system: &str, diode_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the RT595 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    let supply_v = f64::from(VREF_MV) / 1000.0;
    for model in &mut profile.cosim_models {
        let netlist = model.config["netlist_text"].as_str().unwrap();
        assert_eq!(netlist.matches(" dc 5.0").count(), 1, "{} rail", model.id);
        let netlist = netlist.replace(" dc 5.0", &format!(" dc {supply_v}"));
        model
            .config
            .insert("netlist_text".into(), netlist.as_str().into());
        model.config.insert("vdd".into(), supply_v.into());
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", NTC_PAD),
            "diode_load_line" => ("v_diode", diode_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the RT595 descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// One software-triggered conversion of CMDL.ADCH `adch` on side `b`;
/// returns the RESFIFO0 word, or None when no result arrives.
fn convert(machine: &mut Machine<CortexM>, adch: u32, b: bool) -> Option<u32> {
    let bus = &mut machine.bus;
    bus.write_u32(ADC0 + CTRL, CTRL_RST).expect("CTRL.RST");
    bus.write_u32(ADC0 + CTRL, 0).expect("release CTRL.RST");
    // REFSEL 1 (option 2: Zephyr's lpadc0 `voltage-ref = <1>`), PWREN.
    bus.write_u32(ADC0 + CFG, (1 << 28) | (1 << 6))
        .expect("write CFG");
    bus.write_u32(ADC0 + TCTRL0, 1 << 24)
        .expect("TCTRL0.TCMD = 1");
    let side = if b { CMDL_ABSEL } else { 0 };
    bus.write_u32(ADC0 + CMDL1, CMDL_CSCALE | side | adch)
        .expect("write CMDL1");
    // STS 3 (11.5 ADCK), no averaging.
    bus.write_u32(ADC0 + CMDH1, 3 << 8).expect("write CMDH1");
    bus.write_u32(ADC0 + CTRL, CTRL_ADCEN).expect("CTRL.ADCEN");
    bus.write_u32(ADC0 + SWTRIG, 1).expect("SWTRIG0");
    // ceil((23 + 26) / 2) = 25 CPU cycles.
    for _ in 0..200 {
        if machine.bus.read_u32(ADC0 + FCTRL0).expect("read FCTRL0") & 0x1f != 0 {
            let word = machine
                .bus
                .read_u32(ADC0 + RESFIFO0)
                .expect("read RESFIFO0");
            assert_ne!(word & RESFIFO_VALID, 0, "VALID");
            assert_eq!((word >> 24) & 0xf, 1, "CMDSRC 1");
            return Some((word & 0xffff) >> 3);
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    None
}

#[test]
fn rt595_analog_pins_are_the_ffoc_adc0_pads() {
    let expected: BTreeMap<&str, (&str, u8)> = PADS
        .iter()
        .map(|(pad, input)| (*pad, ("adc0", *input)))
        .collect();
    for system in PROFILES {
        let (_machine, _session, chip) = bench(system, DIODE_PAD);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        assert_eq!(
            mapped, expected,
            "{system}: analog_pins is the ADC0 pad set"
        );
    }
}

#[test]
fn rt595_ntc_and_diode_reach_lpadc_end_to_end() {
    for system in PROFILES {
        let (mut machine, mut session, _chip) = bench(system, DIODE_PAD);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through P0_5 and P0_6"
        );
        let supply_v = f64::from(VREF_MV) / 1000.0;
        let expected_diode_v = diode_load_line_voltage(supply_v);
        let mut samples = Vec::new();
        let mut cycles = 0;

        for temperature_c in [-20.0_f64, 25.0, 85.0] {
            session
                .set_signal_number("ui.ntc.temperature_c", temperature_c)
                .expect("set generic NTC temperature");
            cycles += session.cycles_until_boundary(cycles);
            let (steps, errors) = session
                .advance_to(cycles, &mut machine.bus)
                .expect("solve and route both analog netlists");
            assert_eq!(steps.len(), 2, "{system}: both netlists step");
            assert!(errors.is_empty(), "{system}: route errors: {errors:?}");

            let ntc_v = signal_voltage(&session, &signal_path(NTC_PAD));
            let expected_ntc_v =
                supply_v * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{system}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&session, &signal_path(DIODE_PAD));
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{system}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
            );

            let ntc_code = convert(&mut machine, 0, false).expect("CH0A conversion");
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{system}: CH0A (P0_5) reports the solved NTC voltage"
            );
            assert_eq!(
                convert(&mut machine, 0, true),
                Some(expected_code(diode_v)),
                "{system}: CH0B (P0_6) reports the solved diode voltage"
            );
            assert_eq!(
                convert(&mut machine, 2, false),
                Some(0),
                "{system}: CH2A (P0_19) is unrouted and keeps the 0 mV default"
            );
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: ADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 2048,
            "{system}: the 25 C NTC divider is half scale on the 1.8 V VREFP"
        );
    }
}

/// A pad with no ADC function on the package must be refused, not aliased
/// onto another input.
#[test]
fn rt595_non_adc_pad_is_refused() {
    for system in PROFILES {
        // P0_14 is the EVK's red LED pad.
        let pad = "P0_14";
        let (_machine, session, chip) = bench(system, pad);
        assert!(
            !chip.analog_pin_table().contains_key(pad),
            "{system}: {pad} must not be published as an ADC input"
        );
        assert_eq!(
            session.binding_errors(),
            &[RoutingError::NoAdcChannel {
                path: signal_path(pad),
                pad: pad.to_ascii_lowercase(),
            }],
            "{system}: {pad} has no ADC function"
        );
    }
}
