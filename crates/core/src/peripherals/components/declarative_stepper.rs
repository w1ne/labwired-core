// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Descriptor-driven coil and step/direction position model.

use crate::peripherals::kit::{AttachCtx, KitMetadata, PeripheralKit};
use anyhow::{ensure, Context, Result};
use labwired_config::{DeviceDescriptor, StepperSpec};
use std::sync::{Arc, LazyLock, Mutex};

const HALF: [[bool; 4]; 8] = [
    [true, false, false, false],
    [true, true, false, false],
    [false, true, false, false],
    [false, true, true, false],
    [false, false, true, false],
    [false, false, true, true],
    [false, false, false, true],
    [true, false, false, true],
];
const SINGLE: [[bool; 4]; 4] = [
    [true, false, false, false],
    [false, true, false, false],
    [false, false, true, false],
    [false, false, false, true],
];
const PAIRED: [[bool; 4]; 4] = [
    [true, true, false, false],
    [false, true, true, false],
    [false, false, true, true],
    [true, false, false, true],
];

#[derive(Debug)]
enum Mode {
    Coil {
        pins: [u8; 4],
        sequence: &'static [[bool; 4]],
    },
    StepDir {
        step: u8,
        dir: u8,
        enable: Option<u8>,
        active_low: bool,
    },
}
#[derive(Debug, Default)]
struct State {
    phases: [bool; 4],
    last_idx: Option<i8>,
    step_level: bool,
    dir_level: bool,
    en_level: bool,
    steps: i64,
    commanded: bool,
}
#[derive(Debug)]
pub struct DeclarativeStepper {
    id: String,
    kind: String,
    mode: Mode,
    degrees_per_step: f64,
    min_steps: Option<i64>,
    max_steps: Option<i64>,
    powered: bool,
    state: Mutex<State>,
}
impl DeclarativeStepper {
    fn new(id: &str, kind: &str, mode: Mode, spec: &StepperSpec, powered: bool) -> Self {
        let coil = matches!(mode, Mode::Coil { .. });
        let degrees_per_step = if coil {
            360.0 / spec.steps_per_rev
        } else {
            360.0 / (spec.full_steps_per_rev * spec.microsteps)
        };
        let mut steps = if coil { 0 } else { spec.initial_steps };
        if !coil {
            if let Some(min) = spec.min_steps {
                steps = steps.max(min);
            }
            if let Some(max) = spec.max_steps {
                steps = steps.min(max);
            }
        }
        Self {
            id: id.into(),
            kind: kind.into(),
            mode,
            degrees_per_step,
            min_steps: if coil { None } else { spec.min_steps },
            max_steps: if coil { None } else { spec.max_steps },
            powered,
            state: Mutex::new(State {
                steps,
                ..State::default()
            }),
        }
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn steps(&self) -> i64 {
        self.state.lock().unwrap().steps
    }
    pub fn angle_degrees(&self) -> f32 {
        self.angle_degrees_f64() as f32
    }
    pub fn angle_degrees_f64(&self) -> f64 {
        self.steps() as f64 * self.degrees_per_step
    }
    pub fn is_powered(&self) -> bool {
        self.powered
    }
    pub fn is_commanded(&self) -> bool {
        self.state.lock().unwrap().commanded
    }
    fn enabled(&self, en_level: bool) -> bool {
        match self.mode {
            Mode::Coil { .. } | Mode::StepDir { enable: None, .. } => true,
            Mode::StepDir { active_low, .. } => en_level != active_low,
        }
    }
    pub fn is_enabled(&self) -> bool {
        self.powered && self.enabled(self.state.lock().unwrap().en_level)
    }
    pub fn at_min_limit(&self) -> bool {
        self.min_steps.is_some_and(|min| self.steps() <= min)
    }
    pub fn at_max_limit(&self) -> bool {
        self.max_steps.is_some_and(|max| self.steps() >= max)
    }
    pub fn on_gpio_edge(&self, pin: u8, to: bool, _cycle: u64) {
        let mut s = self.state.lock().unwrap();
        match &self.mode {
            Mode::Coil { pins, sequence } => {
                // The legacy coil kit ignored supply; the shared supply contract now applies.
                if !self.powered {
                    return;
                }
                let mut hit = false;
                for (i, p) in pins.iter().enumerate() {
                    if *p == pin {
                        s.phases[i] = to;
                        hit = true;
                    }
                }
                if !hit {
                    return;
                }
                if let Some(idx) = sequence
                    .iter()
                    .position(|p| *p == s.phases)
                    .map(|i| i as i8)
                {
                    if let Some(prev) = s.last_idx {
                        let n = sequence.len() as i8;
                        let mut delta = idx - prev;
                        if delta > n / 2 {
                            delta -= n;
                        }
                        if delta < -n / 2 {
                            delta += n;
                        }
                        if delta != 0 {
                            s.steps += i64::from(delta);
                            s.commanded = true;
                        }
                    }
                    s.last_idx = Some(idx);
                }
            }
            Mode::StepDir {
                step, dir, enable, ..
            } => {
                if pin == *step {
                    let was = s.step_level;
                    s.step_level = to;
                    if to && !was && self.powered && self.enabled(s.en_level) {
                        let mut next = s.steps.saturating_add(if s.dir_level { 1 } else { -1 });
                        if let Some(min) = self.min_steps {
                            next = next.max(min);
                        }
                        if let Some(max) = self.max_steps {
                            next = next.min(max);
                        }
                        s.steps = next;
                        s.commanded = true;
                    }
                } else if pin == *dir {
                    s.dir_level = to;
                } else if *enable == Some(pin) {
                    s.en_level = to;
                    if !self.enabled(to) {
                        s.commanded = false;
                    }
                }
            }
        }
    }
}
impl crate::peripherals::device::GpioObserver for DeclarativeStepper {
    fn on_pin_change(&self, pin: u8, _from: bool, to: bool, cycle: u64) {
        self.on_gpio_edge(pin, to, cycle);
    }
}
impl crate::bus::ObservedDevice for DeclarativeStepper {
    fn manifest_id(&self) -> &str {
        self.id()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_arc_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

pub struct DeclarativeStepperKit {
    descriptor: DeviceDescriptor,
    metadata: KitMetadata,
}
#[path = "declarative_stepper/declarative_attach.rs"]
mod attach;
pub use attach::STEPPER_KIT;
#[path = "declarative_stepper/declarative_watch.rs"]
mod watch;
use watch::{LimitDrive, StepperPadWatch};

#[cfg(test)]
pub(crate) fn test_stepper(id: &str, pins: Option<[u8; 4]>, coil: bool) -> DeclarativeStepper {
    let spec = STEPPER_KIT.descriptor.behavior.stepper.as_ref().unwrap();
    let p = pins.unwrap();
    let mode = if coil {
        Mode::Coil {
            pins: p,
            sequence: &HALF,
        }
    } else {
        Mode::StepDir {
            step: p[0],
            dir: p[1],
            enable: Some(p[2]),
            active_low: spec.enable_active_low,
        }
    };
    DeclarativeStepper::new(id, id, mode, spec, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use labwired_config::SystemManifest;

    fn attach_test(
        kit: &DeclarativeStepperKit,
        kind: &str,
        config: &str,
    ) -> Result<crate::bus::SystemBus> {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: unused\nexternal_devices:\n  - id: motor\n    type: {kind}\n    connection: gpio\n    config: {config}\n"))?;
        let mut bus = crate::bus::SystemBus::new();
        bus.add_peripheral(
            "gpiob",
            0x40020400,
            0x400,
            None,
            Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
        );
        bus.refresh_peripheral_index();
        kit.attach(&mut AttachCtx::new(&mut bus, &manifest.external_devices[0]))?;
        Ok(bus)
    }

    #[test]
    fn step_dir_non_string_canonical_pins_use_string_alternates_and_infer_mode() {
        use crate::bus::Bus;
        for kind in ["a4988", "stepper"] {
            let mut bus = attach_test(
                &STEPPER_KIT,
                kind,
                "{step_pin: false, STEP: PB4, dir_pin: false, DIR: PB5, en_pin: null, EN: PB6}",
            )
            .unwrap();
            bus.write_u32(0x40020400, 0x1555).unwrap();
            // EN high blocks PB4; PB0 must never act as STEP.
            bus.write_u32(0x40020418, 1 << 6).unwrap();
            bus.write_u32(0x40020418, 1 << 5).unwrap();
            bus.write_u32(0x40020418, 1 << 4).unwrap();
            bus.write_u32(0x40020418, 1 << 0).unwrap();
            let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            assert_eq!(m.steps(), 0);
            assert!(!m.is_enabled());
            bus.write_u32(0x40020418, (1 << (4 + 16)) | (1 << (6 + 16)))
                .unwrap();
            bus.write_u32(0x40020418, 1 << 4).unwrap();
            let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            assert_eq!(m.steps(), 1);
            assert!(m.is_enabled());
        }
    }

    #[test]
    fn sparse_descriptor_roles_use_family_defaults() {
        let original = labwired_config::embedded_device_yaml("stepper").unwrap();
        let pins = "pins: {coil_1: in1_pin, coil_2: in2_pin, coil_3: in3_pin, coil_4: in4_pin, step: step_pin, dir: dir_pin, enable: en_pin}";
        for (replacement, kind, config, coil) in [
            (
                "pins: {coil_1: first_coil}",
                "uln2003",
                "{first_coil: PB0}",
                true,
            ),
            (
                "pins: {step: first_step}",
                "a4988",
                "{first_step: PB0}",
                false,
            ),
        ] {
            let kit =
                DeclarativeStepperKit::from_yaml(&original.replace(pins, replacement)).unwrap();
            let bus = attach_test(&kit, kind, config).unwrap();
            let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            if coil {
                m.on_gpio_edge(16, true, 0);
                m.on_gpio_edge(17, true, 0);
            } else {
                m.on_gpio_edge(17, true, 0);
                m.on_gpio_edge(16, true, 0);
            }
            assert_eq!(m.steps(), 1);
        }
    }

    #[test]
    fn present_non_string_mode_is_rejected() {
        for (kind, config) in [
            ("a4988", "{mode: false}"),
            ("stepper", "{mode: 42, in1_pin: PB0}"),
            ("a4988", "{mode: null}"),
            ("a4988", "{mode: bad}"),
        ] {
            let error = attach_test(&STEPPER_KIT, kind, config)
                .err()
                .expect("mode must be rejected")
                .to_string();
            assert!(
                error.contains("mode") && error.contains("coil") && error.contains("step_dir"),
                "{error}"
            );
        }
    }

    #[test]
    fn unpowered_coil_alias_obeys_shared_supply_contract() {
        let bus = attach_test(&STEPPER_KIT, "uln2003", "{powered: false}").unwrap();
        let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
        m.on_gpio_edge(16, true, 0);
        m.on_gpio_edge(17, true, 0);
        assert_eq!(m.steps(), 0);
        assert!(!m.is_commanded());
        assert!(!m.is_powered());
        assert_eq!(bus.motor_snapshots()[0].faults, ["unpowered"]);
    }

    #[test]
    fn calibration_validates_only_selected_family() {
        for (kind, config) in [
            ("uln2003", "{full_steps_per_rev: 0, microsteps: 0}"),
            ("a4988", "{steps_per_rev: 0}"),
        ] {
            let bus = attach_test(&STEPPER_KIT, kind, config).unwrap();
            let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            m.on_gpio_edge(16 + if kind == "a4988" { 1 } else { 0 }, true, 0);
            m.on_gpio_edge(16 + if kind == "a4988" { 0 } else { 1 }, true, 0);
            assert_eq!(m.steps(), 1);
            assert!(m.angle_degrees_f64().is_finite());
        }
        for (kind, config) in [
            ("uln2003", "{steps_per_rev: 0}"),
            ("uln2003", "{steps_per_rev: NaN}"),
            ("a4988", "{full_steps_per_rev: 0}"),
            ("a4988", "{microsteps: 0}"),
            ("a4988", "{microsteps: inf}"),
        ] {
            assert!(
                attach_test(&STEPPER_KIT, kind, config)
                    .err()
                    .expect("calibration must be rejected")
                    .to_string()
                    .contains("calibration"),
                "{kind} {config}"
            );
        }
    }

    #[test]
    fn pin_list_bindings_are_rejected() {
        let yaml = labwired_config::embedded_device_yaml("stepper")
            .expect("embedded stepper")
            .replace("step: step_pin", "step: [first_step]");
        assert!(
            yaml.contains("step: [first_step]"),
            "fixture must bind a list"
        );
        let kit = DeclarativeStepperKit::from_yaml(&yaml).expect("descriptor parses");
        let err = attach_test(&kit, "stepper", "{first_step: PB4, dir_pin: PB5}")
            .err()
            .expect("a list binding for a single-pad role must be rejected")
            .to_string();
        assert!(
            err.contains("pin role 'step' must be a single config key"),
            "{err}"
        );
        // The shipped descriptor declares only scalar roles.
        attach_test(&STEPPER_KIT, "stepper", "{step_pin: PB4, dir_pin: PB5}")
            .expect("scalar roles");
    }

    fn spec_for(kind: &str, config: &str) -> Result<StepperSpec> {
        let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: esp32\nexternal_devices:\n  - id: motor\n    type: {kind}\n    connection: gpio\n    config: {config}\n"))?;
        let mut bus = crate::bus::SystemBus::new();
        STEPPER_KIT.spec(&AttachCtx::new(&mut bus, &manifest.external_devices[0]))
    }
    fn coil(sequence: &'static [[bool; 4]]) -> DeclarativeStepper {
        DeclarativeStepper::new(
            "coil",
            "coil",
            Mode::Coil {
                pins: [0, 1, 2, 3],
                sequence,
            },
            STEPPER_KIT.descriptor.behavior.stepper.as_ref().unwrap(),
            true,
        )
    }
    fn pattern(m: &DeclarativeStepper, old: &mut [bool; 4], next: [bool; 4]) {
        // Turning bits on before turning bits off preserves valid half-step transitions.
        for value in [true, false] {
            for i in 0..4 {
                if next[i] == value && old[i] != value {
                    m.on_gpio_edge(i as u8, value, 0);
                    old[i] = value;
                }
            }
        }
    }
    fn pulse(m: &DeclarativeStepper) {
        m.on_gpio_edge(0, true, 0);
        m.on_gpio_edge(0, false, 0);
    }
    fn stepper(spec: &StepperSpec, powered: bool) -> DeclarativeStepper {
        DeclarativeStepper::new(
            "motor",
            "motor",
            Mode::StepDir {
                step: 0,
                dir: 1,
                enable: Some(2),
                active_low: spec.enable_active_low,
            },
            spec,
            powered,
        )
    }
    #[test]
    fn half_steps_and_wraparound() {
        let m = coil(&HALF);
        let mut old = [false; 4];
        for p in &HALF[..3] {
            pattern(&m, &mut old, *p);
        }
        assert_eq!(m.steps(), 2);
        assert!(m.is_commanded());
        assert_eq!(m.angle_degrees_f64(), 2.0 * 360.0 / 2048.0);
        assert!(m.is_enabled() && m.is_powered());
        let m = coil(&HALF);
        let mut old = [false; 4];
        pattern(&m, &mut old, HALF[0]);
        pattern(&m, &mut old, HALF[7]);
        assert_eq!(m.steps(), -1);
        pattern(&m, &mut old, HALF[0]);
        assert_eq!(m.steps(), 0);
    }
    #[test]
    fn complete_coil_revolution_and_full_sequence() {
        let m = coil(&HALF);
        let mut old = [false; 4];
        pattern(&m, &mut old, HALF[0]);
        for i in 1..=2048 {
            pattern(&m, &mut old, HALF[i % 8]);
        }
        assert_eq!(m.steps(), 2048);
        assert!((m.angle_degrees_f64() - 360.0).abs() < 1e-9);
        let m = coil(&SINGLE);
        let mut old = [false; 4];
        for p in SINGLE.iter().chain(std::iter::once(&SINGLE[0])) {
            pattern(&m, &mut old, *p);
        }
        assert_eq!(m.steps(), 4);
    }
    #[test]
    fn direction_enable_and_power() {
        let spec = StepperSpec::default();
        let m = stepper(&spec, true);
        m.on_gpio_edge(1, true, 0);
        for _ in 0..3 {
            pulse(&m);
        }
        assert_eq!(m.steps(), 3);
        m.on_gpio_edge(0, false, 0);
        assert_eq!(m.steps(), 3);
        m.on_gpio_edge(1, false, 0);
        for _ in 0..3 {
            pulse(&m);
        }
        assert_eq!(m.steps(), 0);
        m.on_gpio_edge(2, true, 0);
        assert!(!m.is_enabled());
        assert!(!m.is_commanded());
        pulse(&m);
        assert_eq!(m.steps(), 0);
        m.on_gpio_edge(2, false, 0);
        pulse(&m);
        assert!(m.is_enabled() && m.is_commanded());
        m.on_gpio_edge(2, true, 0);
        assert!(!m.is_commanded());
        let m = stepper(&spec, false);
        m.on_gpio_edge(2, false, 0); // Active-low EN cannot enable an unpowered driver.
        m.on_gpio_edge(1, true, 0);
        pulse(&m);
        assert_eq!(m.steps(), 0);
        assert!(!m.is_powered());
        assert!(!m.is_enabled());
    }
    #[test]
    fn full_steps_revolution_and_active_high_enable() {
        let spec = StepperSpec {
            enable_active_low: false,
            ..StepperSpec::default()
        };
        let m = stepper(&spec, true);
        m.on_gpio_edge(1, true, 0);
        pulse(&m);
        assert_eq!(m.steps(), 0);
        m.on_gpio_edge(2, true, 0);
        for _ in 0..200 {
            pulse(&m);
        }
        assert_eq!(m.steps(), 200);
        assert!((m.angle_degrees_f64() - 360.0).abs() < 1e-9);
        assert!((m.angle_degrees() - 360.0).abs() < 0.01);
        m.on_gpio_edge(2, false, 0);
        assert!(!m.is_commanded());
    }

    #[test]
    fn alias_calibration_and_placement_override() {
        for (kind, config, degrees) in [
            ("tmc2209", "{}", 0.1125),
            ("a4988", "{}", 1.8),
            ("tmc2209", "{microsteps: 2}", 0.9),
        ] {
            let spec = spec_for(kind, config).unwrap();
            let m = stepper(&spec, true);
            m.on_gpio_edge(1, true, 0);
            pulse(&m);
            assert_eq!(m.steps(), 1);
            assert!((m.angle_degrees_f64() - degrees).abs() < 1e-9);
        }
    }
    #[test]
    fn descriptor_drives_full_sequence_and_alias_attachment() {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        let yaml = labwired_config::embedded_device_yaml("stepper")
            .unwrap()
            .replace("sequence: half", "sequence: full");
        let kit = DeclarativeStepperKit::from_yaml(&yaml).unwrap();
        for (kind, config, degrees) in [
            (
                "stepper",
                "{in1_pin: PB0, in2_pin: PB1, in3_pin: PB2, in4_pin: PB3}",
                0.0,
            ),
            ("tmc2209", "{step_pin: PB0, dir_pin: PB1}", 0.1125),
            ("a4988", "{step_pin: PB0, dir_pin: PB1}", 1.8),
        ] {
            let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: unused\nexternal_devices:\n  - id: motor\n    type: {kind}\n    connection: gpio\n    config: {config}\n")).unwrap();
            let mut bus = crate::bus::SystemBus::new();
            bus.add_peripheral(
                "gpiob",
                0x40020400,
                0x400,
                None,
                Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
            );
            bus.refresh_peripheral_index();
            kit.attach(&mut AttachCtx::new(&mut bus, &manifest.external_devices[0]))
                .unwrap();
            let m = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            if kind == "stepper" {
                let mut old = [false; 4];
                // GPIOB observer identifiers begin at 16.
                // Independent paired-coil cycle, including wraparound.
                for p in [
                    [true, true, false, false],
                    [false, true, true, false],
                    [false, false, true, true],
                    [true, false, false, true],
                    [true, true, false, false],
                ] {
                    for value in [true, false] {
                        for i in 0..4 {
                            if p[i] == value && old[i] != value {
                                m.on_gpio_edge(16 + i as u8, value, 0);
                                old[i] = value;
                            }
                        }
                    }
                }
                assert_eq!(m.steps(), 4);
            } else {
                m.on_gpio_edge(17, true, 0);
                m.on_gpio_edge(16, true, 0);
                assert_eq!(m.steps(), 1);
                assert!((m.angle_degrees_f64() - degrees).abs() < 1e-9);
                assert_eq!(m.kind(), kind);
            }
        }
    }

    #[test]
    fn limits_validate_and_clamp() {
        let spec = spec_for("a4988", "{initial_steps: 1, min_steps: 0, max_steps: 1}").unwrap();
        let m = stepper(&spec, true);
        assert_eq!(m.steps(), 1);
        assert!(!m.is_commanded());
        m.on_gpio_edge(1, true, 0);
        pulse(&m);
        assert_eq!(m.steps(), 1);
        assert!(m.at_max_limit());
        m.on_gpio_edge(1, false, 0);
        pulse(&m);
        pulse(&m);
        assert_eq!(m.steps(), 0);
        assert!(m.at_min_limit());
        for config in [
            "{step_pin: GPIO16, min_steps: 2, max_steps: 1}",
            "{step_pin: GPIO16, min_limit_pin: PA1}",
        ] {
            let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: esp32\nexternal_devices:\n  - id: motor\n    type: a4988\n    connection: gpio\n    config: {config}\n")).unwrap();
            let mut bus = crate::bus::SystemBus::new();
            let mut ctx = AttachCtx::new(&mut bus, &manifest.external_devices[0]);
            assert!(STEPPER_KIT.attach(&mut ctx).is_err());
        }
    }

    #[test]
    fn unpowered_coils_do_not_move() {
        let m = DeclarativeStepper::new(
            "coil",
            "coil",
            Mode::Coil {
                pins: [0, 1, 2, 3],
                sequence: &HALF,
            },
            STEPPER_KIT.descriptor.behavior.stepper.as_ref().unwrap(),
            false,
        );
        let mut old = [false; 4];
        pattern(&m, &mut old, [true, false, false, false]);
        pattern(&m, &mut old, [true, true, false, false]);
        assert!(!m.is_powered());
        assert!(!m.is_enabled());
        assert_eq!(m.steps(), 0);
        assert!(!m.is_commanded());
    }

    #[test]
    fn aliases_choose_legacy_family_and_default_pins() {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        for (kind, config, coil) in [
            ("a4988", "{}", false),
            ("drv8825", "{}", false),
            ("tmc2209", "{}", false),
            ("nema17", "{}", false),
            ("uln2003", "{}", true),
            ("stepper-28byj48", "{}", true),
            ("a4988", "{en_pin: PB2}", false),
            (
                "nema17",
                "{step_pin: PB0, dir_pin: PB1, in1_pin: invalid}",
                false,
            ),
            (
                "uln2003",
                "{step_pin: invalid, dir_pin: invalid, en_pin: invalid}",
                true,
            ),
            ("a4988", "{mode: coil, step_pin: invalid}", true),
        ] {
            let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: unused\nexternal_devices:\n  - id: motor\n    type: {kind}\n    connection: gpio\n    config: {config}\n")).unwrap();
            let mut bus = crate::bus::SystemBus::new();
            bus.add_peripheral(
                "gpiob",
                0x40020400,
                0x400,
                None,
                Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
            );
            bus.refresh_peripheral_index();
            STEPPER_KIT
                .attach(&mut AttachCtx::new(&mut bus, &manifest.external_devices[0]))
                .unwrap();
            let motor = bus.observed_of::<DeclarativeStepper>().next().unwrap();
            if coil {
                motor.on_gpio_edge(16, true, 0);
                motor.on_gpio_edge(17, true, 0);
            } else {
                motor.on_gpio_edge(17, true, 0);
                motor.on_gpio_edge(16, true, 0);
            }
            assert_eq!(motor.steps(), 1, "{kind} {config}");
        }
        for (kind, config, error) in [
            (
                "a4988",
                "{step_pin: PB0, dir_pin: PB1, in1_pin: PB2, min_steps: 3, max_steps: 1}",
                "min_steps greater",
            ),
            (
                "stepper",
                "{step_pin: PB0, in1_pin: PB1}",
                "conflicting coil and step/dir",
            ),
            ("stepper", "{}", "requires coil pins or step/dir pins"),
        ] {
            let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: unused\nexternal_devices:\n  - id: motor\n    type: {kind}\n    connection: gpio\n    config: {config}\n")).unwrap();
            let mut bus = crate::bus::SystemBus::new();
            let result =
                STEPPER_KIT.attach(&mut AttachCtx::new(&mut bus, &manifest.external_devices[0]));
            assert!(result.unwrap_err().to_string().contains(error));
        }
    }

    #[test]
    fn coil_pin_resolution_preserves_legacy_precedence_and_rejection() {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        for (config, valid) in [
            (
                "{in1_pin: false, IN1: invalid, in2_pin: GPIO17, in3_pin: GPIO18, in4_pin: GPIO19}",
                true,
            ),
            ("{in1_pin: invalid}", false),
            (
                "{in1_pin: P0.16, in2_pin: P0.17, in3_pin: P0.18, in4_pin: P0.19}",
                false,
            ),
        ] {
            let manifest = SystemManifest::from_yaml(&format!("name: test\nchip: unused\nexternal_devices:\n  - id: motor\n    type: uln2003\n    connection: gpio\n    config: {config}\n")).unwrap();
            let mut bus = crate::bus::SystemBus::new();
            bus.add_peripheral(
                "gpio0",
                0x50000000,
                0x1000,
                None,
                Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Nrf52)),
            );
            bus.refresh_peripheral_index();
            let result =
                STEPPER_KIT.attach(&mut AttachCtx::new(&mut bus, &manifest.external_devices[0]));
            if valid {
                result.unwrap();
            } else {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("config in1_pin/IN1"));
            }
        }
    }
}
