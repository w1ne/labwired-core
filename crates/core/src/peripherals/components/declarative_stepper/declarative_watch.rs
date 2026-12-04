// SPDX-License-Identifier: MIT
//! Synchronous pad sampling and limit output delivery for stepper devices.
use super::DeclarativeStepper;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct LimitDrive {
    pub(super) addr: u64,
    pub(super) bit: u8,
    pub(super) active_high: bool,
    pub(super) last: Option<bool>,
}

#[derive(Debug)]
pub(super) struct StepperPadWatch {
    pub(super) id: String,
    pub(super) motor: Arc<DeclarativeStepper>,
    pub(super) pads: Vec<(u8, u64, u8, Option<bool>)>,
    pub(super) addrs: Vec<u64>,
    pub(super) min_limit: Option<LimitDrive>,
    pub(super) max_limit: Option<LimitDrive>,
}
impl crate::sim_input::SimInput for StepperPadWatch {
    fn input_channels(&self) -> &[crate::sim_input::InputChannel] {
        &[]
    }
    fn set_input(&mut self, key: &str, _value: f64) -> Result<(), crate::sim_input::SimInputError> {
        Err(crate::sim_input::SimInputError::UnknownChannel(
            key.to_string(),
        ))
    }
    fn component_id(&self) -> Option<&str> {
        Some(&self.id)
    }
}
impl crate::bus::BusResidentDevice for StepperPadWatch {
    fn service(&mut self, pins: &mut dyn crate::bus::DevicePins, now: u64) {
        for (id, addr, bit, previous) in &mut self.pads {
            let high = pins.known_pad_bit(*addr, *bit).unwrap_or(false);
            if *previous != Some(high) {
                *previous = Some(high);
                self.motor.on_gpio_edge(*id, high, now);
            }
        }
        for (drive, active) in [
            (self.min_limit.as_mut(), self.motor.at_min_limit()),
            (self.max_limit.as_mut(), self.motor.at_max_limit()),
        ] {
            if let Some(drive) = drive {
                let high = if active {
                    drive.active_high
                } else {
                    !drive.active_high
                };
                // While the carriage sits on its stop the switch is held
                // closed, so re-assert it on every service: a hand-operated
                // switch on the same input that is released meanwhile must
                // not leave the line reading open. Off the stop the line is
                // released once, leaving it free for another switch.
                if active || drive.last != Some(high) {
                    let _ = pins.drive_input_bit(drive.addr, drive.bit, high);
                    drive.last = Some(high);
                }
            }
        }
    }
    fn needs_per_cycle_service(&self) -> bool {
        false
    }
    fn edge_service_addrs(&self) -> &[u64] {
        &self.addrs
    }
    fn is_attached_device(&self) -> bool {
        false
    }
    fn as_sim_input(&mut self) -> &mut dyn crate::sim_input::SimInput {
        self
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Mode, StepperSpec};
    use super::*;
    fn test_motor(spec: &StepperSpec, powered: bool) -> DeclarativeStepper {
        DeclarativeStepper::new(
            "axis",
            "axis",
            Mode::StepDir {
                step: 0,
                dir: 1,
                enable: None,
                active_low: true,
            },
            spec,
            powered,
        )
    }
    #[derive(Default)]
    struct TestPins {
        outputs: std::collections::HashMap<(u64, u8), bool>,
        inputs: std::collections::HashMap<(u64, u8), bool>,
    }
    impl crate::bus::DevicePins for TestPins {
        fn output_bit(&self, addr: u64, bit: u8) -> Option<bool> {
            self.outputs.get(&(addr, bit)).copied()
        }
        fn known_pad_bit(&self, addr: u64, bit: u8) -> Option<bool> {
            self.outputs.get(&(addr, bit)).copied()
        }
        fn drive_idr_bit(&mut self, addr: u64, bit: u8, high: bool) {
            self.inputs.insert((addr, bit), high);
        }
        fn drive_input_bit(&mut self, addr: u64, bit: u8, high: bool) -> bool {
            self.inputs.insert((addr, bit), high);
            true
        }
    }

    #[test]
    fn pad_write_that_reaches_a_stop_asserts_the_limit_in_the_same_service() {
        let motor = Arc::new(test_motor(
            &StepperSpec {
                initial_steps: 1,
                min_steps: Some(0),
                max_steps: Some(10),
                ..StepperSpec::default()
            },
            true,
        ));
        let mut watch = StepperPadWatch {
            id: "axis-watch".into(),
            motor: motor.clone(),
            pads: vec![(0, 0x10, 0, None), (1, 0x10, 1, None)],
            addrs: vec![0x10],
            min_limit: Some(LimitDrive {
                addr: 0x20,
                bit: 3,
                active_high: false,
                last: None,
            }),
            max_limit: None,
        };
        let mut pins = TestPins::default();
        pins.outputs.insert((0x10, 0), false);
        pins.outputs.insert((0x10, 1), false);
        crate::bus::BusResidentDevice::service(&mut watch, &mut pins, 0);
        assert_eq!(pins.inputs.get(&(0x20, 3)), Some(&true));

        // The next firmware STEP write moves to zero and the same write-hook
        // service asserts the active-low limit before the CPU can poll again.
        pins.outputs.insert((0x10, 0), true);
        crate::bus::BusResidentDevice::service(&mut watch, &mut pins, 1);
        assert_eq!(motor.steps(), 0);
        assert_eq!(pins.inputs.get(&(0x20, 3)), Some(&false));

        // Another switch wired to the same input is released while the axis
        // still sits on its stop: the next service re-closes the limit.
        pins.inputs.insert((0x20, 3), true);
        crate::bus::BusResidentDevice::service(&mut watch, &mut pins, 2);
        assert_eq!(pins.inputs.get(&(0x20, 3)), Some(&false));
    }

    #[test]
    fn a_limit_off_its_stop_is_released_once_and_then_left_alone() {
        let motor = Arc::new(test_motor(
            &StepperSpec {
                initial_steps: 5,
                min_steps: Some(0),
                max_steps: Some(10),
                ..StepperSpec::default()
            },
            true,
        ));
        let mut watch = StepperPadWatch {
            id: "axis-watch".into(),
            motor,
            pads: vec![(0, 0x10, 0, None), (1, 0x10, 1, None)],
            addrs: vec![0x10],
            min_limit: Some(LimitDrive {
                addr: 0x20,
                bit: 3,
                active_high: false,
                last: None,
            }),
            max_limit: None,
        };
        let mut pins = TestPins::default();
        pins.outputs.insert((0x10, 0), false);
        pins.outputs.insert((0x10, 1), false);
        crate::bus::BusResidentDevice::service(&mut watch, &mut pins, 0);
        assert_eq!(pins.inputs.get(&(0x20, 3)), Some(&true));
        // A hand-pressed switch on the same input stays pressed.
        pins.inputs.insert((0x20, 3), false);
        crate::bus::BusResidentDevice::service(&mut watch, &mut pins, 1);
        assert_eq!(pins.inputs.get(&(0x20, 3)), Some(&false));
    }
}
