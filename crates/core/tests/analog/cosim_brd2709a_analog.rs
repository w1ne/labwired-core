// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through the Silicon Labs BRD2709A (EFR32MG26)
//! profile into the part's `efr32s2_iadc`. The same NTC, Shockley diode and
//! divider decks proven on the SAMD, STM32, nRF52, AVR, RA, RP2040 and i.MX RT
//! boards name only `board.analog.<pad>_volts`; the descriptor's
//! `analog_pins:` map turns PD02 (the MIKROE_AN pad), PA05 and PC03 into the
//! IADC's `(port << 4) | pin` pad selection.
//!
//! Each conversion goes through the register path an `analogRead` takes:
//! CMU clock gate, `EN.EN`, `SINGLE.PORTPOS/PINPOS`, `CMD.SINGLESTART`, wait
//! for `STATUS.SINGLEFIFODV`, pop `SINGLEFIFODATA`.
//!
//! The model does not gate conversions on the GPIO analog-bus allocation
//! (`gpio_busalloc`): bus allocation is not part of this proof.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeSet;
use std::path::Path;

const SYSTEM: &str = "configs/systems/brd2709a.yaml";
const DECK: &str = "examples/brd2709a/analog-ntc-diode-system.yaml";

/// `CMU_CLKEN0` and its IADC0 bit (`_CMU_CLKEN0_IADC0_SHIFT` = 10).
const CMU_CLKEN0: u64 = 0x4000_8064;
const CLKEN0_IADC0: u32 = 1 << 10;

/// `IADC_TypeDef` offsets (efr32mg26 CMSIS, sisdk-2025.6).
const IADC0_BASE: u64 = 0x4900_4000;
const IADC_EN: u64 = 0x04;
const IADC_CMD: u64 = 0x0C;
const IADC_STATUS: u64 = 0x14;
const IADC_SINGLEFIFODATA: u64 = 0x74;
const IADC_SINGLE: u64 = 0x98;
const EN_EN: u32 = 1;
const CMD_SINGLESTART: u32 = 1;
const STATUS_SINGLEFIFODV: u32 = 1 << 8;
/// `SINGLE.PORTPOS` for port A; B..D follow it (`_IADC_SINGLE_PORTPOS_PORTA`).
const PORTPOS_PORTA: u32 = 0x8;

const VREF_MV: u64 = 3_300;

/// Parked `b .` guest in SRAM, so a conversion advances through the
/// production `Machine` bus-tick phase without a firmware image.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

/// GPIO_PA_MASK 0x00FF, GPIO_PB_MASK 0x000F, GPIO_PC_MASK 0x03FF and
/// GPIO_PD_MASK 0x003F (CMSIS efr32mg26b510f3200im48.h, sisdk-2025.6).
const PORT_MASKS: [(char, u16); 4] = [('A', 0x00FF), ('B', 0x000F), ('C', 0x03FF), ('D', 0x003F)];

fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line on the deck's 3.3 V rail, including RS.
fn diode_load_line_voltage() -> f64 {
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

fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

/// The model's 12-bit right-aligned code: floor(mV * 4096 / VREF), saturated.
fn expected_code(volts: f64) -> u32 {
    let millivolts = (volts * 1000.0).round() as u64;
    ((millivolts * 4096 / VREF_MV) as u32).min(4095)
}

fn board_machine(chip: &ChipDescriptor, manifest: &SystemManifest) -> Machine<CortexM> {
    let mut bus = SystemBus::from_config(chip, manifest).expect("build the board bus");
    bus.write_u16(u64::from(SPIN_PC), 0xe7fe)
        .expect("write b .");
    let (mut cpu, _nvic) = configure_cortex_m(&mut bus);
    cpu.pc = SPIN_PC;
    cpu.sp = STACK_TOP;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

/// The `analogRead` bring-up: clock the IADC, then set `EN.EN`.
fn enable_iadc(machine: &mut Machine<CortexM>) {
    let bus = &mut machine.bus;
    bus.write_u32(CMU_CLKEN0, CLKEN0_IADC0)
        .expect("clock IADC0");
    bus.write_u32(IADC0_BASE + IADC_EN, EN_EN)
        .expect("enable IADC0");
}

/// One single conversion on `PORTPOS/PINPOS`, popped from the single FIFO.
fn read_pad(machine: &mut Machine<CortexM>, port: u8, pin: u8) -> u32 {
    let single = ((PORTPOS_PORTA + u32::from(port)) << 12) | (u32::from(pin) << 8);
    machine
        .bus
        .write_u32(IADC0_BASE + IADC_SINGLE, single)
        .expect("select the pad");
    machine
        .bus
        .write_u32(IADC0_BASE + IADC_CMD, CMD_SINGLESTART)
        .expect("start the conversion");
    for _ in 0..1_000 {
        let status = machine
            .bus
            .read_u32(IADC0_BASE + IADC_STATUS)
            .expect("read STATUS");
        if status & STATUS_SINGLEFIFODV != 0 {
            return machine
                .bus
                .read_u32(IADC0_BASE + IADC_SINGLEFIFODATA)
                .expect("pop SINGLEFIFODATA");
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    panic!(
        "P{}{pin:02}: STATUS.SINGLEFIFODV never set",
        char::from(b'A' + port)
    );
}

/// Load the BRD2709A profile, overlay the deck's `cosim_models`, and build
/// the machine and co-simulation.
fn bench() -> (Machine<CortexM>, CosimSession) {
    let system_path = root(SYSTEM);
    let mut profile = SystemManifest::from_file(&system_path).expect("load BRD2709A profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the EFR32MG26 descriptor");

    let machine = board_machine(&chip, &profile);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "the generic netlists must resolve through PD02/PA05/PC03 to IADC0 inputs 50/5/35"
    );
    (machine, session)
}

#[test]
fn brd2709a_analog_pins_cover_exactly_the_im48_gpio_pads() {
    let chip = ChipDescriptor::from_file(root("configs/chips/efr32mg26.yaml"))
        .expect("load the EFR32MG26 descriptor");
    let mapped: BTreeSet<&str> = chip.analog_pins.keys().map(String::as_str).collect();
    let package: BTreeSet<String> = PORT_MASKS
        .iter()
        .flat_map(|&(port, mask)| {
            (0..16)
                .filter(move |pin| mask & (1 << pin) != 0)
                .map(move |pin| format!("P{port}{pin:02}"))
        })
        .collect();
    assert_eq!(package.len(), 28, "IM48 bonds out 28 GPIO pads");
    let package: BTreeSet<&str> = package.iter().map(String::as_str).collect();
    assert_eq!(mapped, package, "analog_pins is the IM48 GPIO pad set");
}

#[test]
fn brd2709a_ntc_diode_divider_reach_iadc0_end_to_end() {
    let (mut machine, mut session) = bench();
    enable_iadc(&mut machine);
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

        let ntc_v = signal_voltage(&session, "board.analog.pd02_volts");
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.pa05_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );
        let divider_v = signal_voltage(&session, "board.analog.pc03_volts");
        assert!(
            (divider_v - expected_divider_v).abs() < 1e-9,
            "the divider should be {expected_divider_v} V, got {divider_v} V"
        );

        let ntc_code = read_pad(&mut machine, 3, 2);
        assert_eq!(
            ntc_code,
            expected_code(ntc_v),
            "PD02 (MIKROE_AN) reports the solved NTC voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 0, 5),
            expected_code(diode_v),
            "PA05 reports the solved diode voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 2, 3),
            expected_code(divider_v),
            "PC03 reports the solved divider voltage"
        );
        // Same pin number on the other ports, which no deck drives: the PC03
        // level must not leak through a mux that ignores PORTPOS.
        assert_eq!(read_pad(&mut machine, 0, 3), 0, "PA03 is unrouted");
        assert_eq!(read_pad(&mut machine, 3, 3), 0, "PD03 is unrouted");
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].0 > samples[1].0 && samples[1].0 > samples[0].0,
        "the divider voltage rises with NTC temperature: {samples:?}"
    );
    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "IADC codes track the solved temperature-dependent voltage: {samples:?}"
    );
    assert_eq!(
        samples[1].1,
        expected_code(1.65),
        "the 25 C NTC divider is half scale on the 3.3 V reference"
    );
}
