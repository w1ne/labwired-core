// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through the Adafruit Metro M4 Express and
//! PyBadge (ATSAMD51J19A) profiles into the part's two `samd51_adc`
//! converters. The same NTC, Shockley diode and divider decks proven on the
//! SAMD21, STM32, nRF52, AVR, RA and RP2040 boards name only
//! `board.analog.<pad>_volts`; the descriptor's `analog_pins:` map selects
//! ADC0/AIN0 (PA2), ADC0/AIN2 (PB8) and ADC1/AIN6 (PB4).
//!
//! The converter gates each conversion on the bus clock (MCLK.APBDMASK), the
//! generic clock channel (GCLK.PCHCTRL.CHEN) and the pad mux
//! (PORT.PINCFG.PMUXEN + PMUX function B), so the tests drive all three the
//! way the Adafruit core's `analogRead()` does and prove the pad mux is not
//! assumed. The pad map is asserted against the ATDF table the converter
//! itself uses (`ADC_INSTANCES`), not a second hand-typed copy.
//!
//! The 48-pin onboarding ATSAMD51G19A profile runs the same NTC and diode
//! decks through its ADC0 map. It does not bond PB4, so the deck's ADC1
//! divider is refused there, and the diode is rerouted to PB3 (AIN15) to
//! prove the PORTB group and the top of the AIN range.

use crate::common::root;
use labwired_config::{ChipDescriptor, CosimModelConfig, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::peripherals::sam::adc::ADC_INSTANCES;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::path::Path;

/// `samd51_adc` register offsets, DS60001507 45.7.
const ADC_CTRLA: u64 = 0x00;
const ADC_INPUTCTRL: u64 = 0x04;
const ADC_CTRLB: u64 = 0x06;
const ADC_REFCTRL: u64 = 0x08;
const ADC_SWTRIG: u64 = 0x14;
const ADC_INTFLAG: u64 = 0x2E;
const ADC_RESULT: u64 = 0x40;
const CTRLA_ENABLE: u16 = 1 << 1;
/// `REFCTRL.REFSEL = INTVCC1` (VDDANA), Adafruit `AR_DEFAULT`.
const REFSEL_INTVCC1: u8 = 3;
/// `INPUTCTRL.MUXNEG = GND`.
const MUXNEG_GND: u16 = 0x18 << 8;
const SWTRIG_START: u8 = 1 << 1;
const INTFLAG_RESRDY: u8 = 1;

const MCLK_APBDMASK: u64 = 0x4000_0820;
const GCLK_PCHCTRL: u64 = 0x4000_1C80;
const PCHCTRL_CHEN: u32 = 1 << 6;

/// PORT group A; group B follows at +0x80. PMUX at +0x30, PINCFG at +0x40.
const PORT_BASE: u64 = 0x4100_8000;
const PMUX_FUNCTION_B: u8 = 1;

const VDDANA_MV: u64 = 3_300;
const FULL_SCALE: u64 = 1 << 12;

/// Parked `b .` guest in SRAM, so a conversion advances through the
/// production `Machine` bus-tick phase without a firmware image.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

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

/// floor(mV * 4096 / VDDANA), the code the converter documents.
fn expected_code(volts: f64) -> u16 {
    let millivolts = (volts * 1000.0).round() as u64;
    ((millivolts * FULL_SCALE / VDDANA_MV).min(FULL_SCALE - 1)) as u16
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

/// `pinPeripheral(pin, PIO_ANALOG)`: hand the pad to the ADC (function B).
fn route_pad_to_adc(machine: &mut Machine<CortexM>, port: u8, pin: u8) {
    let group = PORT_BASE + 0x80 * u64::from(port);
    let bus = &mut machine.bus;
    let pmux = group + 0x30 + u64::from(pin / 2);
    let current = bus.read_u8(pmux).expect("read PMUX");
    let shift = 4 * (pin % 2);
    let value = (current & !(0xF << shift)) | (PMUX_FUNCTION_B << shift);
    bus.write_u8(pmux, value).expect("write PMUX function B");
    bus.write_u8(group + 0x40 + u64::from(pin), 1)
        .expect("set PINCFG.PMUXEN");
}

/// Clock ADC `index` the way the Adafruit core's `init()` does: its APBD
/// mask bit and its GCLK peripheral channel on generator 0.
fn clock_adc(machine: &mut Machine<CortexM>, index: usize) {
    let instance = ADC_INSTANCES[index];
    let bus = &mut machine.bus;
    let mask = bus.read_u32(MCLK_APBDMASK).expect("read MCLK.APBDMASK");
    bus.write_u32(MCLK_APBDMASK, mask | (1 << instance.apbd_bit))
        .expect("clock the ADC bus interface");
    bus.write_u32(GCLK_PCHCTRL + 4 * instance.gclk_channel, PCHCTRL_CHEN)
        .expect("enable the ADC generic clock channel");
}

/// `analogRead()` on ADC `index`: 12-bit, INTVCC1, AIN vs GND, one software
/// conversion, then RESULT once RESRDY is set.
fn samd51_adc_read(machine: &mut Machine<CortexM>, index: usize, ain: u8) -> u16 {
    let base = ADC_INSTANCES[index].base;
    {
        let bus = &mut machine.bus;
        bus.write_u16(base + ADC_CTRLB, 0).expect("select 12 bits");
        bus.write_u8(base + ADC_REFCTRL, REFSEL_INTVCC1)
            .expect("select INTVCC1");
        bus.write_u16(base + ADC_INPUTCTRL, u16::from(ain) | MUXNEG_GND)
            .expect("select the AIN against GND");
        bus.write_u16(base + ADC_CTRLA, CTRLA_ENABLE)
            .expect("enable the ADC");
        bus.write_u8(base + ADC_SWTRIG, SWTRIG_START)
            .expect("software-start the conversion");
    }
    for _ in 0..64 {
        if machine
            .bus
            .read_u8(base + ADC_INTFLAG)
            .expect("read INTFLAG")
            & INTFLAG_RESRDY
            != 0
        {
            break;
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    assert!(
        machine
            .bus
            .read_u8(base + ADC_INTFLAG)
            .expect("read INTFLAG")
            & INTFLAG_RESRDY
            != 0,
        "a clocked, software-started SAMD51 conversion must set RESRDY"
    );
    machine
        .bus
        .read_u16(base + ADC_RESULT)
        .expect("read RESULT")
}

/// Mux the pad, clock its ADC and convert.
fn read_pad(machine: &mut Machine<CortexM>, port: u8, pin: u8, index: usize, ain: u8) -> u16 {
    route_pad_to_adc(machine, port, pin);
    clock_adc(machine, index);
    samd51_adc_read(machine, index, ain)
}

/// Load a SAMD51 profile, overlay the shared deck's `cosim_models` (after
/// `edit_deck`), and build the machine and co-simulation. `pads` are the
/// ADC pads the package bonds.
fn bench_deck(
    system: &str,
    pads: &[&str],
    edit_deck: impl FnOnce(&mut Vec<CosimModelConfig>),
) -> (Machine<CortexM>, CosimSession) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load SAMD51 profile");
    let deck = SystemManifest::from_file(root("examples/metro-m4/analog-ntc-diode-system.yaml"))
        .expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    edit_deck(&mut profile.cosim_models);
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the SAMD51 descriptor");

    // Every map entry must be an (ADC, AIN, pad) row of the ATDF table the
    // converter checks the pad mux against, so a typo cannot send a solved
    // node to an input silicon does not wire to that pad.
    for (label, pin) in &chip.analog_pins {
        let index: usize = match pin.peripheral.as_str() {
            "adc0" => 0,
            "adc1" => 1,
            other => panic!("{label} names {other}, not adc0/adc1"),
        };
        let row = ADC_INSTANCES[index]
            .inputs
            .iter()
            .find(|(ain, _, _)| *ain == pin.channel)
            .unwrap_or_else(|| panic!("{label}: AIN{} is not a pad input", pin.channel));
        let expected = format!("P{}{}", if row.1 == 0 { 'A' } else { 'B' }, row.2);
        assert_eq!(&expected, label, "{} AIN{}", pin.peripheral, pin.channel);
    }
    let mut mapped: Vec<&str> = chip.analog_pins.keys().map(String::as_str).collect();
    let mut bonded = pads.to_vec();
    mapped.sort_unstable();
    bonded.sort_unstable();
    assert_eq!(
        mapped, bonded,
        "{system}: the map must name exactly the bonded ADC pads"
    );

    let machine = board_machine(&chip, &profile);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session)
}

/// ADC pads bonded on the 64-pin J19A: every ADC0 pad plus the four
/// ADC1-only pads.
const J19A_ADC_PADS: &[&str] = &[
    "PA2", "PA3", "PA4", "PA5", "PA6", "PA7", "PA8", "PA9", "PA10", "PA11", "PB0", "PB1", "PB2",
    "PB3", "PB4", "PB5", "PB6", "PB7", "PB8", "PB9",
];

/// The 64-pin J19A bench: the whole deck resolves.
fn bench(system: &str) -> (Machine<CortexM>, CosimSession) {
    let (machine, session) = bench_deck(system, J19A_ADC_PADS, |_| {});
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "the generic netlists must resolve through PA2/PB8/PB4 to ADC0 AIN0/AIN2 and ADC1 AIN6"
    );
    (machine, session)
}

fn ntc_diode_divider_end_to_end(system: &str) {
    let (mut machine, mut session) = bench(system);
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

        let ntc_v = signal_voltage(&session, "board.analog.pa2_volts");
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.pb8_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );
        let divider_v = signal_voltage(&session, "board.analog.pb4_volts");
        assert!(
            (divider_v - expected_divider_v).abs() < 1e-9,
            "the divider should be {expected_divider_v} V, got {divider_v} V"
        );

        let ntc_code = read_pad(&mut machine, 0, 2, 0, 0);
        assert_eq!(
            ntc_code,
            expected_code(ntc_v),
            "ADC0 AIN0 (PA2) RESULT reports the solved NTC voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 1, 8, 0, 2),
            expected_code(diode_v),
            "ADC0 AIN2 (PB8) RESULT reports the solved diode voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 1, 4, 1, 6),
            expected_code(divider_v),
            "ADC1 AIN6 (PB4) RESULT reports the solved divider voltage"
        );
        // ADC0 AIN6 is PA6, which no deck drives: the PB4 level must not
        // leak to the same AIN number on the other converter.
        assert_eq!(
            read_pad(&mut machine, 0, 6, 0, 6),
            0,
            "ADC0 AIN6 (PA6) is unrouted and keeps the 0 mV default"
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
        expected_code(1.65),
        "the 25 C NTC divider is exactly half scale on 3.3 V VDDANA"
    );
}

#[test]
fn metro_m4_ntc_diode_divider_reach_adc0_and_adc1_end_to_end() {
    ntc_diode_divider_end_to_end("configs/systems/metro-m4.yaml");
}

#[test]
fn pybadge_ntc_diode_divider_reach_adc0_and_adc1_end_to_end() {
    ntc_diode_divider_end_to_end("configs/systems/pybadge.yaml");
}

/// The routed level reaches the converter only through the pad mux: with PA2
/// left a GPIO the conversion reads 0, and function B exposes the level.
#[test]
fn samd51_conversion_requires_the_pad_to_be_muxed_to_the_adc() {
    let (mut machine, mut session) = bench("configs/systems/metro-m4.yaml");
    session
        .set_signal_number("ui.ntc.temperature_c", 25.0)
        .expect("set generic NTC temperature");
    let cycles = session.cycles_until_boundary(0);
    let (_, errors) = session
        .advance_to(cycles, &mut machine.bus)
        .expect("solve and route the NTC netlist");
    assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

    clock_adc(&mut machine, 0);
    assert_eq!(
        samd51_adc_read(&mut machine, 0, 0),
        0,
        "an unmuxed pad must not carry its routed level into the converter"
    );
    let routed = signal_voltage(&session, "board.analog.pa2_volts");
    assert_eq!(
        read_pad(&mut machine, 0, 2, 0, 0),
        expected_code(routed),
        "muxing PA2 to function B exposes the routed level"
    );
}

const G19A: &str = "configs/systems/onboarding/atsamd51g19a.yaml";
/// ADC0 pads bonded on the 48-pin package (pio/samd51g19a.h).
const G19A_ADC_PADS: &[&str] = &[
    "PA2", "PA3", "PA4", "PA5", "PA6", "PA7", "PA8", "PA9", "PA10", "PA11", "PB2", "PB3", "PB8",
    "PB9",
];

/// The onboarding SAMD51G19A: NTC on PA2 (AIN0) and the diode rerouted to
/// PB3 (AIN15) convert on ADC0; the deck's original PB8 pad stays at 0.
#[test]
fn atsamd51g19a_ntc_and_diode_reach_adc0_end_to_end() {
    let (mut machine, mut session) = bench_deck(G19A, G19A_ADC_PADS, |models| {
        models.retain(|model| model.id != "pb4_divider");
        let diode = models
            .iter_mut()
            .find(|model| model.id == "diode_load_line")
            .expect("deck carries the diode load line");
        diode
            .outputs
            .insert("v_diode".into(), "board.analog.pb3_volts".into());
    });
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "PA2 and PB3 must resolve to ADC0 AIN0 and AIN15"
    );
    let expected_diode_v = diode_load_line_voltage();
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
        assert_eq!(steps.len(), 2, "both netlists cross the 1 us boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&session, "board.analog.pa2_volts");
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.pb3_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );

        let ntc_code = read_pad(&mut machine, 0, 2, 0, 0);
        assert_eq!(
            ntc_code,
            expected_code(ntc_v),
            "ADC0 AIN0 (PA2) RESULT reports the solved NTC voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 1, 3, 0, 15),
            expected_code(diode_v),
            "ADC0 AIN15 (PB3) RESULT reports the solved diode voltage"
        );
        assert_eq!(
            read_pad(&mut machine, 1, 8, 0, 2),
            0,
            "ADC0 AIN2 (PB8) is no longer routed and keeps the 0 mV default"
        );
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "ADC codes track the solved temperature-dependent voltage: {samples:?}"
    );
    assert_eq!(
        samples[1].1,
        expected_code(1.65),
        "the 25 C NTC divider is exactly half scale on 3.3 V VDDANA"
    );
}

/// PB4 is an ADC1 pad on the J19A but is not bonded on the 48-pin package:
/// the unchanged deck's divider must be refused, not routed.
#[test]
fn atsamd51g19a_refuses_the_unbonded_pb4_pad() {
    let (_machine, session) = bench_deck(G19A, G19A_ADC_PADS, |_| {});
    assert_eq!(
        session.binding_errors(),
        &[RoutingError::NoAdcChannel {
            path: "board.analog.pb4_volts".into(),
            pad: "pb4".into(),
        }],
        "the G19A has no PB4 ADC input: the router must say so"
    );
}
