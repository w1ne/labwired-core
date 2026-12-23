// SPDX-License-Identifier: MIT
//! Attach a descriptor-driven servo to its PWM source.

use super::{LedcServoDriver, McpwmServoDriver, Servo, ServoCal, ServoPadWatch};
use crate::peripherals::kit::{AttachCtx, KitMetadata, PeripheralKit};
use anyhow::{ensure, Context, Result};
use labwired_config::{DeviceDescriptor, PartialServoCalibration, PwmServoSpec, ServoCalibration};
use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

pub struct DeclarativePwmServoKit {
    descriptor: DeviceDescriptor,
    metadata: KitMetadata,
}

impl DeclarativePwmServoKit {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        Self::from_descriptor(DeviceDescriptor::from_yaml(yaml)?)
    }

    pub fn from_descriptor(descriptor: DeviceDescriptor) -> Result<Self> {
        ensure!(
            descriptor.behavior.primitive == "pwm_servo",
            "expected pwm_servo primitive"
        );
        let spec = descriptor
            .behavior
            .pwm_servo
            .as_ref()
            .context("pwm_servo requires behavior.pwm_servo")?;
        let presets = std::iter::once(PartialServoCalibration::default())
            .chain(spec.presets.values().copied());
        for preset in presets {
            let cal = resolve_calibration(spec.defaults, preset);
            ensure!(
                [
                    cal.min_us,
                    cal.max_us,
                    cal.min_angle,
                    cal.max_angle,
                    cal.frame_hz
                ]
                .into_iter()
                .all(f32::is_finite)
                    && cal.frame_hz > 0.0,
                "pwm_servo calibration must be finite with a positive frame_hz"
            );
        }
        if let Some(pin) = descriptor.behavior.pins.get("signal") {
            ensure!(
                pin.scalar().is_some(),
                "pwm_servo signal pin role must be a single config key"
            );
        }
        let metadata =
            super::super::declarative_i2c::owned_gpio_metadata(&descriptor, Cow::Borrowed(&[]));
        Ok(Self {
            descriptor,
            metadata,
        })
    }

    fn calibration_for(&self, model: &str) -> ServoCal {
        let PwmServoSpec { defaults, presets } = self
            .descriptor
            .behavior
            .pwm_servo
            .as_ref()
            .expect("validated pwm_servo settings");
        resolve_calibration(*defaults, presets.get(model).copied().unwrap_or_default())
    }
}

fn resolve_calibration(defaults: ServoCalibration, preset: PartialServoCalibration) -> ServoCal {
    ServoCal {
        min_us: preset.min_us.unwrap_or(defaults.min_us),
        max_us: preset.max_us.unwrap_or(defaults.max_us),
        min_angle: preset.min_angle.unwrap_or(defaults.min_angle),
        max_angle: preset.max_angle.unwrap_or(defaults.max_angle),
        frame_hz: preset.frame_hz.unwrap_or(defaults.frame_hz),
    }
}

pub static PWM_SERVO_KIT: LazyLock<DeclarativePwmServoKit> = LazyLock::new(|| {
    DeclarativePwmServoKit::from_yaml(
        labwired_config::embedded_device_yaml("servo").expect("embedded servo"),
    )
    .expect("valid servo")
});

/// Resolve a model using the built-in descriptor's calibration presets.
pub fn calibration_for(model: &str) -> ServoCal {
    PWM_SERVO_KIT.calibration_for(model)
}

impl PeripheralKit for LazyLock<DeclarativePwmServoKit> {
    fn metadata(&self) -> &KitMetadata {
        LazyLock::force(self).metadata()
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        LazyLock::force(self).attach(ctx)
    }
}

impl PeripheralKit for DeclarativePwmServoKit {
    fn metadata(&self) -> &KitMetadata {
        &self.metadata
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        let model = ctx.config_str("model").unwrap_or(ctx.device_type());
        let cal = self.calibration_for(model);
        if ctx.ext.config.contains_key("source_oe_pin") {
            anyhow::ensure!(
                ctx.config_i64("source_address").is_some()
                    && ctx.config_i64("source_channel").is_some(),
                "servo '{}' source_oe_pin requires source_address and source_channel",
                ctx.device_id()
            );
        }
        if let (Some(address), Some(channel)) = (
            ctx.config_i64("source_address"),
            ctx.config_i64("source_channel"),
        ) {
            anyhow::ensure!(
                (0..=0x7f).contains(&address) && (0..16).contains(&channel),
                "servo '{}' source_address must be a 7-bit I2C address and source_channel 0..15",
                ctx.device_id()
            );
            let source_oe = if ctx.ext.config.contains_key("source_oe_pin") {
                let pin = ctx.config_str("source_oe_pin").ok_or_else(|| {
                    anyhow::anyhow!(
                        "servo '{}' source_oe_pin must be a GPIO pin label",
                        ctx.device_id()
                    )
                })?;
                let (addr, bit) = crate::bus::SystemBus::resolve_pin_odr_pub(ctx.bus, pin)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "servo '{}' source_oe_pin '{}' does not resolve to a GPIO",
                            ctx.device_id(),
                            pin
                        )
                    })?;
                let supported = ctx
                    .bus
                    .find_peripheral_index(addr)
                    .is_some_and(|idx| ctx.bus.peripherals[idx].dev.gpio_routing(bit).is_some());
                anyhow::ensure!(
                    supported,
                    "servo '{}' source_oe_pin '{}' is not a modeled GPIO pad",
                    ctx.device_id(),
                    pin
                );
                Some((addr, bit))
            } else {
                None
            };
            let mut servo = Servo::with_source(
                ctx.device_id().to_string(),
                cal,
                address as u8,
                channel as u8,
            )
            .with_series_clock(ctx.bus.cycle_clock.clone(), ctx.bus.cpu_hz);
            servo.source_oe = source_oe;
            ctx.bus.observe_device(Arc::new(servo));
            ctx.bus.arm_servo_sampling();
            return Ok(());
        }
        let pin_label = self
            .descriptor
            .behavior
            .pins
            .get("signal")
            .and_then(|pin| pin.scalar())
            .and_then(|key| ctx.config_str(key))
            .or_else(|| ctx.config_str("signal_pin"))
            .or_else(|| ctx.config_str("control_pin"))
            .or_else(|| ctx.config_str("pwm_pin"))
            .or_else(|| ctx.config_str("pin"))
            .unwrap_or("GPIO18");
        let pin = ctx.parse_gpio_pin(pin_label).ok_or_else(|| {
            anyhow::anyhow!(
                "servo '{}' control/signal pin '{}' is not a parseable GPIO",
                ctx.device_id(),
                pin_label
            )
        })?;
        let pad_odr = ctx.resolve_pin_odr(pin_label);
        let mut servo = Servo::with_id(ctx.device_id().to_string(), cal, pin)
            .with_series_clock(ctx.bus.cycle_clock.clone(), ctx.bus.cpu_hz);
        if ctx.bus.cpu_hz > 0 {
            servo = servo.with_cycle_hz(ctx.bus.cpu_hz);
        }
        let servo = Arc::new(servo);
        if !ctx.install_gpio_observer(servo.clone()) {
            // No edge-reporting GPIO block (AVR, STM32, ...): watch the pad
            // from the output-register write hook instead, so a bit-banged
            // pulse (the AVR Servo library's Timer1 ISR) still steers it.
            if let Some((addr, bit)) = pad_odr {
                ctx.bus.gpio_devices.push(Box::new(ServoPadWatch {
                    id: ctx.device_id().to_string(),
                    servo: servo.clone(),
                    addr: [addr],
                    bit,
                    level: false,
                }));
            }
        }
        // Any LEDC model (classic ESP32: 16 channels, ESP32-S3: 8, ESP32-C3:
        // 6) reports its committed duties through the same observer. Without
        // an explicit `ledc_channel` the servo follows the channel the GPIO
        // matrix routes to its pad, so servos on different channels do not
        // all take the last `ledcWrite`.
        let ledc_channel = ctx.config_i64("ledc_channel");
        for name in ["ledc", "LEDC"] {
            if let Some(idx) = ctx.bus.find_peripheral_index_by_name(name) {
                let ledc = &mut ctx.bus.peripherals[idx].dev;
                let driver = match ledc_channel {
                    Some(ch) => LedcServoDriver::new(ch as u64, servo.clone()),
                    None => LedcServoDriver::routed(servo.clone()),
                };
                ledc.add_ledc_duty_observer(Arc::new(driver));
            }
        }
        // Likewise any MCPWM unit's operators (`mcpwm_set_duty`; ESP32Servo
        // prefers MCPWM on the S3), unless an explicit `ledc_channel` pins
        // the servo to LEDC.
        if ctx.config_i64("ledc_channel").is_none() {
            for name in ["mcpwm", "mcpwm0", "mcpwm1", "MCPWM"] {
                if let Some(idx) = ctx.bus.find_peripheral_index_by_name(name) {
                    let mcpwm = &mut ctx.bus.peripherals[idx].dev;
                    for op in 0..3 {
                        mcpwm.add_mcpwm_duty_observer(Arc::new(McpwmServoDriver::new(
                            op,
                            servo.clone(),
                        )));
                    }
                }
            }
        }
        ctx.bus.observe_device(servo);
        Ok(())
    }
}
