// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic NTC and Shockley diode netlists drive Apollo4 Plus EVB ADCSE2/3.
//! The board routes GPIO17/16 through its descriptor, the co-simulation solves
//! each circuit, and the software-triggered GPADC FIFO returns the quantized
//! node voltages through firmware-visible MMIO registers.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::Bus;
use std::path::Path;

const ADC_BASE: u64 = 0x4003_8000;
const CFG_ADCEN_DFIFORDEN_SW_24MHZ: u32 = (1 << 0) | (1 << 12) | (0b111 << 16) | (0b10 << 24);
const SLOT0_ENABLE_12BIT_TRACKING_37_CYCLES: u32 = 1 | (0x20 << 18);
const CALCTRL_HAL_STARTUP_DELAYS: u32 = 0xFFFFF;
const SW_TRIGGER_KEY: u32 = 0x37;
const VREF_MV: f64 = 1190.0;

fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

fn diode_load_line_voltage() -> f64 {
    const SUPPLY_V: f64 = 1.0;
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
    let (mut low, mut high) = (0.0, 1.0);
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

/// Configure slot 0, issue the software scan trigger, and read its FIFO
/// sample. The HAL-compatible path returns a 12.6 fixed-point value, so the
/// high twelve bits of FIFO.DATA are the integer ADC code.
fn sample_external_channel(bus: &mut SystemBus, channel: u8) -> u32 {
    bus.write_u32(ADC_BASE, CFG_ADCEN_DFIFORDEN_SW_24MHZ)
        .expect("configure GPADC for 24 MHz software scans");
    bus.write_u32(ADC_BASE + 0x118, CALCTRL_HAL_STARTUP_DELAYS)
        .expect("configure the HAL startup isolation and reset delays");
    bus.write_u32(
        ADC_BASE + 0x0C,
        SLOT0_ENABLE_12BIT_TRACKING_37_CYCLES | (u32::from(channel) << 8),
    )
    .expect("enable slot 0 and select external ADCSE input");
    bus.write_u32(ADC_BASE + 0x08, SW_TRIGGER_KEY)
        .expect("issue GPADC software trigger");

    let sample = bus
        .read_u32(ADC_BASE + 0x3C)
        .expect("read and pop firmware-visible ADC FIFO sample");
    assert_eq!((sample >> 20) & 0xFF, 1, "one slot result is queued");
    assert_eq!((sample >> 28) & 0x7, 0, "the result came from slot 0");
    assert_eq!(
        (bus.read_u32(ADC_BASE + 0x38).expect("read FIFO status") >> 20) & 0xFF,
        0,
        "FIFOPR read popped the result when DFIFORDEN is set"
    );
    (sample & 0x000F_FFFF) >> 6
}

fn expected_adc_code(voltage_v: f64) -> u32 {
    let millivolts = (voltage_v * 1000.0).round();
    (millivolts * 4096.0 / VREF_MV).floor().clamp(0.0, 4095.0) as u32
}

#[test]
fn apollo4p_evb_ntc_and_diode_solve_and_reach_adc_fifo_end_to_end() {
    let board_path = root("configs/systems/apollo4p-evb.yaml");
    let mut board = SystemManifest::from_file(&board_path).expect("load Apollo4 Plus EVB");
    assert_eq!(board.name, "apollo4p-evb");
    let deck =
        SystemManifest::from_file(root("examples/apollo4p-evb/analog-ntc-diode-system.yaml"))
            .expect("load generic NTC and diode netlists");
    board.cosim_models = deck.cosim_models;

    let chip_path = board_path.parent().unwrap().join(&board.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load AMAP42KP descriptor");
    for (pad, channel) in [("GPIO17", 2), ("GPIO16", 3)] {
        assert_eq!(chip.analog_pins[pad].peripheral, "adc");
        assert_eq!(chip.analog_pins[pad].channel, channel);
    }
    let mut bus = SystemBus::from_config(&chip, &board).expect("build Apollo4 Plus bus");
    let mut session = CosimSession::new(&board.cosim_models, Path::new("."), &bus)
        .expect("build co-simulation session")
        .expect("both analog netlists are declared");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "both generic decks resolve through GPIO17/16 to ADC channels 2/3"
    );

    let mut cycles = 0;
    let mut ntc_samples = Vec::new();
    let expected_diode_v = diode_load_line_voltage();
    for temperature_c in [-20.0_f64, 25.0, 85.0] {
        session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .expect("set NTC temperature");
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session
            .advance_to(cycles, &mut bus)
            .expect("solve and route both analog netlists");
        assert_eq!(steps.len(), 2, "both netlists cross the 1 us boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&session, "board.analog.gpio17_volts");
        let expected_ntc_v = 1.0 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.gpio16_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );
        assert!(
            ntc_v < 1.19 && diode_v < 1.19,
            "both circuits stay in ADC range"
        );

        assert_eq!(
            sample_external_channel(&mut bus, 2),
            expected_adc_code(ntc_v),
            "ADCSE2/slot 0 reports the solved NTC voltage"
        );
        assert_eq!(
            sample_external_channel(&mut bus, 3),
            expected_adc_code(diode_v),
            "ADCSE3/slot 0 reports the solved diode voltage"
        );
        ntc_samples.push((ntc_v, expected_adc_code(ntc_v)));
    }
    assert!(
        ntc_samples[2].0 > ntc_samples[1].0 && ntc_samples[1].0 > ntc_samples[0].0,
        "the NTC divider voltage rises with temperature: {ntc_samples:?}"
    );
    assert!(
        ntc_samples[2].1 > ntc_samples[1].1 && ntc_samples[1].1 > ntc_samples[0].1,
        "ADC codes track the solved temperature-dependent voltage: {ntc_samples:?}"
    );
}
