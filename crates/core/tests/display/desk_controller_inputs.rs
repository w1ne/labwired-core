// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Public part ids/channels must reach the Uno's ADC and GPIO, not merely
//! appear in catalog metadata. Uses the committed real Arduino-core sketch
//! that prints analogRead(A0) and digitalRead(D2), with its wiring replaced.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use labwired_config::{
    ChipDescriptor, DeviceDescriptor, PartPack, SystemManifest, PART_PACK_SCHEMA,
};
use labwired_core::bus::SystemBus;
use labwired_core::cpu::Avr;
use labwired_core::peripherals::components::declarative_analog::DeclarativeAnalogKit;
use labwired_core::peripherals::components::declarative_gpio::DeclarativeGpioDevice;
use labwired_core::sim_input::SimInput;
use labwired_core::Machine;

use super::legacy_contact::{LegacyContact, CHANNELS};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn bus(devices: &str) -> SystemBus {
    build_bus(&manifest(devices)).unwrap()
}

fn manifest(devices: &str) -> SystemManifest {
    SystemManifest::from_yaml(&format!(
        "name: desk-inputs\nchip: atmega328p\nexternal_devices:\n{devices}"
    ))
    .unwrap()
}

fn build_bus(manifest: &SystemManifest) -> anyhow::Result<SystemBus> {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328p.yaml")).unwrap();
    SystemBus::from_config(&chip, manifest)
}

struct Rig {
    machine: Machine<Avr>,
    serial: Arc<Mutex<Vec<u8>>>,
}

impl Rig {
    fn new(devices: &str) -> Self {
        let image =
            labwired_loader::load_elf(&root().join("tests/fixtures/avr/arduino-uno-io.elf"))
                .unwrap();
        let mut cpu = Avr::new();
        cpu.load_program_image(&image);
        let serial = Arc::new(Mutex::new(Vec::new()));
        cpu.set_serial_sink(serial.clone());
        Self {
            machine: Machine::new(cpu, bus(devices)),
            serial,
        }
    }

    fn reading(&mut self, key: &str) -> u32 {
        let initial = self
            .serial
            .lock()
            .unwrap()
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        for _ in 0..3_000_000 {
            self.machine.step().unwrap();
            let serial = self.serial.lock().unwrap();
            // Two lines avoid interpreting a sample acquired before a stimulus
            // but still being transmitted when it was applied.
            if serial.last() == Some(&b'\n')
                && serial.iter().filter(|b| **b == b'\n').count() >= initial + 2
            {
                let text = String::from_utf8_lossy(&serial);
                return text
                    .lines()
                    .last()
                    .unwrap()
                    .split_whitespace()
                    .find_map(|p| p.strip_prefix(key))
                    .unwrap()
                    .parse()
                    .unwrap();
            }
        }
        panic!(
            "Arduino fixture did not produce a fresh reading: {:?}",
            self.serial.lock().unwrap()
        );
    }
}

#[test]
fn joystick_public_channels_reach_both_adc_axes_and_the_push_contact() {
    let mut rig = Rig::new("  - id: joy\n    type: joystick\n    connection: adc\n    config: {x_channel: 1, y_channel: 0, sw_pin: PD2, supply_mv: 5000}\n");
    let inputs = rig.machine.bus.list_inputs();
    for key in ["x", "y", "pressed"] {
        assert_eq!(
            inputs
                .iter()
                .filter(|(id, channel)| id == "joy" && channel.key == key)
                .count(),
            1
        );
    }
    assert!(!inputs
        .iter()
        .any(|(id, ch)| id.contains(':') || ch.key == "position"));
    assert_eq!(rig.reading("A0="), 512);
    for (position, expected) in [(-1.0, 0), (0.5, 768), (1.0, 1023), (0.0, 512)] {
        rig.machine.set_input_on("joy", "y", position).unwrap();
        assert_eq!(rig.reading("A0="), expected);
    }
    rig.machine.set_input_on("joy", "x", -1.0).unwrap();
    let x = rig
        .machine
        .bus
        .analog_inputs
        .iter()
        .find(|a| a.channel == 1)
        .unwrap();
    assert_eq!(x.source.output_mv(), 0);
    assert_eq!(rig.reading("A0="), 512, "moving X must not move Y");
    assert_eq!(rig.reading("D2="), 1);
    rig.machine.set_input_on("joy", "pressed", 1.0).unwrap();
    assert_eq!(rig.reading("D2="), 0);
    assert!(rig.machine.set_input_on("joy", "y", 1.1).is_err());
    assert!(rig.machine.set_input_on("joy:y", "position", 50.0).is_err());
}

#[test]
fn joystick_unwired_outputs_are_not_offered_as_driveable_inputs() {
    let mut bus = bus("  - id: joy\n    type: joystick\n    connection: adc\n    config: {y_channel: 0, supply_mv: 5000}\n");
    let inputs = bus.list_inputs();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].0, "joy");
    assert_eq!(inputs[0].1.key, "y");
    assert!(bus.set_input(Some("joy"), "x", 0.0).is_err());
    assert!(bus.set_input(Some("joy"), "pressed", 1.0).is_err());
}

#[test]
fn adc_divider_scales_offset_and_live_signal() {
    use labwired_core::cpu::CortexM;
    use labwired_core::{AdvanceRequest, Bus, Cpu};

    // The CPU spins on `b .` so that only machine time moves the ADC.
    const SPIN: u32 = 0x2000_0000;
    const RCC_APB2ENR: u64 = 0x4002_3844;
    const ADC1: u64 = 0x4001_2000;

    let chip = ChipDescriptor::from_file(root().join("configs/chips/stm32f446re.yaml")).unwrap();
    let system = SystemManifest::from_yaml(
        "name: divider
chip: stm32f446re
external_devices:
  - id: current
    type: acs712
    connection: adc1
    config: {channel: 0, adc_gain: 0.6666666666666666}",
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &system).unwrap();
    bus.write_u32(RCC_APB2ENR, 1 << 8).unwrap();
    // CR2.ADON. SQR3 resets to channel 0.
    bus.write_u32(ADC1 + 0x08, 1).unwrap();
    bus.write_u16(u64::from(SPIN), 0xe7fe).unwrap();
    let mut cpu = CortexM::new();
    cpu.set_pc(SPIN);
    let mut m = Machine::new(cpu, bus);
    // Check initial attachment before any stimulus, then both live edges.
    for (amps, source_mv, mv) in [
        (None, 2500, 1667u32),
        (Some(2.0), 2870, 1913),
        (Some(0.0), 2500, 1667),
    ] {
        if let Some(value) = amps {
            m.bus.set_input(Some("current"), "current", value).unwrap();
        }
        assert_eq!(m.bus.analog_inputs[0].source.output_mv(), source_mv);
        m.bus.write_u32(ADC1 + 0x08, 1 | 1 << 30).unwrap(); // CR2.SWSTART
        m.advance(AdvanceRequest::run(Some(2_000))).unwrap();
        assert_eq!(m.bus.read_u32(ADC1).unwrap() & 2, 2, "SR.EOC");
        let count = m.bus.read_u32(ADC1 + 0x4c).unwrap() as u16;
        let ma = (f64::from(count) * 3.3 / 4095.0 * 1.5 - 2.5) / 0.185 * 1000.0;
        assert_eq!(u32::from(count), mv * 4095 / 3300, "{ma} mA");
        assert!((ma - amps.unwrap_or_default() * 1000.0).abs() < 10.0);
    }
}

#[test]
fn adc_divider_rejects_invalid_gain() {
    for gain in ["0", "-1", "1.1", ".nan", "invalid"] {
        let system = manifest(&format!(
            "  - id: current\n    type: acs712\n    connection: adc\n    config: {{channel: 0, adc_gain: {gain}}}\n"
        ));
        assert!(build_bus(&system).is_err(), "{gain}");
    }
}

#[test]
fn acs712_current_reaches_analog_read_and_crosses_the_2a_threshold() {
    let mut rig = Rig::new("  - id: current\n    type: acs712\n    connection: adc\n    config: {channel: 0, supply_mv: 5000}\n");
    assert_eq!(rig.reading("A0="), 512, "zero current is VCC/2");
    for (amps, expected_adc) in [(0.5, 531), (2.5, 606), (-2.5, 417)] {
        rig.machine
            .set_input_on("current", "current", amps)
            .unwrap();
        let adc = rig.reading("A0=");
        assert_eq!(adc, expected_adc);
        let measured_ma = ((i64::from(adc) * 5000 / 1023 - 2500) * 1000 / 185).abs();
        assert!((measured_ma as f64 - amps.abs() * 1000.0).abs() < 30.0);
        assert_eq!(measured_ma > 2000, amps.abs() > 2.0);
    }
    assert!(rig.machine.set_input_on("current", "current", 5.1).is_err());
}

#[test]
fn acs712_ratiometric_transfer_matches_datasheet_across_the_signed_range() {
    let kit =
        DeclarativeAnalogKit::from_yaml(labwired_config::embedded_device_yaml("acs712").unwrap())
            .unwrap();
    let mut sensor = kit.build(0).unwrap();
    for supply in [4500.0, 5000.0, 5500.0] {
        sensor.set_supply_mv(supply, Some(5000.0)).unwrap();
        for milliamp in (-5000..=5000).step_by(25) {
            let amps = f64::from(milliamp) / 1000.0;
            sensor.set_input("current", amps).unwrap();
            let expected = ((2500.0 + 185.0 * amps) * supply / 5000.0).round() as u16;
            assert_eq!(
                sensor.output_mv(),
                expected,
                "supply {supply}, current {amps}"
            );
        }
    }
}

fn board_button_manifest(active_high: bool, channel: Option<&str>) -> SystemManifest {
    SystemManifest::from_yaml(&format!(
        "name: board-button\nchip: atmega328p\nwalk_deleted: true\nboard_io:\n  - \
         {{id: btn_d2, kind: button, signal: input, peripheral: portd, pin: 2, \
         active_high: {active_high}, channel: {channel}}}",
        channel = channel.unwrap_or("null"),
    ))
    .unwrap()
}

fn board_button_level(bus: &SystemBus) -> bool {
    let port = bus.find_peripheral_index_by_name("portd").unwrap();
    bus.peripherals[port].dev.read_gpio_input(2).unwrap()
}

#[test]
fn board_io_button_starts_released_and_presses_with_both_polarities() {
    for active_high in [false, true] {
        let mut bus = build_bus(&board_button_manifest(active_high, None)).unwrap();
        assert_eq!(board_button_level(&bus), !active_high);
        for (value, expected) in [(1.0, active_high), (0.49, !active_high), (0.5, active_high)] {
            bus.set_input(Some("btn_d2"), "pressed", value).unwrap();
            assert_eq!(board_button_level(&bus), expected);
        }
        assert!(bus.set_input(Some("btn_d2"), "pressed", 1.1).is_err());
        assert_eq!(board_button_level(&bus), active_high);
    }
}

#[test]
fn board_io_button_exposes_only_its_named_channel() {
    let mut bus = build_bus(&board_button_manifest(false, Some("obstacle"))).unwrap();
    assert_eq!(
        bus.list_inputs(),
        vec![("btn_d2".into(), CHANNELS[1].clone())]
    );
    assert!(board_button_level(&bus));
    bus.set_input(Some("btn_d2"), "obstacle", 1.0).unwrap();
    assert!(!board_button_level(&bus));
    assert_eq!(
        bus.set_input(Some("btn_d2"), "pressed", 0.0)
            .unwrap_err()
            .to_string(),
        "no attached input device exposes channel 'btn_d2/pressed'"
    );
    assert!(!board_button_level(&bus));
    bus.set_input(Some("btn_d2"), "obstacle", 0.0).unwrap();
    assert!(board_button_level(&bus));
}

#[test]
fn board_io_button_without_a_channel_exposes_pressed_only() {
    // Parity with the pre-V3 `Button`: a binding that names no channel answers
    // to `pressed` and nothing else, so a plain button cannot be driven as an
    // obstacle or field sensor just because one descriptor serves them all.
    let mut bus = build_bus(&board_button_manifest(false, None)).unwrap();
    assert_eq!(
        bus.list_inputs(),
        vec![("btn_d2".to_string(), CHANNELS[0].clone())]
    );
    for (value, level) in [(1.0, false), (0.0, true), (1.0, false)] {
        bus.set_input(Some("btn_d2"), "pressed", value).unwrap();
        assert_eq!(board_button_level(&bus), level, "pressed={value}");
    }
    assert_eq!(
        bus.set_input(Some("btn_d2"), "obstacle", 1.0)
            .unwrap_err()
            .to_string(),
        "no attached input device exposes channel 'btn_d2/obstacle'"
    );
}

#[test]
fn board_io_button_rejects_unknown_stimulus_channels() {
    let mut bus = build_bus(&board_button_manifest(false, None)).unwrap();
    assert_eq!(
        bus.set_input(Some("btn_d2"), "bogus", 1.0)
            .unwrap_err()
            .to_string(),
        "no attached input device exposes channel 'btn_d2/bogus'"
    );
}

#[test]
fn board_io_button_with_an_unknown_channel_falls_back_to_pressed() {
    // The deleted `Button` resolved an unrecognised channel name to `pressed`
    // rather than minting a channel nobody can drive — attach must not fail the
    // whole board over a stale canvas label.
    let mut bus = build_bus(&board_button_manifest(false, Some("bogus"))).unwrap();
    assert_eq!(
        bus.list_inputs(),
        vec![("btn_d2".to_string(), CHANNELS[0].clone())]
    );
    assert!(board_button_level(&bus));
    bus.set_input(Some("btn_d2"), "pressed", 1.0).unwrap();
    assert!(!board_button_level(&bus));
}

#[test]
fn board_io_button_attaches_to_a_descriptor_that_renames_its_output_role() {
    // Attach proves acceptance with the generic initializer, so a pack may name
    // its output `CONTACT` instead of `SIG` and still reach the binding's pad.
    let yaml = labwired_config::embedded_device_yaml("pushbutton")
        .unwrap()
        .replace("SIG", "CONTACT");
    let mut renamed = DeviceDescriptor::from_yaml(&yaml).unwrap();
    assert_eq!(renamed.behavior.outputs, ["CONTACT"]);
    renamed.schema = Some(PART_PACK_SCHEMA.into());
    renamed.overrides = Some(renamed.r#type.clone());
    let mut manifest = board_button_manifest(false, None);
    manifest.parts.push(PartPack::Inline(Box::new(renamed)));
    let mut bus = build_bus(&manifest).unwrap();
    assert!(board_button_level(&bus), "released contact models the pull");
    for (value, level) in [(1.0, false), (0.0, true)] {
        bus.set_input(Some("btn_d2"), "pressed", value).unwrap();
        assert_eq!(board_button_level(&bus), level, "pressed={value}");
    }
}

#[test]
fn push_button_placed_as_a_device_drives_its_own_pad() {
    // The board_io `kind: button` binding is not the only way in: a system.yaml
    // can attach the same descriptor directly, and it must still reach the pad
    // the config names.
    let mut rig = Rig::new(
        "  - id: start\n    type: pushbutton\n    connection: gpio\n    config: {pin: PD4, active_high: false}\n",
    );
    let portd = rig
        .machine
        .bus
        .find_peripheral_index_by_name("portd")
        .unwrap();
    let level = |bus: &SystemBus| bus.peripherals[portd].dev.read_gpio_input(4).unwrap();
    assert!(level(&rig.machine.bus));
    rig.machine
        .bus
        .set_input(Some("start"), "pressed", 1.0)
        .unwrap();
    assert!(!level(&rig.machine.bus));
    rig.machine
        .bus
        .set_input(Some("start"), "pressed", 0.0)
        .unwrap();
    assert!(level(&rig.machine.bus));
}

#[test]
fn limit_switch_no_nc_share_one_press_and_reach_the_sketch() {
    let mut rig = Rig::new("  - id: upper\n    type: limit-switch\n    connection: gpio\n    config: {no_pin: PD2, nc_pin: PD3, common_high: false}\n");
    let portd = rig
        .machine
        .bus
        .find_peripheral_index_by_name("portd")
        .unwrap();
    assert_eq!(
        rig.machine
            .bus
            .list_inputs()
            .iter()
            .filter(|(id, c)| id == "upper" && c.key == "pressed")
            .count(),
        1
    );
    assert_eq!(rig.reading("D2="), 1);
    assert_eq!(
        rig.machine.bus.peripherals[portd].dev.read_gpio_input(3),
        Some(false)
    );
    rig.machine.set_input_on("upper", "pressed", 1.0).unwrap();
    // Both poles update immediately, before any instruction executes.
    assert_eq!(
        rig.machine.bus.peripherals[portd].dev.read_gpio_input(2),
        Some(false)
    );
    assert_eq!(
        rig.machine.bus.peripherals[portd].dev.read_gpio_input(3),
        Some(true)
    );
    assert_eq!(rig.reading("D2="), 0);
    rig.machine.set_input_on("upper", "pressed", 0.0).unwrap();
    assert_eq!(rig.reading("D2="), 1);
    assert_eq!(
        rig.machine.bus.peripherals[portd].dev.read_gpio_input(3),
        Some(false)
    );
}

#[test]
fn limit_switch_nc_only_and_high_common_have_the_opposite_polarity() {
    for (key, common_high, rest, pressed) in [
        ("nc_pin", false, false, true),
        ("no_pin", true, false, true),
        ("nc_pin", true, true, false),
    ] {
        let mut bus = bus(&format!("  - id: stop\n    type: limit-switch\n    connection: gpio\n    config: {{{key}: PD2, common_high: {common_high}}}\n"));
        let portd = bus.find_peripheral_index_by_name("portd").unwrap();
        assert_eq!(bus.peripherals[portd].dev.read_gpio_input(2), Some(rest));
        bus.set_input(Some("stop"), "pressed", 1.0).unwrap();
        assert_eq!(bus.peripherals[portd].dev.read_gpio_input(2), Some(pressed));
    }
}

fn switch_placement(config: &str) -> String {
    format!(
        "  - id: stop\n    type: limit-switch\n    connection: gpio\n    config: {{{config}}}\n"
    )
}

fn stop_levels(bus: &SystemBus) -> [Option<bool>; 2] {
    let port = bus.find_peripheral_index_by_name("portd").unwrap();
    [2, 3].map(|pin| bus.peripherals[port].dev.read_gpio_input(pin))
}

#[test]
fn limit_switch_first_stimulus_redrives_the_pad_once_after_polling() {
    let mut rig = Rig::new(&switch_placement("no_pin: PD2"));
    assert_eq!(rig.reading("D2="), 1, "released at startup");
    assert!(SystemBus::drive_pin_input(
        &mut rig.machine.bus,
        "PD2",
        false
    ));
    assert_eq!(rig.reading("D2="), 0, "firmware sees the external drive");

    let bus = &mut rig.machine.bus;
    let now = bus.current_cycle;
    let mut device = bus.gpio_devices.pop().unwrap();
    device.service(bus, now);
    bus.gpio_devices.push(device);
    assert_eq!(
        stop_levels(bus)[0],
        Some(false),
        "idle service leaves the pad alone"
    );
    assert!(bus.set_input(Some("stop"), "pressed", -1.0).is_err());

    bus.set_input(Some("stop"), "pressed", 0.0).unwrap();
    assert_eq!(
        stop_levels(bus)[0],
        Some(true),
        "first stimulus restores the pad"
    );

    assert!(SystemBus::drive_pin_input(bus, "PD2", false));
    bus.set_input(Some("stop"), "pressed", 0.0).unwrap();
    assert_eq!(
        stop_levels(bus)[0],
        Some(false),
        "same-level stimulus stays quiet"
    );
    bus.set_input(Some("stop"), "pressed", 1.0).unwrap();
    bus.set_input(Some("stop"), "pressed", 0.0).unwrap();
    assert_eq!(
        stop_levels(bus)[0],
        Some(true),
        "a later transition still delivers"
    );
}

// The deleted kit attached the contact with NO first when both were
// present. Run it on a separate MCU bus to compare real pad readback.
fn legacy_switch(contacts: &[(&str, bool)]) -> SystemBus {
    let mut bus = bus("  []\n");
    attach_legacy_switch(&mut bus, contacts);
    bus
}

fn attach_legacy_switch(bus: &mut SystemBus, contacts: &[(&str, bool)]) {
    let &(first_pin, first_polarity) = contacts.first().unwrap();
    let first = SystemBus::resolve_pin_idr_pub(bus, first_pin).unwrap();
    let mut button = LegacyContact::new("stop".into(), first, first_polarity);
    for &(pin, active_high) in &contacts[1..] {
        button.add_contact(
            SystemBus::resolve_pin_idr_pub(bus, pin).unwrap(),
            active_high,
        );
    }
    for &(pin, active_high) in contacts {
        assert!(SystemBus::drive_pin_input(bus, pin, !active_high));
    }
    bus.gpio_devices.push(Box::new(button));
}

#[test]
fn limit_switch_flushes_pending_contacts_on_unrelated_stimulus_like_legacy() {
    let current = "  - id: current\n    type: acs712\n    connection: adc\n    config: {channel: 0, supply_mv: 5000}\n";
    let devices = switch_placement("no_pin: PD2, nc_pin: PD3") + current;
    let mut migrated = Machine::new(Avr::new(), bus(&devices));
    let mut legacy_bus = bus(current);
    attach_legacy_switch(&mut legacy_bus, &[("PD2", false), ("PD3", true)]);
    let mut legacy = Machine::new(Avr::new(), legacy_bus);

    let mut ordinary_manifest = manifest(&devices);
    let mut opt_out = DeviceDescriptor::embedded("limit-switch").unwrap().unwrap();
    opt_out.schema = Some(PART_PACK_SCHEMA.into());
    opt_out.overrides = Some(opt_out.r#type.clone());
    opt_out.behavior.redrive_on_first_input = None;
    ordinary_manifest
        .parts
        .push(PartPack::Inline(Box::new(opt_out)));
    let mut ordinary = build_bus(&ordinary_manifest).unwrap();

    let released = [Some(true), Some(false)];
    let overridden = [Some(false), Some(true)];
    let override_contacts = |bus: &mut SystemBus| {
        assert!(SystemBus::drive_pin_input(bus, "PD2", false));
        assert!(SystemBus::drive_pin_input(bus, "PD3", true));
    };
    for bus in [&mut legacy.bus, &mut migrated.bus, &mut ordinary] {
        assert_eq!(stop_levels(bus), released);
        override_contacts(bus);
        bus.resolve_input(Some("current"), "current").unwrap();
        assert!(bus.set_input(Some("current"), "current", 5.1).is_err());
        assert_eq!(
            stop_levels(bus),
            overridden,
            "polling and rejection leave the drive pending"
        );
        bus.set_input(Some("current"), "current", 0.5).unwrap();
    }
    assert_eq!(stop_levels(&legacy.bus), released);
    assert_eq!(
        stop_levels(&migrated.bus),
        stop_levels(&legacy.bus),
        "the first unrelated stimulus restores both contacts"
    );
    assert_eq!(stop_levels(&ordinary), overridden);

    for machine in [&mut legacy, &mut migrated] {
        machine.reset_node().unwrap();
        let bus = &mut machine.bus;
        override_contacts(bus);
        bus.set_input(Some("current"), "current", 1.0).unwrap();
        bus.set_input(Some("stop"), "pressed", 0.0).unwrap();
        assert_eq!(
            stop_levels(bus),
            overridden,
            "later stimuli leave the pads alone after reset"
        );
    }
}

/// Two contacts on one pad must give a level that is a function of the claims on
/// that pad, not of the order the two devices were attached in.
///
/// The legacy contact restored its own relaxed level on the first unrelated
/// stimulus, so with two contacts the pad came out whichever device the bus
/// happened to service last: the very same electrical state reads `false` or
/// `true` below depending only on which contact was attached last. Parity with
/// that is parity with a race, so the migrated bus is asserted against the
/// arbitration the descriptors state instead: `PD2` carries the limit switch's
/// normally-closed `NC` contact (closed to COM, so a real connection to the
/// ground rail) and the joystick's `sw` contact (open while released, so a wire
/// that is not connected and only shows the harness pull). A closed contact
/// always wins against an open one, and two open ones agree on the pull.
#[test]
fn limit_switch_shared_pad_arbitrates_independently_of_attachment_order() {
    let current = "  - id: current\n    type: acs712\n    connection: adc\n    config: {channel: 0, supply_mv: 5000}\n";
    let joystick =
        "  - id: joy\n    type: joystick\n    connection: adc\n    config: {sw_pin: PD2}\n";
    let switch = switch_placement("nc_pin: PD2");

    // (label, queued presses, stimulus, level `PD2` must read)
    let cases: [(&str, &[&str], &str, f64, bool); 5] = [
        // `NC` closed to COM (GND) beats the joystick's open contact.
        ("both contacts released", &[], "current", 0.5, false),
        // `NC` opens; both contacts are now open wires, so the pull reads high.
        ("switch pressed", &[], "stop", 1.0, true),
        // The joystick closes to GND while `NC` is open: still a real connection.
        ("both pressed", &["joy", "stop"], "current", 0.5, false),
        // The joystick closes to GND over a closed `NC` — they agree.
        ("joystick pressed", &["joy"], "current", 0.5, false),
        // An unrelated stimulus must not disturb the pad.
        ("unrelated stimulus", &[], "current", 0.5, false),
    ];

    for (label, queued, component, value, expected) in cases {
        for (order, placements) in [
            ("switch first", [switch.as_str(), joystick]),
            ("joystick first", [joystick, switch.as_str()]),
        ] {
            let mut bus = bus(&[current, placements[0], placements[1]].concat());
            for &id in queued {
                bus.gpio_devices
                    .iter_mut()
                    .find(|device| device.id() == id)
                    .unwrap()
                    .as_sim_input()
                    .set_input("pressed", 1.0)
                    .unwrap();
            }
            let channel = if component == "current" {
                "current"
            } else {
                "pressed"
            };
            bus.set_input(Some(component), channel, value).unwrap();
            assert_eq!(stop_levels(&bus)[0], Some(expected), "{label}, {order}");
        }
    }

    // The oracle the previous version of this test used flipped its answer on
    // attachment order alone, which is why it is not carried forward.
    let mut observed = Vec::new();
    for swapped in [false, true] {
        let mut legacy = bus(&[current, joystick].concat());
        attach_legacy_switch(&mut legacy, &[("PD2", true)]);
        if swapped {
            legacy.gpio_devices.swap(0, 1);
        }
        legacy.set_input(Some("current"), "current", 0.5).unwrap();
        observed.push(stop_levels(&legacy)[0]);
    }
    assert_ne!(
        observed[0], observed[1],
        "legacy reads one electrical state two ways; that is the race being replaced"
    );
}

/// A contact that opens again restores the pad to what the pad's *remaining*
/// claims say — never to the level it last drove. Here that means the pad falls
/// back to the harness pull while the other contact is also open, and back to
/// the switch's ground connection as soon as it closes.
#[test]
fn released_contact_restores_the_pad_to_the_remaining_claims() {
    let mut bus = bus(&[
        "  - id: current\n    type: acs712\n    connection: adc\n    config: {channel: 0, supply_mv: 5000}\n",
        &switch_placement("nc_pin: PD2"),
        "  - id: joy\n    type: joystick\n    connection: adc\n    config: {sw_pin: PD2}\n",
    ]
    .concat());
    let pad = |bus: &SystemBus| stop_levels(bus)[0];

    assert_eq!(pad(&bus), Some(false), "NC holds the pad at ground");
    bus.set_input(Some("joy"), "pressed", 1.0).unwrap();
    assert_eq!(pad(&bus), Some(false), "the joystick closes the same way");
    bus.set_input(Some("stop"), "pressed", 1.0).unwrap();
    assert_eq!(
        pad(&bus),
        Some(false),
        "NC opens, the joystick still holds it"
    );
    bus.set_input(Some("joy"), "pressed", 0.0).unwrap();
    assert_eq!(
        pad(&bus),
        Some(true),
        "both contacts open: the pad is a pull, not the joystick's last drive"
    );
    bus.set_input(Some("stop"), "pressed", 0.0).unwrap();
    assert_eq!(pad(&bus), Some(false), "NC closes again and owns the pad");
}

#[test]
fn limit_switch_matches_legacy_contact_and_input_telemetry() {
    for (config, contacts) in [
        (
            "no_pin: pd2, nc_pin: PD3, pressed: 1, powered: false",
            &[("PD2", false), ("PD3", true)][..],
        ),
        (
            "no_pin: PD2, nc_pin: PD3, common_high: true",
            &[("PD2", true), ("PD3", false)][..],
        ),
        (
            "no_pin: PD2, nc_pin: 3, common_high: 'true'",
            &[("PD2", false)][..],
        ),
        ("nc_pin: pd3, common_high: true", &[("PD3", false)][..]),
    ] {
        let mut migrated = bus(&switch_placement(config));
        let mut legacy = legacy_switch(contacts);
        assert_eq!(
            migrated.gpio_devices_of::<DeclarativeGpioDevice>().count(),
            1
        );
        assert!(!migrated.requires_cycle_accurate());
        assert_eq!(migrated.list_inputs(), legacy.list_inputs());
        assert_eq!(
            migrated.resolve_input(None, "pressed").unwrap(),
            CHANNELS[0]
        );
        assert_eq!(
            stop_levels(&migrated),
            stop_levels(&legacy),
            "boot: {config}"
        );

        let just_below_half = f64::from_bits(0.5_f64.to_bits() - 1);
        for value in [
            0.0,
            just_below_half,
            0.5,
            0.51,
            1.0,
            -0.01,
            1.01,
            just_below_half,
            0.0,
        ] {
            let actual = migrated.set_input(Some("stop"), "pressed", value);
            assert_eq!(actual, legacy.set_input(Some("stop"), "pressed", value));
            assert_eq!(
                stop_levels(&migrated),
                stop_levels(&legacy),
                "{config}, pressed={value}"
            );
        }
        assert_eq!(
            migrated.set_input(Some("stop"), "motion", 1.0),
            legacy.set_input(Some("stop"), "motion", 1.0)
        );
    }
}

#[test]
fn limit_switch_negative_control_detects_nc_stuck_at_rest() {
    let mut manifest = manifest(&switch_placement("no_pin: PD2, nc_pin: PD3"));
    let mut broken = DeviceDescriptor::embedded("limit-switch").unwrap().unwrap();
    broken.schema = Some(PART_PACK_SCHEMA.into());
    broken.overrides = Some(broken.r#type.clone());
    // Drop the NC update from the stimulus rule. The boot rule is intact.
    broken
        .behavior
        .rules
        .last_mut()
        .unwrap()
        .actions
        .pop()
        .unwrap();
    manifest.parts.push(PartPack::Inline(Box::new(broken)));
    let mut control = build_bus(&manifest).unwrap();
    let mut legacy = legacy_switch(&[("PD2", false), ("PD3", true)]);
    assert_eq!(stop_levels(&control), stop_levels(&legacy));
    for bus in [&mut control, &mut legacy] {
        bus.set_input(Some("stop"), "pressed", 0.5).unwrap();
    }
    assert_eq!(stop_levels(&legacy), [Some(false), Some(true)]);
    assert_eq!(stop_levels(&control), [Some(false), Some(false)]);
}

#[test]
fn limit_switch_rejects_missing_unresolved_and_aliased_duplicate_pins() {
    for (config, expected) in [
        ("", "requires at least one bound pin"),
        ("no_pin: PD9, nc_pin: PD3", "no_pin: PD9"),
        ("no_pin: PD2, nc_pin: pd2", "shares a GPIO input"),
    ] {
        let err = build_bus(&manifest(&switch_placement(config)))
            .err()
            .expect("invalid switch wiring");
        assert!(format!("{err:#}").contains(expected), "{err:#}");
    }
}
