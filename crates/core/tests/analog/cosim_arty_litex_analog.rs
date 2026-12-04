// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue};
use labwired_core::Bus;
use std::path::Path;

const SYSTEM: &str = "configs/systems/arty-litex-vexriscv.yaml";
const CAS_LEDS: u64 = 0x6000_6800;
const CAS_SWITCHES: u64 = 0x6000_6804;
const IO_RAIL_V: f64 = 3.3;

// Digilent Arty A7 E.2 schematic sheets 1 and 2. Vcontact represents the
// selected SPDT rail. Rprobe represents a 10 MΩ input resistance. The diode
// card is a generic LED approximation because the schematic gives no curve.
const ANALOG_CIRCUIT: &str = r#"
name: arty-analog-test
chip: arty-litex-vexriscv
cosim_models:
  - id: board_circuit
    adapter: analog
    step_ns: 1000
    inputs:
      led_drive: board.gpio_pad_volts.ld4
      switch_contact: ui.sw0.contact_v
    outputs:
      switch_pad: board.gpio_in.sw0
      led_anode: probe.ld4_anode_v
      led_current: probe.ld4_current_a
    config:
      netlist_text: |
        Vled ld4 0 dc 0
        R81 ld4 anode 330
        D4 anode 0 LED
        .model LED D(IS=1e-18 N=2)
        Vcontact contact 0 dc 0
        R34 contact sw0 10k
        Rprobe sw0 0 10meg
      probes:
        switch_pad: v(sw0)
        led_anode: v(anode)
        led_current: i(D4)
      sources:
        led_drive: Vled
        switch_contact: Vcontact
"#;

fn signal_number(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(number)) => *number,
        other => panic!("expected a solved sample at {path}, got {other:?}"),
    }
}

#[test]
fn arty_led_and_slide_switch_run_through_the_litex_cas_pads() {
    let path = root(SYSTEM);
    let mut profile = SystemManifest::from_file(&path).unwrap();
    let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&profile.chip)).unwrap();
    let analog_profile: SystemManifest = serde_yaml::from_str(ANALOG_CIRCUIT).unwrap();
    profile.cosim_models = analog_profile.cosim_models;

    let mut bus = SystemBus::from_config(&chip, &profile).unwrap();
    let mut session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
        .unwrap()
        .unwrap();
    assert!(
        session.binding_errors().is_empty(),
        "{:?}",
        session.binding_errors()
    );

    let unrouted_switches = bus.read_u32(CAS_SWITCHES).unwrap() & !1;
    let mut cycles = 0;
    // Exercise both contact rails and sweep the source through the input
    // thresholds. The 1.5 V cases check the model's history in the band.
    let cases = [
        (false, 0.0, false),
        (false, 1.5, false),
        (false, 2.1, true),
        (true, IO_RAIL_V, true),
        (true, 1.5, true),
        (true, 0.75, false),
    ];
    for (led_on, contact_v, expected_switch_high) in cases {
        let led_drive_v = if led_on { IO_RAIL_V } else { 0.0 };
        bus.write_u32(CAS_LEDS, u32::from(led_on)).unwrap();
        session
            .set_signal_number("ui.sw0.contact_v", contact_v)
            .unwrap();
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session.advance_to(cycles, &mut bus).unwrap();
        assert_eq!(steps.len(), 1);
        assert!(errors.is_empty(), "{errors:?}");

        let sw0_v = signal_number(&session, "board.gpio_in.sw0");
        let divider_v = contact_v * 10_000_000.0 / (10_000_000.0 + 10_000.0);
        assert!((sw0_v - divider_v).abs() < 1e-6, "SW0: {sw0_v} V");
        assert_eq!(
            bus.read_u32(CAS_SWITCHES).unwrap(),
            unrouted_switches | u32::from(expected_switch_high),
            "SW0 at {sw0_v} V must respect the input thresholds without changing its neighbors"
        );

        let anode_v = signal_number(&session, "probe.ld4_anode_v");
        let led_current = signal_number(&session, "probe.ld4_current_a");
        let resistor_current = (led_drive_v - anode_v) / 330.0;
        assert!(
            (led_current - resistor_current).abs() < 1e-8,
            "LD4 load line"
        );
        let thermal_voltage = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;
        let diode_current = 1e-18 * (anode_v / (2.0 * thermal_voltage)).exp_m1();
        assert!((led_current - diode_current).abs() < 1e-8, "LD4 junction");
        if led_on {
            assert!(
                (0.003..0.006).contains(&led_current),
                "LD4 on: {led_current} A"
            );
        } else {
            assert!(led_current.abs() < 1e-9, "LD4 off: {led_current} A");
        }
    }
}
