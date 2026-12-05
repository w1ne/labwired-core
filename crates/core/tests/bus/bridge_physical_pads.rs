// SPDX-License-Identifier: MIT
//! Bridge controls must follow physical pads across register layouts and muxes.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::{DevicePins, SystemBus};
use labwired_core::peripherals::components::declarative_h_bridge::HBridge;
use labwired_core::Bus;
use std::path::PathBuf;

fn manifest(chip: &str, part: &str, controls: &str) -> SystemManifest {
    SystemManifest::from_yaml(&format!(
        "name: bridge-pads\nchip: {chip}\nexternal_devices:\n  - id: drive\n    type: {part}\n    connection: gpio\n    config: {controls}\n"
    ))
    .unwrap()
}

fn bridge(chip: &str, part: &str, controls: &str) -> SystemBus {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let desc = ChipDescriptor::from_file(root.join(format!("configs/chips/{chip}.yaml"))).unwrap();
    SystemBus::from_config(&desc, &manifest(chip, part, controls)).unwrap()
}

fn effort(bus: &SystemBus) -> f32 {
    bus.observed_of::<HBridge>().next().unwrap().effort()
}

#[test]
fn ra4m1_p100_samples_physical_pad_not_packed_output_bit() {
    for (part, controls) in [
        ("l298n", "{IN1: P100, IN2: P101}"),
        ("ibt2", "{RPWM: P100, LPWM: P101, LEN: VCC, REN: VCC}"),
    ] {
        let mut bus = bridge("ra4m1", part, controls);
        let (addr, bit) = SystemBus::resolve_pin_odr_pub(&bus, "P100").unwrap();
        assert_eq!(bit, 16);
        bus.write_u32(addr, (1 << 16) | 3).unwrap();
        assert_eq!(bus.known_pad_bit(addr, 0), Some(true));
        assert_eq!(bus.known_pad_bit(addr, 1), Some(false));
        assert_eq!(effort(&bus), 1.0, "{part}");
        bus.write_u32(addr, (1 << 17) | 3).unwrap();
        assert_eq!(effort(&bus), -1.0, "{part}");
    }
}

#[test]
fn esp32s3_high_bank_pads_are_independent_of_low_bank() {
    let gpio = 0x6000_4000;
    for (part, controls) in [
        ("l298n", "{IN1: GPIO40, IN2: GPIO41}"),
        ("ibt2", "{RPWM: GPIO40, LPWM: GPIO41, LEN: VCC, REN: VCC}"),
    ] {
        let mut bus = SystemBus::new();
        bus.add_peripheral(
            "gpio",
            gpio,
            0x1000,
            None,
            Box::new(labwired_core::peripherals::esp32s3::gpio::Esp32s3Gpio::new()),
        );
        labwired_core::system::xtensa::attach_esp32_external_devices(
            &mut bus,
            &manifest("esp32s3", part, controls),
        )
        .unwrap();
        for pin in [8, 9, 40, 41] {
            bus.write_u32(gpio + 0x554 + pin * 4, 256).unwrap();
        }
        bus.write_u32(gpio + 0x2c, 0x300).unwrap();
        bus.write_u32(gpio + 0x10, 0x100).unwrap();
        assert_eq!(bus.known_pad_bit(gpio + 0x10, 40), Some(true));
        assert_eq!(bus.known_pad_bit(gpio + 0x10, 41), Some(false));
        assert_eq!(effort(&bus), 1.0, "{part}");
        bus.write_u32(gpio + 0x20, 0x300).unwrap();
        bus.write_u32(gpio + 0x04, 0x200).unwrap();
        assert_eq!(
            effort(&bus),
            1.0,
            "{part}: low bank must not affect high bank"
        );
        bus.write_u32(gpio + 0x10, 0x200).unwrap();
        assert_eq!(effort(&bus), -1.0, "{part}");
    }
}

#[test]
fn avr_lowercase_ports_do_not_share_terminal_identity() {
    for (a, b) in [("PB0", "PD0"), ("pb0", "pd0")] {
        let mut bus = bridge("atmega328p", "l298n", &format!("{{IN1: {a}, IN2: {b}}}"));
        let (a_addr, a_bit) = SystemBus::resolve_pin_odr_pub(&bus, a).unwrap();
        let (b_addr, b_bit) = SystemBus::resolve_pin_odr_pub(&bus, b).unwrap();
        bus.write_u8(a_addr - 1, 1).unwrap();
        bus.write_u8(b_addr - 1, 1).unwrap();
        bus.write_u8(a_addr, 1).unwrap();
        assert_eq!(
            (
                bus.known_pad_bit(a_addr, a_bit),
                bus.known_pad_bit(b_addr, b_bit)
            ),
            (Some(true), Some(false))
        );
        assert_eq!(effort(&bus), 1.0, "{a}/{b}");
        bus.write_u8(a_addr, 0).unwrap();
        bus.write_u8(b_addr, 1).unwrap();
        assert_eq!(effort(&bus), -1.0, "{a}/{b}");
    }
}

#[test]
fn two_terminals_wired_to_the_same_pad_follow_it_together() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GPIO2}");
    bus.write_u32(0x4001_4014, 5).unwrap();
    bus.write_u32(0xd000_0024, 1 << 2).unwrap();
    for level in [1 << 2, 0, 1 << 2] {
        bus.write_u32(0xd000_0010, level).unwrap();
        assert_eq!(effort(&bus), 0.0);
    }
    assert!(bus.observed_of::<HBridge>().next().unwrap().is_commanded());
}

#[test]
fn nordic_numbered_ports_reach_normal_bridge_mode() {
    let mut bus = bridge("nrf52840", "l298n", "{IN1: P0.04, IN2: P0.05}");
    bus.write_u32(0x5000_0514, (1 << 4) | (1 << 5)).unwrap();
    bus.write_u32(0x5000_0504, 1 << 4).unwrap();
    assert_eq!(bus.known_pad_bit(0x5000_0504, 4), Some(true));
    assert_eq!(bus.known_pad_bit(0x5000_0504, 5), Some(false));
    assert_eq!(effort(&bus), 1.0);
    bus.write_u32(0x5000_0504, 1 << 5).unwrap();
    assert_eq!(effort(&bus), -1.0);
}

#[test]
fn rp2040_mux_changes_are_sampled_in_the_same_write() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    for pin in 2..=4 {
        bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
    }
    bus.write_u32(0xd000_0024, 0b11100).unwrap();
    bus.write_u32(0xd000_0014, 0b10100).unwrap();
    assert_eq!(effort(&bus), 1.0);
    bus.write_u32(0x4001_4014, 4).unwrap(); // GP2: PWM instead of SIO
    assert_eq!(bus.known_pad_bit(0xd000_0010, 2), Some(false));
    assert_eq!(effort(&bus), 0.0);
    bus.write_u32(0x4001_4014, 5).unwrap();
    assert_eq!(effort(&bus), 1.0);
}

#[test]
fn rp2040_floating_startup_and_pulled_up_enable() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    bus.tick_peripherals_fully();
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    for pin in 2..=4 {
        bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
    }
    bus.write_u32(0xd000_0024, 0b1100).unwrap();
    bus.write_u32(0xd000_0014, 0b0100).unwrap();
    assert_eq!(effort(&bus), 0.0);
    bus.write_u32(0x4001_c014, 0x5a).unwrap(); // GP4 internal pull-up
    assert_eq!(bus.read_u32(0xd000_0004).unwrap() & 16, 16);
    assert_eq!(effort(&bus), 1.0);
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", false));
    bus.tick_peripherals_fully();
    assert_eq!(effort(&bus), 0.0, "an external low overrides the pull-up");
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", true));
    bus.tick_peripherals_fully();
    assert_eq!(effort(&bus), 1.0);
}

#[test]
fn rp2040_pull_down_does_not_command_a_bridge() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    bus.write_u32(0x4001_c014, 0x56).unwrap(); // pull-down
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    bus.write_u32(0x4001_4004 + 8 * 4, 5).unwrap();
    bus.write_u32(0xd000_0024, 1 << 4).unwrap(); // actively drive low
    assert!(bus.observed_of::<HBridge>().next().unwrap().is_commanded());
}

#[test]
fn pad_watch_keeps_tick_service_without_the_instruction_clamp() {
    // Timer AF edges and external drives reach the watch at each tick, so the
    // bus keeps tick interval 1 and its tick-service walk. Only the clamp to
    // one CPU instruction per batch is released (labwired-core#2429).
    let bus = bridge("ra4m1", "l298n", "{IN1: P100, IN2: P101}");
    assert!(!bus.requires_cycle_accurate());
    assert_eq!(bus.max_safe_tick_interval(), 1);
    assert!(!bus.per_cycle_tick_is_trivial());
}
