// SPDX-License-Identifier: MIT
//! Exercise both generic stepper families through manifest attachment and GPIO MMIO.
use labwired_config::SystemManifest;
use labwired_core::bus::{Bus, SystemBus};
use labwired_core::peripherals::components::declarative_stepper::DeclarativeStepper;
use labwired_core::peripherals::gpio::{GpioPort, GpioRegisterLayout};

const GPIO: u64 = 0x4002_0400;
const BSRR: u64 = GPIO + 0x18;

fn attach(config: &str) -> SystemBus {
    let system = SystemManifest::from_yaml(&format!(
        r#"
name: stepper-parity
chip: unused
external_devices:
  - id: axis
    type: stepper
    connection: gpio
    config: {config}
"#
    ))
    .unwrap();
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpiob",
        GPIO,
        0x400,
        None,
        Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
    );
    bus.refresh_peripheral_index();
    bus.attach_manifest_external_devices(&system).unwrap();
    bus.write_u32(GPIO, 0b01010101).unwrap();
    bus
}

#[test]
fn generic_stepper_coil_motion_and_angle() {
    let mut bus = attach("{in1_pin: PB0, in2_pin: PB1, in3_pin: PB2, in4_pin: PB3}");
    bus.write_u32(BSRR, 1).unwrap();
    bus.write_u32(BSRR, 2).unwrap();
    let motor = bus.observed_of::<DeclarativeStepper>().next().unwrap();
    assert_eq!(motor.steps(), 1);
    assert_eq!(motor.angle_degrees_f64(), 360.0 / 2048.0);
}

#[test]
fn generic_stepper_unpowered_coils_remain_idle() {
    let mut bus =
        attach("{in1_pin: PB0, in2_pin: PB1, in3_pin: PB2, in4_pin: PB3, powered: false}");
    bus.write_u32(BSRR, 1).unwrap();
    bus.write_u32(BSRR, 2).unwrap();
    let motor = bus.observed_of::<DeclarativeStepper>().next().unwrap();
    assert!(!motor.is_powered());
    assert_eq!(motor.steps(), 0);
    assert_eq!(motor.angle_degrees_f64(), 0.0);
}

#[test]
fn generic_stepper_step_dir_motion_and_angle() {
    let mut bus = attach("{step_pin: PB0, dir_pin: PB1}");
    bus.write_u32(BSRR, 2).unwrap();
    bus.write_u32(BSRR, 1).unwrap();
    bus.write_u32(BSRR, 1 << 16).unwrap();
    bus.write_u32(BSRR, 1).unwrap();
    let motor = bus.observed_of::<DeclarativeStepper>().next().unwrap();
    assert_eq!(motor.steps(), 2);
    assert_eq!(motor.angle_degrees_f64(), 3.6);
}
