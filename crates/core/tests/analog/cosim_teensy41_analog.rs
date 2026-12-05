// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through the PJRC Teensy 4.1 (MIMXRT1062) profile
//! into the part's two `imxrt_adc` converters. The same NTC, Shockley diode
//! and divider decks proven on the SAMD, STM32, nRF52, AVR, RA and RP2040
//! boards name only `board.analog.<pad>_volts`; the descriptor's
//! `analog_pins:` map selects ADC1/IN7 (GPIO_AD_B1_02, header A0), ADC1/IN9
//! (GPIO_AD_B1_04, A16) and ADC2/IN3 (GPIO_AD_B1_14, A12, an ADC2-only pad).
//!
//! The descriptor's inputs are copied from the Teensyduino core's
//! `pin_to_channel[]`; `crates/config/tests/chip_analog_pins.rs` checks each
//! one against the IMXRT1060RM pad -> ADC input rule. This file checks that
//! the map covers exactly the 18 analog header pads.
//!
//! The model does not gate conversions on IOMUXC (a sticky register stub):
//! the pad mux is not part of this proof.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeSet;
use std::path::Path;

const SYSTEM: &str = "configs/systems/mimxrt1062-teensy41.yaml";
pub(super) const DECK: &str = "examples/mimxrt1062-teensy41/analog-ntc-diode-system.yaml";

pub(super) const ADC1_BASE: u64 = 0x400C_4000;
const ADC2_BASE: u64 = 0x400C_8000;

/// `imxrt_adc` register offsets, IMXRT1060RM 66.8.
const ADC_HC0: u64 = 0x00;
const ADC_HS: u64 = 0x20;
const ADC_R0: u64 = 0x24;
const ADC_CFG: u64 = 0x44;
const ADC_GC: u64 = 0x48;
const ADC_GS: u64 = 0x4C;
const HS_COCO0: u32 = 1;
const GC_CAL: u32 = 1 << 7;
const GS_CALF: u32 = 1 << 1;

/// Teensyduino `analog_init()` CFG fields (async clock, ADIV /2).
const CFG_ASYNC_DIV2: u32 = 3 | (1 << 5);
/// Default `analog_config_bits == 10`: MODE(1) | ADSTS(2) | ADLSMP.
pub(super) const CFG_10BIT: u32 = (1 << 2) | (2 << 8) | (1 << 4) | CFG_ASYNC_DIV2;
/// `analogReadRes(12)`: MODE(2) | ADSTS(3) | ADLSMP.
pub(super) const CFG_12BIT: u32 = (2 << 2) | (3 << 8) | (1 << 4) | CFG_ASYNC_DIV2;

const VREFH_MV: u64 = 3_300;

/// Parked `b .` guest in DTCM, so a conversion advances through the
/// production `Machine` bus-tick phase without a firmware image.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

/// Teensy 4.1 analog header label -> RT1062 pad (PJRC Teensy 4.1 pinout card).
const HEADER_PADS: [(&str, &str); 18] = [
    ("A0", "GPIO_AD_B1_02"),
    ("A1", "GPIO_AD_B1_03"),
    ("A2", "GPIO_AD_B1_07"),
    ("A3", "GPIO_AD_B1_06"),
    ("A4", "GPIO_AD_B1_01"),
    ("A5", "GPIO_AD_B1_00"),
    ("A6", "GPIO_AD_B1_10"),
    ("A7", "GPIO_AD_B1_11"),
    ("A8", "GPIO_AD_B1_08"),
    ("A9", "GPIO_AD_B1_09"),
    ("A10", "GPIO_AD_B0_12"),
    ("A11", "GPIO_AD_B0_13"),
    ("A12", "GPIO_AD_B1_14"),
    ("A13", "GPIO_AD_B1_15"),
    ("A14", "GPIO_AD_B1_12"),
    ("A15", "GPIO_AD_B1_13"),
    ("A16", "GPIO_AD_B1_04"),
    ("A17", "GPIO_AD_B1_05"),
];

pub(super) fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line on the deck's 3.3 V rail, including RS.
pub(super) fn diode_load_line_voltage() -> f64 {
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

pub(super) fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

/// Nearest code for the solved level on VREFH: round(mV * (2^bits - 1) / 3300).
pub(super) fn expected_code(volts: f64, bits: u32) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u64).min(VREFH_MV);
    let full = (1u64 << bits) - 1;
    ((millivolts * full + VREFH_MV / 2) / VREFH_MV) as u32
}

pub(super) fn board_machine(
    chip: &ChipDescriptor,
    manifest: &SystemManifest,
    spin_pc: u32,
    stack_top: u32,
) -> Machine<CortexM> {
    let mut bus = SystemBus::from_config(chip, manifest).expect("build the board bus");
    bus.write_u16(u64::from(spin_pc), 0xe7fe)
        .expect("write b .");
    let (mut cpu, _nvic) = configure_cortex_m(&mut bus);
    cpu.pc = spin_pc;
    cpu.sp = stack_top;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

/// Step the guest until `HS.COCO0` is set, then assert it is.
fn wait_coco(machine: &mut Machine<CortexM>, base: u64, what: &str) {
    // 3 us at 600 MHz is 1 800 cycles; 50 us calibration is 30 000.
    for _ in 0..40_000 {
        if machine.bus.read_u32(base + ADC_HS).expect("read HS") & HS_COCO0 != 0 {
            return;
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    panic!("{what}: HS.COCO0 never set");
}

/// Teensyduino `analog_init()` for one converter: CFG, then the
/// auto-calibration (GS.CALF w1c, GC.CAL, wait for CAL to clear).
pub(super) fn init_adc(machine: &mut Machine<CortexM>, base: u64, cfg: u32) {
    let bus = &mut machine.bus;
    bus.write_u32(base + ADC_CFG, cfg).expect("write CFG");
    bus.write_u32(base + ADC_GS, GS_CALF).expect("clear CALF");
    bus.write_u32(base + ADC_GC, GC_CAL)
        .expect("start calibration");
    wait_coco(machine, base, "calibration");
    let gc = machine.bus.read_u32(base + ADC_GC).expect("read GC");
    assert_eq!(gc & GC_CAL, 0, "GC.CAL self-clears after calibration");
    let gs = machine.bus.read_u32(base + ADC_GS).expect("read GS");
    assert_eq!(gs & GS_CALF, 0, "calibration does not fail");
}

/// `analogRead()`: write the input to HC0, wait for COCO0, read R0.
pub(super) fn read_input(machine: &mut Machine<CortexM>, base: u64, input: u8) -> u32 {
    machine
        .bus
        .write_u32(base + ADC_HC0, u32::from(input))
        .expect("start the conversion");
    wait_coco(machine, base, "conversion");
    machine.bus.read_u32(base + ADC_R0).expect("read R0")
}

fn adc_base(peripheral: &str) -> u64 {
    match peripheral {
        "adc1" => ADC1_BASE,
        "adc2" => ADC2_BASE,
        other => panic!("{other} is not adc1/adc2"),
    }
}

/// Load the Teensy 4.1 profile, overlay the deck's `cosim_models`, and build
/// the machine and co-simulation.
fn bench() -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(SYSTEM);
    let mut profile = SystemManifest::from_file(&system_path).expect("load Teensy 4.1 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the MIMXRT1062 descriptor");

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "the generic netlists must resolve through GPIO_AD_B1_02/04/14 to ADC1 IN7/IN9 and ADC2 IN3"
    );
    (machine, session, chip)
}

#[test]
fn teensy41_analog_pins_cover_exactly_the_analog_header() {
    let chip = ChipDescriptor::from_file(root("configs/chips/mimxrt1062-teensy41.yaml"))
        .expect("load the MIMXRT1062 descriptor");
    let mapped: BTreeSet<&str> = chip.analog_pins.keys().map(String::as_str).collect();
    let header: BTreeSet<&str> = HEADER_PADS.iter().map(|(_, pad)| *pad).collect();
    assert_eq!(header.len(), 18, "A0..A17 are 18 distinct pads");
    assert_eq!(mapped, header, "analog_pins is the A0..A17 pad set");
}

#[test]
fn teensy41_ntc_diode_divider_reach_adc1_and_adc2_end_to_end() {
    let (mut machine, mut session, _chip) = bench();
    init_adc(&mut machine, ADC1_BASE, CFG_10BIT);
    init_adc(&mut machine, ADC2_BASE, CFG_10BIT);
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
        assert_eq!(steps.len(), 3, "all three netlists cross the 1 us boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&session, "board.analog.gpio_ad_b1_02_volts");
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.gpio_ad_b1_04_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );
        let divider_v = signal_voltage(&session, "board.analog.gpio_ad_b1_14_volts");
        assert!(
            (divider_v - expected_divider_v).abs() < 1e-9,
            "the divider should be {expected_divider_v} V, got {divider_v} V"
        );

        let ntc_code = read_input(&mut machine, ADC1_BASE, 7);
        assert_eq!(
            ntc_code,
            expected_code(ntc_v, 10),
            "ADC1 IN7 (A0) R0 reports the solved NTC voltage at the 10-bit default"
        );
        assert_eq!(
            read_input(&mut machine, ADC1_BASE, 9),
            expected_code(diode_v, 10),
            "ADC1 IN9 (A16) R0 reports the solved diode voltage"
        );
        assert_eq!(
            read_input(&mut machine, ADC2_BASE, 3),
            expected_code(divider_v, 10),
            "ADC2 IN3 (A12) R0 reports the solved divider voltage"
        );
        // ADC1 IN3 is GPIO_AD_B0_14, which no deck drives: the A12 level
        // must not leak to the same input number on the other converter.
        assert_eq!(
            read_input(&mut machine, ADC1_BASE, 3),
            0,
            "ADC1 IN3 is unrouted and keeps the 0 mV default"
        );
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].0 > samples[1].0 && samples[1].0 > samples[0].0,
        "the divider voltage rises with NTC temperature: {samples:?}"
    );
    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "ADC codes track the solved temperature-dependent voltage: {samples:?}"
    );
    assert_eq!(
        samples[1].1,
        expected_code(1.65, 10),
        "the 25 C NTC divider is half scale on 3.3 V VREFH"
    );
}

/// `analogReadRes(12)` resolves the same routed level four times finer, so
/// the result width follows CFG.MODE rather than a fixed scale.
#[test]
fn teensy41_resolution_follows_cfg_mode() {
    let (mut machine, mut session, chip) = bench();
    session
        .set_signal_number("ui.ntc.temperature_c", 25.0)
        .expect("set generic NTC temperature");
    let cycles = session.cycles_until_boundary(0);
    let (_, errors) = session
        .advance_to(cycles, &mut machine.bus)
        .expect("solve and route the netlists");
    assert!(errors.is_empty(), "unexpected route errors: {errors:?}");
    let divider_v = signal_voltage(&session, "board.analog.gpio_ad_b1_14_volts");
    let a12 = &chip.analog_pins["GPIO_AD_B1_14"];
    let base = adc_base(&a12.peripheral);

    init_adc(&mut machine, base, CFG_10BIT);
    let code_10 = read_input(&mut machine, base, a12.channel);
    init_adc(&mut machine, base, CFG_12BIT);
    let code_12 = read_input(&mut machine, base, a12.channel);
    assert_eq!(code_10, expected_code(divider_v, 10));
    assert_eq!(code_12, expected_code(divider_v, 12));
    assert!(
        code_12 > 3 * code_10 && code_12 < 5 * code_10,
        "12-bit code {code_12} is about 4x the 10-bit code {code_10}"
    );
}
