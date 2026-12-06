// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Four nRF54L profiles solve the generic NTC divider, Shockley diode and
//! plain divider through their chip descriptor's `analog_pins:` map into the
//! `nrf54l_saadc` engine:
//!
//! | Profile        | Chip descriptor  |
//! | -------------- | ---------------- |
//! | `nrf54l15dk`   | `nrf54l15.yaml`  |
//! | `smart-ring`   | `nrf54l15.yaml`  |
//! | `nrf54l10-sim` | `nrf54l10.yaml`  |
//! | `nrf54l05-sim` | `nrf54l05.yaml`  |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pad each one names differs: P1.04 (AIN0), P1.11 (AIN4) and P1.14 (AIN7).
//!
//! The nRF54L SAADC keeps the nRF52 register offsets but CH[n].PSELP names the
//! GPIO pad (PIN[4:0], PORT[11:8], CONNECT[31:30] = AnalogInput), not an AIN
//! code, so firmware never writes an AIN number. The test writes the pad and
//! the descriptor's `analog_pins:` map must route the solved voltage to the
//! same AIN the engine resolves that pad to. RESULT.MAXCNT and AMOUNT count
//! bytes, as nrfx programs them for these parts. GAIN = 2/8 on the 0.9 V internal
//! reference gives a 3.6 V full scale (nrfx MDK `nrf54l15_types.h`).
//!
//! No firmware runs: the test writes ENABLE, RESOLUTION, CH[n] and the EasyDMA
//! RESULT registers and reads the buffer through the production `Machine` bus.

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

const PROFILES: [&str; 4] = [
    "configs/systems/nrf54l15dk.yaml",
    "configs/systems/smart-ring.yaml",
    "configs/systems/nrf54l10-sim.yaml",
    "configs/systems/nrf54l05-sim.yaml",
];

/// Parked `b .` guest in RAM (0x2000_0000 on every nRF54L).
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

/// MDK `NRF_SAADC_S_BASE`.
const SAADC_BASE: u64 = 0x500D_5000;
const TASKS_START: u64 = SAADC_BASE;
const TASKS_SAMPLE: u64 = SAADC_BASE + 0x004;
const EVENTS_END: u64 = SAADC_BASE + 0x104;
const ENABLE: u64 = SAADC_BASE + 0x500;
/// CH[n] = PSELP, PSELN, CONFIG, LIMIT at 0x510 + 0x10 * n.
const CH0_PSELP: u64 = SAADC_BASE + 0x510;
const RESOLUTION: u64 = SAADC_BASE + 0x5F0;
const RESULT_PTR: u64 = SAADC_BASE + 0x62C;
const RESULT_MAXCNT: u64 = SAADC_BASE + 0x630;
const RESULT_AMOUNT: u64 = SAADC_BASE + 0x634;
const RESOLUTION_12BIT: u32 = 2;
/// CONFIG.GAIN = Gain2_8 (7), REFSEL = Internal 0.9 V, MODE = SE.
const CONFIG_GAIN_2_8: u32 = 7 << 8;
const RESULT_BUFFER: u32 = 0x2000_1000;

/// AIN0..AIN7 pads, nRF54L05/10/15 (hal_nordic `nrfx_soc_defines.h`
/// `SAADC_EXTERNAL_AIN_PSELS`).
const AIN_PADS: [(&str, u8); 8] = [
    ("P1.04", 0),
    ("P1.05", 1),
    ("P1.06", 2),
    ("P1.07", 3),
    ("P1.11", 4),
    ("P1.12", 5),
    ("P1.13", 6),
    ("P1.14", 7),
];

const NTC_PAD: &str = "P1.04";
const DIODE_PAD: &str = "P1.11";
const DIVIDER_PAD: &str = "P1.14";
/// An AIN pad no deck drives.
const IDLE_PAD: &str = "P1.06";

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// PSELP for pad `P<port>.<pin>`: CONNECT = AnalogInput (1).
fn pselp(pad: &str) -> u32 {
    let (port, pin) = pad[1..].split_once('.').expect("P<port>.<pin>");
    (1 << 30) | (port.parse::<u32>().unwrap() << 8) | pin.parse::<u32>().unwrap()
}

/// floor(mV * 2/8 / 900 * 4096), clamped: 12 bits on a 3.6 V full scale.
/// The router hands the converter the solved level rounded to a millivolt.
fn expected_code(volts: f64) -> u16 {
    let millivolts = (volts * 1000.0).round() as i64;
    (millivolts * 2 * 4096 / (8 * 900)).clamp(0, 4095) as u16
}

/// Load one profile, overlay the Teensy deck's `cosim_models` with the three
/// probes moved to nRF54L pads, and build the machine and co-simulation.
fn bench(system: &str) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the nRF54L profile");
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
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the nRF54L descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// One EasyDMA scan with CH[n] sampling `pads[n]`: ENABLE, RESOLUTION, CH[n],
/// RESULT.PTR/MAXCNT, START, SAMPLE, then step the guest until END.
fn scan(machine: &mut Machine<CortexM>, pads: &[&str]) -> Vec<u16> {
    let bus = &mut machine.bus;
    bus.write_u32(ENABLE, 1).expect("enable SAADC");
    bus.write_u32(RESOLUTION, RESOLUTION_12BIT)
        .expect("select 12 bits");
    for n in 0..8u64 {
        let selection = pads.get(n as usize).map_or(0, |pad| pselp(pad));
        bus.write_u32(CH0_PSELP + 0x10 * n, selection)
            .expect("write PSELP");
        bus.write_u32(CH0_PSELP + 0x10 * n + 8, CONFIG_GAIN_2_8)
            .expect("write CONFIG");
    }
    bus.write_u32(RESULT_PTR, RESULT_BUFFER).expect("write PTR");
    // MAXCNT and AMOUNT count bytes on nRF54L: two per sample.
    bus.write_u32(RESULT_MAXCNT, 2 * pads.len() as u32)
        .expect("write MAXCNT");
    bus.write_u32(EVENTS_END, 0).expect("clear END");
    bus.write_u32(TASKS_START, 1).expect("start");
    bus.write_u32(TASKS_SAMPLE, 1).expect("sample");
    for _ in 0..64 {
        if machine.bus.read_u32(EVENTS_END).expect("read END") != 0 {
            assert_eq!(
                machine.bus.read_u32(RESULT_AMOUNT).expect("read AMOUNT"),
                2 * pads.len() as u32,
                "one SAMPLE fills one two-byte result per enabled channel"
            );
            return (0..pads.len() as u64)
                .map(|i| {
                    machine
                        .bus
                        .read_u16(u64::from(RESULT_BUFFER) + 2 * i)
                        .expect("read sample")
                })
                .collect();
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    panic!("SAADC scan of {pads:?} never raised END");
}

#[test]
fn nrf54l_analog_pins_are_the_package_ain_pads() {
    for system in PROFILES {
        let (_machine, _session, chip) = bench(system);
        let mapped: BTreeMap<&str, (&str, u8)> = chip
            .analog_pins
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = AIN_PADS
            .iter()
            .map(|(pad, ain)| (*pad, ("saadc", *ain)))
            .collect();
        assert_eq!(mapped, expected, "{system}: analog_pins is the AIN pad set");
    }
}

#[test]
fn nrf54l_ntc_diode_divider_reach_the_saadc_end_to_end() {
    for system in PROFILES {
        let (mut machine, mut session, _chip) = bench(system);
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the netlists must resolve through P1.04, P1.11 and P1.14"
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

            // Slot order differs from AIN order: the pad in PSELP, not the
            // CH[n] index, selects the input.
            let codes = scan(&mut machine, &[DIVIDER_PAD, IDLE_PAD, NTC_PAD, DIODE_PAD]);
            assert_eq!(
                codes,
                vec![
                    expected_code(divider_v),
                    0,
                    expected_code(ntc_v),
                    expected_code(diode_v)
                ],
                "{system}: the EasyDMA buffer reports P1.14, idle P1.06, P1.04 and P1.11"
            );
            samples.push((ntc_v, codes[2]));
        }

        assert!(
            samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
            "{system}: SAADC codes track the NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].1, 1877,
            "{system}: the 25 C NTC divider (1650 mV) on the 3.6 V full scale"
        );
    }
}

/// P1.08 is a GPIO with no AIN function. The router must refuse it, and a
/// PSELP naming it must not borrow a neighbouring AIN's level.
#[test]
fn nrf54l_non_ain_pad_is_refused_by_router_and_engine() {
    const NON_AIN_PAD: &str = "P1.08";
    for system in PROFILES {
        let (mut machine, mut session, chip) = bench(system);
        assert!(
            !chip.analog_pin_table().contains_key(NON_AIN_PAD),
            "{system}: {NON_AIN_PAD} must not be published as an ADC input"
        );
        session
            .advance_to(session.cycles_until_boundary(0), &mut machine.bus)
            .expect("solve the decks");
        let bus = &mut machine.bus;
        bus.write_u32(ENABLE, 1).expect("enable SAADC");
        bus.write_u32(CH0_PSELP, pselp(NON_AIN_PAD))
            .expect("write PSELP");
        bus.write_u32(RESULT_PTR, RESULT_BUFFER).expect("write PTR");
        bus.write_u32(RESULT_MAXCNT, 2).expect("write MAXCNT");
        bus.write_u32(TASKS_START, 1).expect("start");
        bus.write_u32(TASKS_SAMPLE, 1).expect("sample");
        for _ in 0..64 {
            machine.run(Some(1)).expect("advance the guest one cycle");
        }
        assert_eq!(
            machine.bus.read_u32(RESULT_AMOUNT).expect("read AMOUNT"),
            0,
            "{system}: a non-AIN pad produces no sample"
        );
    }
}
