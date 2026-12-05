// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! The Calliope mini 1.x and micro:bit V1 expose P0.02 and P0.03. Reuse the
//! micro:bit V2 circuit decks on those same pads. On the nRF51822 they reach
//! AIN3 and AIN4 and the nRF51 ADC, with a different register interface.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::path::Path;

const ADC_BASE: u64 = 0x4000_7000;
const GUEST_PC: u32 = 0x2000_0100;
const NTC_SIGNAL: &str = "board.analog.p0.02_volts";
const DIODE_SIGNAL: &str = "board.analog.p0.03_volts";

fn adc_machine(mut bus: SystemBus) -> Machine<CortexM> {
    // r0 = TASKS_START, r1 = EVENTS_END, r2 = RESULT. The guest starts
    // each conversion, waits for completion, reads the result and clears END.
    let thumb = [
        0x2301, // movs r3, #1
        0x6003, // str r3, [r0]
        0x680b, // poll: ldr r3, [r1]
        0x2b00, // cmp r3, #0
        0xd0fc, // beq poll
        0x6814, // ldr r4, [r2]
        0x2300, // movs r3, #0
        0x600b, // str r3, [r1]
        0xe7fe, // b .
    ];
    for (index, instruction) in thumb.into_iter().enumerate() {
        bus.write_u16(u64::from(GUEST_PC) + 2 * index as u64, instruction)
            .expect("install the Thumb conversion loop in RAM");
    }
    let (mut cpu, _) = configure_cortex_m(&mut bus);
    cpu.r0 = ADC_BASE as u32;
    cpu.r1 = (ADC_BASE + 0x100) as u32;
    cpu.r2 = (ADC_BASE + 0x508) as u32;
    cpu.sp = 0x2000_4000;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

fn adc_sample(machine: &mut Machine<CortexM>, channel: u8) -> u32 {
    // CONFIG: 10 bits, 1/3 input prescale, 1.2 V bandgap, one-hot PSEL.
    let config = 2 | (2 << 2) | (1 << (8 + u32::from(channel)));
    machine.bus.write_u32(ADC_BASE + 0x504, config).unwrap();
    machine.bus.write_u32(ADC_BASE + 0x500, 1).unwrap();
    machine.cpu.pc = GUEST_PC;
    machine.cpu.r4 = u32::MAX;
    machine.run(Some(48)).expect("execute the ADC polling loop");
    assert_eq!(machine.cpu.pc, GUEST_PC + 16, "guest completed the sample");
    assert_eq!(machine.bus.read_u32(ADC_BASE + 0x100).unwrap(), 0);
    machine.cpu.r4
}

fn voltage(session: &CosimSession, signal: &str) -> f64 {
    match session.signals().get(signal) {
        Some(CosimSignalValue::F64(v)) => *v,
        other => panic!("expected a solved voltage at {signal}, got {other:?}"),
    }
}

fn expected_code(volts: f64) -> u32 {
    let millivolts = (volts * 1000.0).round() as u32;
    millivolts * 1024 / 3600
}

fn check_board(system: &str) {
    let path = root(system);
    let mut profile = SystemManifest::from_file(&path).unwrap();
    let deck = SystemManifest::from_file(root("examples/microbit-v2/analog-ntc-diode-system.yaml"))
        .expect("load the generic thermistor and diode decks");
    profile.cosim_models = deck.cosim_models;
    let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&profile.chip)).unwrap();
    let mut machine = adc_machine(SystemBus::from_config(&chip, &profile).unwrap());
    let mut session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .unwrap()
        .expect("build the analog session");
    let binding_errors = session.binding_errors();
    assert!(binding_errors.is_empty(), "{system}: {binding_errors:?}");

    let mut cycles = 0;
    let mut ntc_codes = Vec::new();
    let mut diode_codes = Vec::new();
    for temperature_c in [-20.0, 25.0, 85.0] {
        session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .unwrap();
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session.advance_to(cycles, &mut machine.bus).unwrap();
        assert_eq!(steps.len(), 2, "{system}: both circuits must solve");
        assert!(errors.is_empty(), "{system}: {errors:?}");

        let ntc_v = voltage(&session, NTC_SIGNAL);
        let r_ntc = 10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp();
        let expected_v = 3.3 * 10_000.0 / (r_ntc + 10_000.0);
        assert!((ntc_v - expected_v).abs() < 1e-9, "{system}: {ntc_v} V");

        // Check the diode's independent Shockley load line, accounting for
        // both the 1 kΩ limit resistor and the 0.568 Ω junction series resistance.
        let diode_v = voltage(&session, DIODE_SIGNAL);
        assert!((0.55..0.75).contains(&diode_v), "{system}: {diode_v} V");
        let load_current = (3.3 - diode_v) / 1000.0;
        let junction_v = diode_v - load_current * 0.568;
        let thermal_v = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;
        let junction_current = 2.52e-9 * (junction_v / (1.752 * thermal_v)).exp_m1();
        assert!((load_current - junction_current).abs() < 1e-7);

        let ntc = adc_sample(&mut machine, 3);
        let diode = adc_sample(&mut machine, 4);
        assert_eq!(ntc, expected_code(ntc_v), "{system}: P0.02 / AIN3");
        assert_eq!(diode, expected_code(diode_v), "{system}: P0.03 / AIN4");
        ntc_codes.push(ntc);
        diode_codes.push(diode);
    }
    assert!(ntc_codes.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(diode_codes.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(adc_sample(&mut machine, 2), 0, "{system}: undriven AIN2");
}

#[test]
fn calliope_mini_v1_samples_solved_ntc_and_diode() {
    check_board("configs/systems/calliope-mini-v1.yaml");
}

#[test]
fn microbit_v1_samples_solved_ntc_and_diode() {
    check_board("configs/systems/microbit-v1.yaml");
}
