// SPDX-License-Identifier: MIT
//! Attach a descriptor-driven stepper to GPIO pads.
use super::*;

impl DeclarativeStepperKit {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        Self::from_descriptor(DeviceDescriptor::from_yaml(yaml)?)
    }
    pub fn from_descriptor(descriptor: DeviceDescriptor) -> Result<Self> {
        ensure!(
            descriptor.behavior.primitive == "stepper",
            "expected stepper primitive"
        );
        ensure!(
            descriptor.behavior.stepper.is_some(),
            "stepper requires behavior.stepper"
        );
        let metadata = super::super::declarative_i2c::owned_gpio_metadata(
            &descriptor,
            std::borrow::Cow::Borrowed(&[]),
        );
        Ok(Self {
            descriptor,
            metadata,
        })
    }
    pub(super) fn spec(&self, ctx: &AttachCtx<'_>) -> Result<StepperSpec> {
        let mut s = self
            .descriptor
            .behavior
            .stepper
            .clone()
            .context("missing stepper settings")?;
        s.steps_per_rev = ctx.config_f64("steps_per_rev").unwrap_or(s.steps_per_rev);
        s.full_steps_per_rev = ctx
            .config_f64("full_steps_per_rev")
            .unwrap_or(s.full_steps_per_rev);
        s.microsteps = ctx
            .config_f64("microsteps")
            .or_else(|| {
                crate::peripherals::kit::registry::alias_param_default(
                    ctx.device_type(),
                    "microsteps",
                )
                .and_then(|v| v.parse().ok())
            })
            .unwrap_or(s.microsteps);
        s.enable_active_low = ctx
            .config_bool("enable_active_low")
            .unwrap_or(s.enable_active_low);
        s.initial_steps = ctx.config_i64("initial_steps").unwrap_or(s.initial_steps);
        s.min_steps = ctx.config_i64("min_steps").or(s.min_steps);
        s.max_steps = ctx.config_i64("max_steps").or(s.max_steps);
        s.limit_active_high = ctx
            .config_bool("limit_active_high")
            .unwrap_or(s.limit_active_high);
        s.min_limit_pin = ctx
            .config_str("min_limit_pin")
            .map(str::to_owned)
            .or(s.min_limit_pin);
        s.max_limit_pin = ctx
            .config_str("max_limit_pin")
            .map(str::to_owned)
            .or(s.max_limit_pin);
        ensure!(
            matches!(s.sequence.as_str(), "half" | "full" | "wave"),
            "unknown stepper sequence '{}'",
            s.sequence
        );
        Ok(s)
    }
}
/// Reject a pin role that is declared as a list: the generic engine drives one
/// pad per role, so a list binding cannot be honoured and must not silently fall
/// back to the role's default pad.
fn ensure_scalar_roles(
    descriptor: &labwired_config::DeviceDescriptor,
    device_id: &str,
) -> Result<()> {
    for role in [
        "coil_1", "coil_2", "coil_3", "coil_4", "step", "dir", "enable",
    ] {
        if let Some(pin) = descriptor.behavior.pins.get(role) {
            ensure!(
                pin.scalar().is_some(),
                "stepper '{}' pin role '{}' must be a single config key, not a pin list",
                device_id,
                role
            );
        }
    }
    Ok(())
}
pub static STEPPER_KIT: LazyLock<DeclarativeStepperKit> = LazyLock::new(|| {
    DeclarativeStepperKit::from_yaml(
        labwired_config::embedded_device_yaml("stepper").expect("embedded stepper"),
    )
    .expect("valid stepper")
});
impl PeripheralKit for LazyLock<DeclarativeStepperKit> {
    fn metadata(&self) -> &KitMetadata {
        LazyLock::force(self).metadata()
    }
    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        LazyLock::force(self).attach(ctx)
    }
}
impl PeripheralKit for DeclarativeStepperKit {
    fn metadata(&self) -> &KitMetadata {
        &self.metadata
    }
    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        let spec = self.spec(ctx)?;
        let binding = |role: &str| {
            self.descriptor
                .behavior
                .pins
                .get(role)
                .and_then(|p| p.scalar())
        };
        let coil_label =
            |role: &str, alt: &str| binding(role).and_then(|key| ctx.config_gpio_label(key, alt));
        let step_label = |role: &str, alt: &str| {
            binding(role).and_then(|key| ctx.config_str(key).or_else(|| ctx.config_str(alt)))
        };
        // An absent role falls back to its family default pad, but a role that is
        // declared with a pin *list* (`[first_step]`, `{config: first_step, count: 1}`)
        // cannot be a single control pad: reject it instead of silently driving the
        // default and discarding the declared wiring.
        ensure_scalar_roles(&self.descriptor, ctx.device_id())?;
        let coils = ["coil_1", "coil_2", "coil_3", "coil_4"];
        let alts = ["IN1", "IN2", "IN3", "IN4"];
        let coil_bound = coils
            .iter()
            .zip(alts)
            .any(|(role, alt)| coil_label(role, alt).is_some());
        let step_mode = step_label("step", "STEP").is_some() || step_label("dir", "DIR").is_some();
        // Explicit mode accepts only the strings "coil" and "step_dir".
        ensure!(
            !ctx.ext.config.contains_key("mode") || ctx.config_str("mode").is_some(),
            "stepper '{}' config mode must be 'coil' or 'step_dir'",
            ctx.device_id()
        );
        let family = ctx.config_str("mode").or_else(|| {
            crate::peripherals::kit::registry::alias_param_default(ctx.device_type(), "mode")
        });
        let coil_mode = match family {
            Some("coil") => true,
            Some("step_dir") => false,
            Some(other) => {
                anyhow::bail!(
                    "stepper '{}' has unknown mode '{}'; expected 'coil' or 'step_dir'",
                    ctx.device_id(),
                    other
                )
            }
            None if coil_bound && step_mode => anyhow::bail!(
                "stepper '{}' has conflicting coil and step/dir pins",
                ctx.device_id()
            ),
            None if coil_bound => true,
            None if step_mode => false,
            None => anyhow::bail!(
                "stepper '{}' requires coil pins or step/dir pins",
                ctx.device_id()
            ),
        };
        let calibration: &[f64] = if coil_mode {
            std::slice::from_ref(&spec.steps_per_rev)
        } else {
            &[spec.full_steps_per_rev, spec.microsteps]
        };
        ensure!(
            calibration.iter().all(|v| v.is_finite() && *v > 0.0),
            "stepper calibration must be finite and positive"
        );
        if !coil_mode {
            ensure!(
                spec.min_steps
                    .zip(spec.max_steps)
                    .is_none_or(|(min, max)| min <= max),
                "stepper '{}' has min_steps greater than max_steps",
                ctx.device_id()
            );
            ensure!(
                spec.min_limit_pin.is_none() || spec.min_steps.is_some(),
                "stepper '{}' min_limit_pin requires min_steps",
                ctx.device_id()
            );
            ensure!(
                spec.max_limit_pin.is_none() || spec.max_steps.is_some(),
                "stepper '{}' max_limit_pin requires max_steps",
                ctx.device_id()
            );
        }
        let labels: Vec<Option<String>> = if coil_mode {
            coils
                .iter()
                .zip(alts)
                .enumerate()
                .map(|(i, (role, alt))| {
                    Some(
                        coil_label(role, alt)
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("GPIO{}", 16 + i)),
                    )
                })
                .collect()
        } else {
            vec![
                Some(step_label("step", "STEP").unwrap_or("GPIO16").into()),
                Some(step_label("dir", "DIR").unwrap_or("GPIO17").into()),
                step_label("enable", "EN").map(str::to_owned),
            ]
        };
        let parsed: Vec<Option<u8>> = if coil_mode {
            coils
                .iter()
                .zip(alts)
                .enumerate()
                .map(|(i, (role, alt))| {
                    let default = format!("GPIO{}", 16 + i);
                    match binding(role) {
                        Some(key) => ctx.config_gpio_pin(key, alt, &default).map(Some),
                        None => ctx.parse_gpio_pin(&default).map(Some).with_context(|| {
                            format!(
                                "stepper '{}' default pin '{}' is not a parseable GPIO pad label",
                                ctx.device_id(),
                                default
                            )
                        }),
                    }
                })
                .collect::<Result<_>>()?
        } else {
            labels
                .iter()
                .map(|label| {
                    // Off-MCU labels may still be resolved by the STEP/DIR pad watch.
                    label.as_deref().and_then(|label| ctx.parse_gpio_pin(label))
                })
                .collect()
        };
        let native = labels
            .iter()
            .zip(&parsed)
            .all(|(l, p)| l.is_none() || p.is_some());
        let ids: Vec<Option<u8>> = if native {
            parsed
        } else {
            labels
                .iter()
                .enumerate()
                .map(|(i, l)| l.as_ref().map(|_| i as u8))
                .collect()
        };
        let mode = if coil_mode {
            Mode::Coil {
                pins: [
                    ids[0].unwrap(),
                    ids[1].unwrap(),
                    ids[2].unwrap(),
                    ids[3].unwrap(),
                ],
                sequence: match spec.sequence.as_str() {
                    "half" => &HALF,
                    "full" => &PAIRED,
                    "wave" => &SINGLE,
                    _ => unreachable!("sequence validated in spec"),
                },
            }
        } else {
            Mode::StepDir {
                step: ids[0].unwrap(),
                dir: ids[1].unwrap(),
                enable: ids[2],
                active_low: spec.enable_active_low,
            }
        };
        let resolve_limit = |label: Option<&str>| -> Result<Option<(u64, u8)>> {
            label
                .map(|pin| {
                    crate::bus::SystemBus::resolve_pin_idr_pub(ctx.bus, pin).ok_or_else(|| {
                        anyhow::anyhow!(
                            "stepper '{}' limit pin '{}' is not a resolvable MCU input",
                            ctx.device_id(),
                            pin
                        )
                    })
                })
                .transpose()
        };
        let min_limit = if coil_mode {
            None
        } else {
            resolve_limit(spec.min_limit_pin.as_deref())?
        };
        let max_limit = if coil_mode {
            None
        } else {
            resolve_limit(spec.max_limit_pin.as_deref())?
        };
        let motor = Arc::new(DeclarativeStepper::new(
            ctx.device_id(),
            ctx.device_type(),
            mode,
            &spec,
            super::super::supply::powered_from_config(ctx),
        ));
        let installed_native = native && ctx.install_gpio_observer(motor.clone());
        if !coil_mode && (!installed_native || min_limit.is_some() || max_limit.is_some()) {
            let mut pads = Vec::new();
            let mut addrs = Vec::new();
            if !installed_native {
                for (id, label) in ids.iter().zip(&labels) {
                    if let (Some(id), Some(label)) = (id, label) {
                        let (addr, bit) = ctx.resolve_pin_odr(label).ok_or_else(|| {
                            anyhow::anyhow!(
                                "stepper '{}' control pin '{}' is not a resolvable MCU output",
                                ctx.device_id(),
                                label
                            )
                        })?;
                        pads.push((*id, addr, bit, None));
                        if !addrs.contains(&addr) {
                            addrs.push(addr);
                        }
                    }
                }
            } else if let Some((addr, _)) = ctx.resolve_pin_odr(labels[0].as_deref().unwrap()) {
                addrs.push(addr);
            }
            let drive = |(addr, bit)| LimitDrive {
                addr,
                bit,
                active_high: spec.limit_active_high,
                last: None,
            };
            let mut watch = StepperPadWatch {
                id: ctx.device_id().into(),
                motor: motor.clone(),
                pads,
                addrs,
                min_limit: min_limit.map(drive),
                max_limit: max_limit.map(drive),
            };
            crate::bus::BusResidentDevice::service(&mut watch, ctx.bus, 0);
            ctx.bus.gpio_devices.push(Box::new(watch));
        }
        ctx.bus.observe_device(motor);
        Ok(())
    }
}
