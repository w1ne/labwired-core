// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Twenty-one EFM32 Series-0 and EZR32 profiles solve the generic NTC
//! divider, Shockley diode and plain divider through their chip
//! descriptor's `analog_pins:` map into the part's `efm32s0_adc` (ADC0):
//!
//! | Profile      | Chip descriptor                  | Family | ADC0 pads       |
//! | ------------ | -------------------------------- | ------ | --------------- |
//! | `efm32gg942` | `onboarding/efm32gg942.yaml`     | `gg`   | PD0..PD7        |
//! | `efm32gg995` | `onboarding/efm32gg995.yaml`     | `gg`   | PD0..PD7        |
//! | `stk3700`    | `onboarding/stk3700.yaml` -> gg995 | `gg` | PD0..PD7        |
//! | `efm32lg942` | `onboarding/efm32lg942.yaml`     | `gg`   | PD0..PD7        |
//! | `efm32lg995` | `onboarding/efm32lg995.yaml`     | `gg`   | PD0..PD7        |
//! | `stk3600`    | `onboarding/stk3600.yaml` -> lg995 | `gg` | PD0..PD7        |
//! | `efm32wg995` | `onboarding/efm32wg995.yaml`     | `gg`   | PD0..PD7        |
//! | `stk3800`    | `onboarding/stk3800.yaml` -> wg995 | `gg` | PD0..PD7        |
//! | `efm32g232`  | `onboarding/efm32g232.yaml`      | `g`    | PD0..PD7        |
//! | `efm32g842`  | `onboarding/efm32g842.yaml`      | `g`    | PD0..PD7        |
//! | `efm32g890`  | `onboarding/efm32g890.yaml`      | `g`    | PD0..PD7        |
//! | `efm32tg840` | `onboarding/efm32tg840.yaml`     | `g`    | PD0..PD7        |
//! | `ezr32lg330` | `onboarding/ezr32lg330.yaml`     | `gg`   | PD0..PD7        |
//! | `ezr32wg330` | `onboarding/ezr32wg330.yaml`     | `gg`   | PD0..PD7        |
//! | `slwstk6220a` | `onboarding/slwstk6220a.yaml` -> wg330 | `gg` | PD0..PD7  |
//! | `efm32g210`  | `onboarding/efm32g210.yaml`      | `g`    | PD4..PD7        |
//! | `efm32g222`  | `onboarding/efm32g222.yaml`      | `g`    | PD4..PD7        |
//! | `efm32zg222` | `onboarding/efm32zg222.yaml`     | `zg`   | PD4..PD7        |
//! | `stk3200`    | `onboarding/stk3200.yaml` -> zg222 | `zg` | PD4..PD7        |
//! | `efm32hg350` | `onboarding/efm32hg350.yaml`     | `hg`   | PE12, PE13, PD5..PD7 |
//! | `ezr32hg320` | `onboarding/ezr32hg320.yaml`     | `hg`   | PE12, PE13, PD4..PD7 |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pads they name differ per package: the NTC on the lowest ADC0 pad, the
//! diode on PD5 (CH5) and the divider on PD7 (CH7).
//!
//! The `pads` column of each [`Board`] transcribes its data sheet's
//! "Alternate functionality overview" rows ADC0_CHn (EFM32GG, EFM32LG,
//! EFM32WG, EFM32G210/222/232/842/890, EFM32TG840, EFM32ZG222, EFM32HG,
//! EZR32HG320 and EZR32LG330 data sheets; EZR32WG330 shares the LG330 QFN64), so a map with a missing, extra or swapped pad fails here.
//! The G, ZG and HG families differ from GG in ADC0_IRQn (6, 4, 4): each
//! [`Board`] also states the family and the device header's ADC0_IRQn, and
//! the descriptor's `adc0` must match both (the builder only checks that the
//! two agree with each other).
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

struct Board {
    system: &'static str,
    /// The `efm32s0_adc` family and the device header's ADC0_IRQn.
    family: Option<&'static str>,
    irq: u32,
    /// The data sheet's ADC0_CHn pads on this package.
    pads: &'static [(&'static str, u8)],
    /// The NTC probe: the lowest ADC0 pad.
    ntc: (&'static str, u8),
    /// An input no deck drives.
    idle_input: u8,
}

const PD0_7: &[(&str, u8)] = &[
    ("PD0", 0),
    ("PD1", 1),
    ("PD2", 2),
    ("PD3", 3),
    ("PD4", 4),
    ("PD5", 5),
    ("PD6", 6),
    ("PD7", 7),
];
const PD4_7: &[(&str, u8)] = &[("PD4", 4), ("PD5", 5), ("PD6", 6), ("PD7", 7)];

/// GG, LG, WG and EZR32LG/WG descriptors keep the default family (`gg`, IRQ 7).
const GG: (Option<&str>, u32) = (None, 7);
const G: (Option<&str>, u32) = (Some("g"), 6);
const ZG: (Option<&str>, u32) = (Some("zg"), 4);
const HG: (Option<&str>, u32) = (Some("hg"), 4);

const fn full(system: &'static str, (family, irq): (Option<&'static str>, u32)) -> Board {
    Board {
        system,
        family,
        irq,
        pads: PD0_7,
        ntc: ("PD0", 0),
        idle_input: 1,
    }
}

const fn upper_half(system: &'static str, (family, irq): (Option<&'static str>, u32)) -> Board {
    Board {
        system,
        family,
        irq,
        pads: PD4_7,
        ntc: ("PD4", 4),
        idle_input: 6,
    }
}

const BOARDS: [Board; 21] = [
    full("configs/systems/onboarding/efm32gg942.yaml", GG),
    full("configs/systems/onboarding/efm32gg995.yaml", GG),
    full("configs/systems/onboarding/stk3700.yaml", GG),
    full("configs/systems/onboarding/efm32lg942.yaml", GG),
    full("configs/systems/onboarding/efm32lg995.yaml", GG),
    full("configs/systems/onboarding/stk3600.yaml", GG),
    full("configs/systems/onboarding/efm32wg995.yaml", GG),
    full("configs/systems/onboarding/stk3800.yaml", GG),
    full("configs/systems/onboarding/efm32g232.yaml", G),
    full("configs/systems/onboarding/efm32g842.yaml", G),
    full("configs/systems/onboarding/efm32g890.yaml", G),
    full("configs/systems/onboarding/efm32tg840.yaml", G),
    full("configs/systems/onboarding/ezr32lg330.yaml", GG),
    full("configs/systems/onboarding/ezr32wg330.yaml", GG),
    full("configs/systems/onboarding/slwstk6220a.yaml", GG),
    upper_half("configs/systems/onboarding/efm32g210.yaml", G),
    upper_half("configs/systems/onboarding/efm32g222.yaml", G),
    upper_half("configs/systems/onboarding/efm32zg222.yaml", ZG),
    upper_half("configs/systems/onboarding/stk3200.yaml", ZG),
    Board {
        system: "configs/systems/onboarding/efm32hg350.yaml",
        family: HG.0,
        irq: HG.1,
        pads: &[("PD5", 5), ("PD6", 6), ("PD7", 7), ("PE12", 0), ("PE13", 1)],
        ntc: ("PE12", 0),
        idle_input: 1,
    },
    Board {
        system: "configs/systems/onboarding/ezr32hg320.yaml",
        family: HG.0,
        irq: HG.1,
        pads: &[
            ("PD4", 4),
            ("PD5", 5),
            ("PD6", 6),
            ("PD7", 7),
            ("PE12", 0),
            ("PE13", 1),
        ],
        ntc: ("PE12", 0),
        idle_input: 4,
    },
];

/// Parked `b .` guest in SRAM (0x2000_0000).
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const ADC0_BASE: u64 = 0x4000_2000;
const ADC_CMD: u64 = ADC0_BASE + 0x04;
const ADC_STATUS: u64 = ADC0_BASE + 0x08;
const ADC_SINGLECTRL: u64 = ADC0_BASE + 0x0c;
const ADC_IF: u64 = ADC0_BASE + 0x18;
const ADC_IFC: u64 = ADC0_BASE + 0x20;
const ADC_SINGLEDATA: u64 = ADC0_BASE + 0x24;
const CMD_SINGLESTART: u32 = 1;
const STATUS_SINGLEDV: u32 = 1 << 16;
const IF_SINGLE: u32 = 1;
/// SINGLECTRL.REF = VDD (12-bit, right adjusted, AT = 1 cycle).
const REF_VDD: u32 = 2 << 16;

const DIODE_PAD: &str = "PD5";
const DIODE_INPUT: u8 = 5;
const DIVIDER_PAD: &str = "PD7";
const DIVIDER_INPUT: u8 = 7;
/// A GPIO pad with no ADC0 input.
const NON_ADC_PAD: &str = "PE0";

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// floor(mV * 4096 / 3300), clamped: the 12-bit code on the 3.3 V VDD
/// reference. The router hands the converter the solved level rounded to a
/// millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u32).min(3300);
    (millivolts * 4096 / 3300).min(4095)
}

/// Load one profile, overlay the Teensy deck's `cosim_models` with the three
/// probes moved to EFM32 pads, and build the machine and co-simulation.
fn bench(board: &Board, divider_pad: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(board.system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the EFM32 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", board.ntc.0),
            "diode_load_line" => ("v_diode", DIODE_PAD),
            "a12_divider" => ("v_a12", divider_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the EFM32 descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// Convert `input` once against VDD and return SINGLEDATA, or None when
/// SINGLEDV never rises.
fn convert(machine: &mut Machine<CortexM>, input: u8) -> Option<u32> {
    machine
        .bus
        .write_u32(ADC_SINGLECTRL, REF_VDD | (u32::from(input) << 8))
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
            machine
                .bus
                .write_u32(ADC_IFC, IF_SINGLE)
                .expect("write IFC");
            return Some(machine.bus.read_u32(ADC_SINGLEDATA).expect("read data"));
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    None
}

#[test]
fn efm32s0_analog_pins_are_the_adc0_pads() {
    for board in &BOARDS {
        let system = board.system;
        let (_machine, _session, chip) = bench(board, DIVIDER_PAD);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = board
            .pads
            .iter()
            .map(|&(pad, input)| (pad, ("adc0", input)))
            .collect();
        assert_eq!(
            mapped, expected,
            "{system}: analog_pins is the data-sheet ADC0 map"
        );

        let adc0 = chip
            .peripherals
            .iter()
            .find(|p| p.id == "adc0")
            .expect("the descriptor declares adc0");
        assert_eq!(adc0.r#type, "efm32s0_adc", "{system}");
        assert_eq!(adc0.base_address, ADC0_BASE, "{system}: ADC0_BASE");
        assert_eq!(adc0.irq, Some(board.irq), "{system}: ADC0_IRQn");
        assert_eq!(
            adc0.config.get("family").and_then(|v| v.as_str()),
            board.family,
            "{system}: efm32s0_adc family"
        );
    }
}

#[test]
fn efm32s0_ntc_diode_divider_reach_adc0_end_to_end() {
    for board in &BOARDS {
        let system = board.system;
        let (ntc_pad, ntc_input) = board.ntc;
        let (mut machine, mut session, _chip) = bench(board, DIVIDER_PAD);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through {ntc_pad}, PD5 and PD7"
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

            let ntc_v = signal_voltage(&session, &signal_path(ntc_pad));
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

            let ntc_code = convert(&mut machine, ntc_input).expect("the NTC input converts");
            assert_eq!(
                ntc_code,
                expected_code(ntc_v),
                "{system}: CH{ntc_input} ({ntc_pad}) reports the solved NTC voltage"
            );
            assert_eq!(
                convert(&mut machine, DIODE_INPUT),
                Some(expected_code(diode_v)),
                "{system}: CH5 (PD5) reports the solved diode voltage"
            );
            assert_eq!(
                convert(&mut machine, DIVIDER_INPUT),
                Some(expected_code(divider_v)),
                "{system}: CH7 (PD7) reports the solved divider voltage"
            );
            assert_eq!(
                convert(&mut machine, board.idle_input),
                Some(0),
                "{system}: CH{} is unrouted and keeps the 0 mV default",
                board.idle_input
            );
            assert_eq!(
                machine.bus.read_u32(ADC_STATUS).expect("read STATUS") & STATUS_SINGLEDV,
                0,
                "{system}: reading SINGLEDATA clears SINGLEDV"
            );
            samples.push((ntc_v, ntc_code));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: ADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 2048,
            "{system}: the 25 C NTC divider is half scale on the 3.3 V VDD reference"
        );
    }
}

/// PE0 has no ADC0 input on any of these packages: the router must refuse it
/// and not alias it onto an ADC channel.
#[test]
fn efm32s0_non_adc_pad_is_refused() {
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
