// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Nine EFM32/EFR32 Series-1 profiles solve the generic NTC divider, Shockley
//! diode and plain divider through their chip descriptor's `analog_pins:`
//! map into the part's `efm32s1_adc` (ADC0), over the APORT:
//!
//! | Profile     | Chip descriptor                      | Family | ADC0 pads |
//! | ----------- | ------------------------------------ | ------ | --------- |
//! | `efr32mg1`  | `onboarding/efr32mg1.yaml`           | `xg1`  | 31 (QFN48) |
//! | `sltb001a`  | `onboarding/sltb001a.yaml` (MG1)     | `xg1`  | 31 (QFN48) |
//! | `efr32mg12` | `onboarding/efr32mg12.yaml`          | `xg12` | 28 (QFN48) |
//! | `sltb004a`  | `onboarding/sltb004a.yaml` (MG12)    | `xg12` | 28        |
//! | `brd4162a`  | `onboarding/brd4162a.yaml` (MG12)    | `xg12` | 28        |
//! | `efm32pg12` | `onboarding/efm32pg12.yaml`          | `xg12` | 33 (QFN48) |
//! | `efm32jg12` | `onboarding/efm32jg12.yaml`          | `xg12` | 33 (QFN48) |
//! | `efm32pg1`  | `onboarding/efm32pg1.yaml`           | `xg1`  | 32 (QFN48) |
//! | `efm32jg1`  | `onboarding/efm32jg1.yaml`           | `xg1`  | 32 (QFN48) |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged; only
//! the pads differ: the NTC on PA0 (APORT3XCH8), the diode on PD14
//! (APORT3XCH6) and the divider on PF7 (APORT1YCH23), so the deck crosses
//! both APORT bus groups and both X and Y buses.
//!
//! The expected pad table is the data sheets' ADC0 APORT client map
//! (EFR32MG1 Rev. 0.9 Table 6.6, EFR32MG12 Rev. 0.5 Table 6.12, EFM32PG12
//! Rev. 1.2 and EFM32JG12 Rev. 1.3 Table 6.7, EFM32PG1 and EFM32JG1 Rev. 1.2
//! Table 6.10) restricted
//! to the package's GPIO pinout, written here as the rows the data sheet
//! prints, so a missing, extra or renumbered pad fails. Each converted pad
//! is read through both buses that reach it (APORT1 and APORT2, or APORT3
//! and APORT4): one bus alone would not prove the bus-group numbering.
//!
//! No firmware runs: the test writes ADC0_SINGLECTRL and ADC0_CMD and reads
//! ADC0_STATUS and ADC0_SINGLEDATA through the production `Machine` bus.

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

/// APORT bus group: APORT1/2 (buses A, B) or APORT3/4 (buses C, D).
#[derive(Clone, Copy, Debug)]
enum Group {
    Ab,
    Cd,
}

struct Board {
    system: &'static str,
    family: &'static str,
    /// The device header's ADC0_IRQn.
    irq: u32,
    /// The ADC0 APORT pads: (pad, bus group, CH).
    pads: &'static [(&'static str, Group, u32)],
}

/// The EFR32MG1 QFN48 ADC0 rows: PA0..PA5 at APORT3/4 CH8..13, PB11..PB15
/// at CH27..31, PC6..PC11 at APORT1/2 CH6..11, PD10..PD15 at APORT3/4
/// CH2..7, PF0..PF7 at APORT1/2 CH16..23.
const MG1_QFN48: &[(&str, Group, u32)] = &[
    ("PA0", Group::Cd, 8),
    ("PA1", Group::Cd, 9),
    ("PA2", Group::Cd, 10),
    ("PA3", Group::Cd, 11),
    ("PA4", Group::Cd, 12),
    ("PA5", Group::Cd, 13),
    ("PB11", Group::Cd, 27),
    ("PB12", Group::Cd, 28),
    ("PB13", Group::Cd, 29),
    ("PB14", Group::Cd, 30),
    ("PB15", Group::Cd, 31),
    ("PC6", Group::Ab, 6),
    ("PC7", Group::Ab, 7),
    ("PC8", Group::Ab, 8),
    ("PC9", Group::Ab, 9),
    ("PC10", Group::Ab, 10),
    ("PC11", Group::Ab, 11),
    ("PD10", Group::Cd, 2),
    ("PD11", Group::Cd, 3),
    ("PD12", Group::Cd, 4),
    ("PD13", Group::Cd, 5),
    ("PD14", Group::Cd, 6),
    ("PD15", Group::Cd, 7),
    ("PF0", Group::Ab, 16),
    ("PF1", Group::Ab, 17),
    ("PF2", Group::Ab, 18),
    ("PF3", Group::Ab, 19),
    ("PF4", Group::Ab, 20),
    ("PF5", Group::Ab, 21),
    ("PF6", Group::Ab, 22),
    ("PF7", Group::Ab, 23),
];

/// The 28-GPIO EFR32MG12 QFN48 (P433): as MG1 without PD10..PD12.
const MG12_QFN48: &[(&str, Group, u32)] = &[
    ("PA0", Group::Cd, 8),
    ("PA1", Group::Cd, 9),
    ("PA2", Group::Cd, 10),
    ("PA3", Group::Cd, 11),
    ("PA4", Group::Cd, 12),
    ("PA5", Group::Cd, 13),
    ("PB11", Group::Cd, 27),
    ("PB12", Group::Cd, 28),
    ("PB13", Group::Cd, 29),
    ("PB14", Group::Cd, 30),
    ("PB15", Group::Cd, 31),
    ("PC6", Group::Ab, 6),
    ("PC7", Group::Ab, 7),
    ("PC8", Group::Ab, 8),
    ("PC9", Group::Ab, 9),
    ("PC10", Group::Ab, 10),
    ("PC11", Group::Ab, 11),
    ("PD13", Group::Cd, 5),
    ("PD14", Group::Cd, 6),
    ("PD15", Group::Cd, 7),
    ("PF0", Group::Ab, 16),
    ("PF1", Group::Ab, 17),
    ("PF2", Group::Ab, 18),
    ("PF3", Group::Ab, 19),
    ("PF4", Group::Ab, 20),
    ("PF5", Group::Ab, 21),
    ("PF6", Group::Ab, 22),
    ("PF7", Group::Ab, 23),
];

/// The EFM32PG12B5xx QFN48: as MG1 plus PD8 and PD9 at APORT3/4 CH0..1.
const PG12_QFN48: &[(&str, Group, u32)] = &[
    ("PA0", Group::Cd, 8),
    ("PA1", Group::Cd, 9),
    ("PA2", Group::Cd, 10),
    ("PA3", Group::Cd, 11),
    ("PA4", Group::Cd, 12),
    ("PA5", Group::Cd, 13),
    ("PB11", Group::Cd, 27),
    ("PB12", Group::Cd, 28),
    ("PB13", Group::Cd, 29),
    ("PB14", Group::Cd, 30),
    ("PB15", Group::Cd, 31),
    ("PC6", Group::Ab, 6),
    ("PC7", Group::Ab, 7),
    ("PC8", Group::Ab, 8),
    ("PC9", Group::Ab, 9),
    ("PC10", Group::Ab, 10),
    ("PC11", Group::Ab, 11),
    ("PD8", Group::Cd, 0),
    ("PD9", Group::Cd, 1),
    ("PD10", Group::Cd, 2),
    ("PD11", Group::Cd, 3),
    ("PD12", Group::Cd, 4),
    ("PD13", Group::Cd, 5),
    ("PD14", Group::Cd, 6),
    ("PD15", Group::Cd, 7),
    ("PF0", Group::Ab, 16),
    ("PF1", Group::Ab, 17),
    ("PF2", Group::Ab, 18),
    ("PF3", Group::Ab, 19),
    ("PF4", Group::Ab, 20),
    ("PF5", Group::Ab, 21),
    ("PF6", Group::Ab, 22),
    ("PF7", Group::Ab, 23),
];

/// The EFM32PG1 / EFM32JG1 QFN48: as PG12 without PD8 (Table 6.2 bonds
/// PD9..PD15 only).
const PG1_QFN48: &[(&str, Group, u32)] = &[
    ("PA0", Group::Cd, 8),
    ("PA1", Group::Cd, 9),
    ("PA2", Group::Cd, 10),
    ("PA3", Group::Cd, 11),
    ("PA4", Group::Cd, 12),
    ("PA5", Group::Cd, 13),
    ("PB11", Group::Cd, 27),
    ("PB12", Group::Cd, 28),
    ("PB13", Group::Cd, 29),
    ("PB14", Group::Cd, 30),
    ("PB15", Group::Cd, 31),
    ("PC6", Group::Ab, 6),
    ("PC7", Group::Ab, 7),
    ("PC8", Group::Ab, 8),
    ("PC9", Group::Ab, 9),
    ("PC10", Group::Ab, 10),
    ("PC11", Group::Ab, 11),
    ("PD9", Group::Cd, 1),
    ("PD10", Group::Cd, 2),
    ("PD11", Group::Cd, 3),
    ("PD12", Group::Cd, 4),
    ("PD13", Group::Cd, 5),
    ("PD14", Group::Cd, 6),
    ("PD15", Group::Cd, 7),
    ("PF0", Group::Ab, 16),
    ("PF1", Group::Ab, 17),
    ("PF2", Group::Ab, 18),
    ("PF3", Group::Ab, 19),
    ("PF4", Group::Ab, 20),
    ("PF5", Group::Ab, 21),
    ("PF6", Group::Ab, 22),
    ("PF7", Group::Ab, 23),
];

const fn mg1(system: &'static str) -> Board {
    Board {
        system,
        family: "xg1",
        irq: 14,
        pads: MG1_QFN48,
    }
}

const fn mg12(system: &'static str) -> Board {
    Board {
        system,
        family: "xg12",
        irq: 15,
        pads: MG12_QFN48,
    }
}

const BOARDS: [Board; 9] = [
    mg1("configs/systems/onboarding/efr32mg1.yaml"),
    mg1("configs/systems/onboarding/sltb001a.yaml"),
    mg12("configs/systems/onboarding/efr32mg12.yaml"),
    mg12("configs/systems/onboarding/sltb004a.yaml"),
    mg12("configs/systems/onboarding/brd4162a.yaml"),
    Board {
        system: "configs/systems/onboarding/efm32pg12.yaml",
        family: "xg12",
        irq: 15,
        pads: PG12_QFN48,
    },
    // EFM32JG12: its Table 6.7 and QFN48 Table 6.2 match the PG12 rows.
    Board {
        system: "configs/systems/onboarding/efm32jg12.yaml",
        family: "xg12",
        irq: 15,
        pads: PG12_QFN48,
    },
    Board {
        system: "configs/systems/onboarding/efm32pg1.yaml",
        family: "xg1",
        irq: 14,
        pads: PG1_QFN48,
    },
    Board {
        system: "configs/systems/onboarding/efm32jg1.yaml",
        family: "xg1",
        irq: 14,
        pads: PG1_QFN48,
    },
];

/// Parked `b .` guest in SRAM (0x2000_0000).
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const ADC0_BASE: u64 = 0x4000_2000;
const ADC_CMD: u64 = ADC0_BASE + 0x08;
const ADC_STATUS: u64 = ADC0_BASE + 0x0c;
const ADC_SINGLECTRL: u64 = ADC0_BASE + 0x10;
const ADC_IF: u64 = ADC0_BASE + 0x38;
const ADC_SINGLEDATA: u64 = ADC0_BASE + 0x48;
const CMD_SINGLESTART: u32 = 1;
const STATUS_SINGLEDV: u32 = 1 << 16;
const IF_SINGLE: u32 = 1;
/// SINGLECTRL.REF = VDD, NEGSEL = VSS (12-bit, right adjusted, AT 1 cycle).
const REF_VDD_NEG_VSS: u32 = (2 << 5) | (0xff << 16);

const NTC_PAD: (&str, Group, u32) = ("PA0", Group::Cd, 8);
const DIODE_PAD: (&str, Group, u32) = ("PD14", Group::Cd, 6);
const DIVIDER_PAD: (&str, Group, u32) = ("PF7", Group::Ab, 23);
/// An ADC0 pad no deck drives.
const IDLE_PAD: (&str, Group, u32) = ("PC6", Group::Ab, 6);
/// A pad with no ADC0 APORT connection (PA8 is ACMP APORT0 on the MG12
/// BGA125, outside the PG12 ADC0 table and absent on the MG1).
const NON_ADC_PAD: &str = "PA8";

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// The `efm32s1_adc` input number of a pad: CH of APORT1/2, 32 + CH of
/// APORT3/4.
fn adc_input(group: Group, ch: u32) -> u8 {
    match group {
        Group::Ab => ch as u8,
        Group::Cd => 32 + ch as u8,
    }
}

/// The two POSSEL codes that reach one pad: APORT1 and APORT2 (or APORT3
/// and APORT4) CHn, X or Y as the header numbers them.
fn possels(group: Group, ch: u32) -> [u32; 2] {
    let first = match group {
        Group::Ab => 0x20,
        Group::Cd => 0x60,
    };
    [first + ch, first + 0x20 + ch]
}

/// floor(mV * 4096 / 3300), clamped: the 12-bit code on the 3.3 V AVDD
/// reference. The router hands the converter the solved level rounded to a
/// millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u32).min(3300);
    (millivolts * 4096 / 3300).min(4095)
}

fn bench(board: &Board, divider_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(board.system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the Series-1 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", NTC_PAD.0),
            "diode_load_line" => ("v_diode", DIODE_PAD.0),
            "a12_divider" => ("v_a12", divider_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the Series-1 descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// Convert POSSEL `possel` once against AVDD and return SINGLEDATA, or None
/// when SINGLEDV never rises.
fn convert(machine: &mut Machine<CortexM>, possel: u32) -> Option<u32> {
    machine
        .bus
        .write_u32(ADC_SINGLECTRL, REF_VDD_NEG_VSS | (possel << 8))
        .expect("write SINGLECTRL");
    machine
        .bus
        .write_u32(ADC_CMD, CMD_SINGLESTART)
        .expect("write CMD");
    // (TA + N) = 1 + 12 ADC_CLK at PRESC 0: 13 CPU cycles.
    for _ in 0..200 {
        if machine.bus.read_u32(ADC_STATUS).expect("read STATUS") & STATUS_SINGLEDV != 0 {
            assert_eq!(
                machine.bus.read_u32(ADC_IF).expect("read IF"),
                IF_SINGLE,
                "one conversion, no overflow"
            );
            let data = machine.bus.read_u32(ADC_SINGLEDATA).expect("read data");
            assert_eq!(
                machine.bus.read_u32(ADC_IF).expect("read IF"),
                0,
                "the SINGLEDATA pop drops IF.SINGLE"
            );
            return Some(data);
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    None
}

/// The pad's code through both buses that reach it; both must agree.
fn convert_pad(machine: &mut Machine<CortexM>, system: &str, pad: (&str, Group, u32)) -> u32 {
    let [first, second] = possels(pad.1, pad.2).map(|possel| {
        convert(machine, possel).unwrap_or_else(|| panic!("{system}: {} converts", pad.0))
    });
    assert_eq!(first, second, "{system}: both APORT buses read {}", pad.0);
    first
}

#[test]
fn efm32s1_analog_pins_are_the_adc0_aport_pads() {
    for board in &BOARDS {
        let system = board.system;
        let (_machine, _session, chip) = bench(board, DIVIDER_PAD.0);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = board
            .pads
            .iter()
            .map(|&(pad, group, ch)| (pad, ("adc0", adc_input(group, ch))))
            .collect();
        assert_eq!(
            mapped, expected,
            "{system}: analog_pins is the data-sheet ADC0 APORT map"
        );

        let adc0 = chip
            .peripherals
            .iter()
            .find(|p| p.id == "adc0")
            .expect("the descriptor declares adc0");
        assert_eq!(adc0.r#type, "efm32s1_adc", "{system}");
        assert_eq!(adc0.base_address, ADC0_BASE, "{system}: ADC0_BASE");
        assert_eq!(adc0.irq, Some(board.irq), "{system}: ADC0_IRQn");
        assert_eq!(
            adc0.config.get("family").and_then(|v| v.as_str()),
            Some(board.family),
            "{system}: efm32s1_adc family"
        );
    }
}

#[test]
fn efm32s1_ntc_diode_divider_reach_adc0_end_to_end() {
    for board in &BOARDS {
        let system = board.system;
        let (mut machine, mut session, _chip) = bench(board, DIVIDER_PAD.0);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through PA0, PD14 and PF7"
        );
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

            let ntc_v = signal_voltage(&session, &signal_path(NTC_PAD.0));
            let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{system}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&session, &signal_path(DIODE_PAD.0));
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{system}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
            );
            let divider_v = signal_voltage(&session, &signal_path(DIVIDER_PAD.0));
            assert!(
                (divider_v - expected_divider_v).abs() < 1e-9,
                "{system}: the divider should be {expected_divider_v} V, got {divider_v} V"
            );

            let ntc_code = convert_pad(&mut machine, system, NTC_PAD);
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{system}: PA0 reports the solved NTC voltage"
            );
            assert_eq!(
                convert_pad(&mut machine, system, DIODE_PAD),
                expected_code(diode_v),
                "{system}: PD14 reports the solved diode voltage"
            );
            assert_eq!(
                convert_pad(&mut machine, system, DIVIDER_PAD),
                expected_code(divider_v),
                "{system}: PF7 reports the solved divider voltage"
            );
            assert_eq!(
                convert_pad(&mut machine, system, IDLE_PAD),
                0,
                "{system}: PC6 is unrouted and keeps the 0 mV default"
            );
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: ADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 2048,
            "{system}: the 25 C NTC divider is half scale on the 3.3 V AVDD reference"
        );
    }
}

/// PA8 is no ADC0 pad on these parts: the router must refuse it and not
/// alias it onto an ADC input.
#[test]
fn efm32s1_non_adc_pad_is_refused() {
    for board in &BOARDS {
        let system = board.system;
        let (_machine, session, chip) = bench(board, NON_ADC_PAD);
        assert!(
            !chip.analog_pin_table().contains_key(NON_ADC_PAD),
            "{system}: {NON_ADC_PAD} must not be published as an ADC input"
        );
        assert_eq!(
            session.binding_errors(),
            &[RoutingError::NoAdcChannel {
                path: signal_path(NON_ADC_PAD),
                pad: NON_ADC_PAD.to_ascii_lowercase(),
            }],
            "{system}: {NON_ADC_PAD} is not an ADC pad"
        );
    }
}
