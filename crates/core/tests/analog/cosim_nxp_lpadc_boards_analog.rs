// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The i.MX RT595 and RT700 profiles solve the generic NTC divider and
//! Shockley diode decks through their chip descriptor's `analog_pins:` map
//! into the part's `nxp_lpadc` ADC0:
//!
//! | Profile                     | Chip descriptor                | LPADC   |
//! | --------------------------- | ------------------------------ | ------- |
//! | `mimxrt595-evk`             | `mimxrt595s.yaml`              | `rt500` |
//! | `onboarding/imxrt500`       | `onboarding/imxrt500.yaml`     | `rt500` |
//! | `onboarding/mimxrt798s`     | `onboarding/mimxrt798s.yaml`   | `rt700` |
//! | `onboarding/mimxrt700_evk`  | `onboarding/mimxrt700_evk.yaml`| `rt700` |
//!
//! The circuits are the Arduino Uno deck's two netlists with the rail moved
//! from 5 V to the 1.8 V VREFP. On each family the NTC sits on CH0A and the
//! diode on CH0B: both are CMDL.ADCH 0, so only CMDL bit 5 (RT500 ABSEL,
//! RT700 CTYPE 1) tells them apart.
//!
//! The `PADS` tables transcribe the Zephyr hal_nxp MIMXRT595SFFOC and
//! MIMXRT798SGFOB pinctrl.h ADC0 signals, so a map with a missing, extra or
//! swapped pad fails here. The config crate's `chip_analog_pins` gate does
//! not read `configs/chips/onboarding/`.
//!
//! No firmware runs: the test programs the LPADC the way the Zephyr
//! `adc_mcux_lpadc` driver does (CTRL.RST, CFG, on the RT700 the SDK offset
//! and gain calibration handshake, TCTRL0.TCMD, CMDL1/CMDH1, CTRL.ADCEN,
//! SWTRIG) and reads RESFIFO0 through the production `Machine` bus. The RT700
//! conversions use the 16-bit mode (CMDL.MODE), as the SDK lpadc examples
//! for the MIMXRT700-EVK do.

use super::cosim_avr_atmega328p_analog::diode_load_line_voltage;
use super::cosim_teensy41_analog::{board_machine, ntc_resistance_ohms, signal_voltage};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeMap;
use std::path::Path;

struct Family {
    profiles: &'static [&'static str],
    /// (pad, ADC0 input); input 8 + n is CHnB.
    pads: &'static [(&'static str, u8)],
    ntc_pad: &'static str,
    diode_pad: &'static str,
    /// An unrouted ADC pad (CH2A), read as the 0 mV default.
    idle_pad_adch: u32,
    /// A package pad with no ADC function.
    non_adc_pad: &'static str,
    adc0: u64,
    rt700: bool,
}

const RT500: Family = Family {
    profiles: &[
        "configs/systems/mimxrt595-evk.yaml",
        "configs/systems/onboarding/imxrt500.yaml",
    ],
    pads: &[
        ("P0_12", 1),
        ("P0_13", 9),
        ("P0_19", 2),
        ("P0_5", 0),
        ("P0_6", 8),
        ("P4_18", 6),
    ],
    ntc_pad: "P0_5",
    diode_pad: "P0_6",
    idle_pad_adch: 2,
    // The EVK's red LED pad.
    non_adc_pad: "P0_14",
    adc0: 0x4013_A000,
    rt700: false,
};

const RT700: Family = Family {
    profiles: &[
        "configs/systems/onboarding/mimxrt798s.yaml",
        "configs/systems/onboarding/mimxrt700_evk.yaml",
    ],
    pads: &[
        ("PIO10_0", 0),
        ("PIO10_1", 8),
        ("PIO10_12", 4),
        ("PIO10_13", 12),
        ("PIO10_14", 5),
        ("PIO10_2", 1),
        ("PIO10_3", 9),
        ("PIO10_4", 2),
        ("PIO10_5", 10),
    ],
    ntc_pad: "PIO10_0",
    diode_pad: "PIO10_1",
    idle_pad_adch: 2,
    // PIO10_15 carries an ADC0 signal of unknown side and is not mapped.
    non_adc_pad: "PIO10_15",
    adc0: 0x4020_C000,
    rt700: true,
};

const FAMILIES: [&Family; 2] = [&RT500, &RT700];

const DECK: &str = "examples/arduino-uno-io/analog-ntc-diode-system.yaml";

/// VREFP and the rail the decks run from.
const VREF_MV: u32 = 1800;

/// Parked `b .` guest in SRAM.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const CTRL: u64 = 0x10;
const STAT: u64 = 0x14;
const CFG: u64 = 0x20;
const SWTRIG: u64 = 0x34;
const TCTRL0: u64 = 0xa0;
const FCTRL0: u64 = 0xe0;
const GCC0: u64 = 0xf0;
const GCR0: u64 = 0xf8;
const CMDL1: u64 = 0x100;
const CMDH1: u64 = 0x104;
const RESFIFO0: u64 = 0x300;
const CTRL_ADCEN: u32 = 1;
const CTRL_RST: u32 = 1 << 1;
const CTRL_CAL_REQ: u32 = 1 << 3;
const CTRL_CALOFS: u32 = 1 << 4;
const STAT_CAL_RDY: u32 = 1 << 10;
const GCC_RDY: u32 = 1 << 24;
/// RT500 ABSEL, RT700 CTYPE 1: the B side.
const CMDL_B_SIDE: u32 = 1 << 5;
const CMDL_RT700_MODE: u32 = 1 << 7;
const CMDL_RT500_CSCALE: u32 = 1 << 13;
const RESFIFO_VALID: u32 = 1 << 31;

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// floor(mV * 2^bits / 1800), clamped: the RT500 12-bit or RT700 16-bit
/// code. The router hands the converter the solved level rounded to a
/// millivolt.
fn expected_code(family: &Family, volts: f64) -> u32 {
    let bits = if family.rt700 { 16 } else { 12 };
    let millivolts = ((volts * 1000.0).round() as u32).min(VREF_MV);
    ((millivolts << bits) / VREF_MV).min((1 << bits) - 1)
}

/// Load one profile, overlay the Arduino deck's `cosim_models` on a 1.8 V
/// rail with the NTC on the family's CH0A pad and the diode on `diode_pad`,
/// and build the machine and co-simulation.
fn bench(
    family: &Family,
    system: &str,
    diode_pad: &str,
) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the profile");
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
            "ntc_divider" => ("v_sense", family.ntc_pad),
            "diode_load_line" => ("v_diode", diode_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the chip descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// The RT700 SDK init after `LPADC_Init`: `LPADC_DoOffsetCalibration`
/// (CTRL.CALOFS, poll STAT.CAL_RDY), then `LPADC_PrepareAutoCalibration`
/// (CTRL.CAL_REQ) and `LPADC_FinishAutoCalibration` (poll GCC0/1.RDY, set
/// GCR0/1.RDY, poll STAT.CAL_RDY). A poll that never sees its bit would hang
/// the driver; here it fails the test.
fn rt700_calibrate(bus: &mut impl Bus, adc0: u64) {
    let ctrl = bus.read_u32(adc0 + CTRL).expect("read CTRL");
    bus.write_u32(adc0 + CTRL, ctrl | CTRL_CALOFS)
        .expect("CTRL.CALOFS");
    let stat = bus.read_u32(adc0 + STAT).expect("read STAT");
    assert_ne!(stat & STAT_CAL_RDY, 0, "offset calibration completes");
    bus.write_u32(adc0 + CTRL, ctrl | CTRL_CAL_REQ)
        .expect("CTRL.CAL_REQ");
    for n in 0..2 {
        let gcc = bus.read_u32(adc0 + GCC0 + 4 * n).expect("read GCC");
        assert_ne!(gcc & GCC_RDY, 0, "GCC{n}.RDY");
        bus.write_u32(adc0 + GCR0 + 4 * n, GCC_RDY)
            .expect("GCR.RDY");
    }
    let stat = bus.read_u32(adc0 + STAT).expect("read STAT");
    assert_ne!(stat & STAT_CAL_RDY, 0, "gain calibration completes");
}

/// One software-triggered conversion of CMDL.ADCH `adch` on side `b`;
/// returns the RESFIFO0 code, or None when no result arrives.
fn convert(machine: &mut Machine<CortexM>, family: &Family, adch: u32, b: bool) -> Option<u32> {
    let adc0 = family.adc0;
    let bus = &mut machine.bus;
    bus.write_u32(adc0 + CTRL, CTRL_RST).expect("CTRL.RST");
    bus.write_u32(adc0 + CTRL, 0).expect("release CTRL.RST");
    // REFSEL 1 (option 2: Zephyr's lpadc0 `voltage-ref = <1>`), PWREN.
    bus.write_u32(adc0 + CFG, (1 << 28) | (1 << 6))
        .expect("write CFG");
    if family.rt700 {
        bus.write_u32(adc0 + CTRL, CTRL_ADCEN).expect("CTRL.ADCEN");
        rt700_calibrate(bus, adc0);
    }
    bus.write_u32(adc0 + TCTRL0, 1 << 24)
        .expect("TCTRL0.TCMD = 1");
    let side = if b { CMDL_B_SIDE } else { 0 };
    let mode = if family.rt700 {
        CMDL_RT700_MODE
    } else {
        CMDL_RT500_CSCALE
    };
    bus.write_u32(adc0 + CMDL1, mode | side | adch)
        .expect("write CMDL1");
    // STS 3 (11.5 ADCK), no averaging.
    bus.write_u32(adc0 + CMDH1, 3 << 8).expect("write CMDH1");
    bus.write_u32(adc0 + CTRL, CTRL_ADCEN).expect("CTRL.ADCEN");
    bus.write_u32(adc0 + SWTRIG, 1).expect("SWTRIG0");
    // ceil((23 + 26) / 2) = 25 CPU cycles.
    for _ in 0..200 {
        if machine.bus.read_u32(adc0 + FCTRL0).expect("read FCTRL0") & 0x1f != 0 {
            let word = machine
                .bus
                .read_u32(adc0 + RESFIFO0)
                .expect("read RESFIFO0");
            assert_ne!(word & RESFIFO_VALID, 0, "VALID");
            assert_eq!((word >> 24) & 0xf, 1, "CMDSRC 1");
            let data = word & 0xffff;
            return Some(if family.rt700 { data } else { data >> 3 });
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    None
}

#[test]
fn lpadc_analog_pins_are_the_package_adc0_pads() {
    for family in FAMILIES {
        let expected: BTreeMap<&str, (&str, u8)> = family
            .pads
            .iter()
            .map(|(pad, input)| (*pad, ("adc0", *input)))
            .collect();
        for system in family.profiles {
            let (_machine, _session, chip) = bench(family, system, family.diode_pad);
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
}

#[test]
fn lpadc_ntc_and_diode_reach_adc0_end_to_end() {
    for family in FAMILIES {
        for system in family.profiles {
            ntc_and_diode_end_to_end(family, system);
        }
    }
}

fn ntc_and_diode_end_to_end(family: &Family, system: &str) {
    let (mut machine, mut session, _chip) = bench(family, system, family.diode_pad);
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "{system}: the netlists must resolve through the CH0A and CH0B pads"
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

        let ntc_v = signal_voltage(&session, &signal_path(family.ntc_pad));
        let expected_ntc_v = supply_v * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "{system}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, &signal_path(family.diode_pad));
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "{system}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );

        let ntc_code = convert(&mut machine, family, 0, false).expect("CH0A conversion");
        assert_eq!(
            ntc_code,
            expected_code(family, ntc_v),
            "{system}: CH0A ({}) reports the solved NTC voltage",
            family.ntc_pad
        );
        assert_eq!(
            convert(&mut machine, family, 0, true),
            Some(expected_code(family, diode_v)),
            "{system}: CH0B ({}) reports the solved diode voltage",
            family.diode_pad
        );
        assert_eq!(
            convert(&mut machine, family, family.idle_pad_adch, false),
            Some(0),
            "{system}: CH2A is unrouted and keeps the 0 mV default"
        );
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "{system}: ADC codes track the NTC temperature: {samples:?}"
    );
    assert_eq!(
        samples[1].1,
        expected_code(family, supply_v / 2.0),
        "{system}: the 25 C NTC divider is half scale on the 1.8 V VREFP"
    );
}

/// A pad with no mapped ADC function must be refused, not aliased onto
/// another input.
#[test]
fn lpadc_non_adc_pad_is_refused() {
    for family in FAMILIES {
        for system in family.profiles {
            let pad = family.non_adc_pad;
            let (_machine, session, chip) = bench(family, system, pad);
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
                "{system}: {pad} has no mapped ADC function"
            );
        }
    }
}
