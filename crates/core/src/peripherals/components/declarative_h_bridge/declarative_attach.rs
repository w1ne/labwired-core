// SPDX-License-Identifier: MIT
//! Descriptor-driven bridge pin binding and pad sampling.
use super::HBridge;
use crate::peripherals::kit::AttachCtx;
use anyhow::{anyhow, ensure, Result};
use labwired_config::DeviceDescriptor;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct Spec {
    device_output_prefix: String,
    absent_enable_high: bool,
    modes: Vec<Mode>,
}
#[derive(Deserialize)]
struct Mode {
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    trigger_keys: Vec<String>,
    #[serde(default)]
    pad_fallback: bool,
    /// Whether this mode may drive its terminals from
    /// `device-output://<device>/<role>` references. Opt-in, because the
    /// hand-written IBT-2 path accepted MCU pads or logic rails and rejected
    /// a reference there; only the IN1/IN2 mode ever accepted one.
    #[serde(default)]
    device_output: bool,
    channels: Vec<Channel>,
}
#[derive(Deserialize)]
struct Channel {
    suffix: String,
    #[serde(default)]
    trigger_keys: Vec<String>,
    controls: Vec<Control>,
}
#[derive(Deserialize)]
struct Control {
    keys: Vec<String>,
    default: Option<String>,
}
fn spec(desc: &DeviceDescriptor) -> Result<Spec> {
    let value = desc
        .behavior
        .h_bridge
        .clone()
        .ok_or_else(|| anyhow!("h_bridge requires behavior.h_bridge"))?;
    let spec: Spec = serde_yaml::from_value(value)?;
    ensure!(
        spec.device_output_prefix == DEVICE_OUTPUT_PREFIX && !spec.modes.is_empty(),
        "h_bridge device_output_prefix must be '{DEVICE_OUTPUT_PREFIX}': the bus discovers \
         device-output links with that one parser, so a divergent prefix would attach here \
         yet stay invisible to supply/output-role resolution"
    );
    for mode in &spec.modes {
        ensure!(!mode.channels.is_empty(), "h_bridge mode requires channels");
        ensure!(
            !(mode.pad_fallback && mode.device_output),
            "h_bridge mode cannot combine pad_fallback with device-output references: a \
             fallback mode binds MCU pads it can sample, so a reference there would attach \
             with the terminal stuck low instead of failing"
        );
        for channel in &mode.channels {
            ensure!(
                (2..=4).contains(&channel.controls.len())
                    && channel.controls.iter().all(|c| !c.keys.is_empty())
                    && channel.controls[..2].iter().all(|c| c.default.is_some()),
                "h_bridge channel requires two defaulted inputs and up to two enables"
            );
            for control in &channel.controls {
                let Some(default) = control.default.as_deref() else {
                    continue;
                };
                ensure!(
                    parse_device_output_ref(default).is_none(),
                    "h_bridge control default '{default}' cannot be a {DEVICE_OUTPUT_PREFIX} \
                     reference: the bus discovers those links from placement config, so a \
                     descriptor-only default would bind an observer that no role ever is \
                     delivered to and the terminal would stay low -- wire the reference in the \
                     placement instead"
                );
            }
        }
    }
    Ok(spec)
}
pub(crate) fn validate_descriptor(desc: &DeviceDescriptor) -> Result<()> {
    spec(desc).map(|_| ())
}

const DEVICE_OUTPUT_PREFIX: &str = "device-output://";
fn parse_reference(label: &str, prefix: &str) -> Option<(String, String)> {
    let (device, role) = label.strip_prefix(prefix)?.rsplit_once('/')?;
    if device.is_empty() || role.is_empty() {
        return None;
    }
    Some((device.to_string(), role.to_string()))
}
pub(crate) fn parse_device_output_ref(label: &str) -> Option<(String, String)> {
    parse_reference(label, DEVICE_OUTPUT_PREFIX)
}

pub(crate) fn attach(ctx: &mut AttachCtx<'_>, desc: &DeviceDescriptor) -> Result<()> {
    let spec = spec(desc)?;
    let mode = spec
        .modes
        .iter()
        .find(|mode| {
            mode.types.iter().any(|t| t == ctx.device_type())
                || mode
                    .trigger_keys
                    .iter()
                    .any(|k| ctx.ext.config.contains_key(k))
        })
        .or_else(|| {
            spec.modes
                .iter()
                .find(|m| m.types.is_empty() && m.trigger_keys.is_empty())
        })
        .ok_or_else(|| anyhow!("h_bridge '{}' has no matching mode", ctx.device_id()))?;
    for channel in &mode.channels {
        if !channel.trigger_keys.is_empty()
            && !channel
                .trigger_keys
                .iter()
                .any(|k| ctx.ext.config.contains_key(k))
        {
            continue;
        }
        let labels: Vec<Option<String>> = channel
            .controls
            .iter()
            .map(|c| {
                c.keys
                    .iter()
                    .find_map(|k| ctx.config_str(k))
                    .map(str::to_owned)
                    .or_else(|| c.default.clone())
            })
            .collect();
        let mut labels = labels;
        labels.resize(4, None);
        let refs: Vec<_> = labels
            .iter()
            .map(|l| {
                l.as_deref()
                    .filter(|_| mode.device_output)
                    .and_then(parse_device_output_ref)
            })
            .collect();
        if !mode.device_output {
            if let Some(reference) = labels
                .iter()
                .flatten()
                .find(|label| parse_device_output_ref(label).is_some())
            {
                return Err(anyhow!(
                    "{} '{}': control '{reference}' is a device-output reference, but this \
                     mode binds MCU pads or logic rails (the hand-written kit resolved these terminals \
                     from the MCU ODR); use a mode that declares device_output: true",
                    ctx.device_type(),
                    ctx.device_id()
                ));
            }
        }
        // A terminal ID belongs to this bridge, not to an MCU register or
        // parser namespace. Each terminal is sampled independently, including
        // multiple terminals wired to the same physical pad or output role.
        let ids: Vec<Option<u8>> = labels
            .iter()
            .enumerate()
            .map(|(i, label)| label.as_ref().map(|_| i as u8))
            .collect();
        let motor = Arc::new(
            HBridge::new_with_enables(
                format!("{}-{}", ctx.device_id(), channel.suffix),
                ids[0].unwrap(),
                ids[1].unwrap(),
                ids[2],
                ids[3],
            )
            .with_absent_enable_high(
                spec.absent_enable_high,
                channel.controls.len().saturating_sub(2),
            )
            .with_declared_id(ctx.device_id())
            .with_powered(super::super::supply::powered_from_config(ctx)),
        );
        let mut pads = Vec::new();
        for (i, label) in labels.iter().enumerate() {
            let Some(label) = label else { continue };
            if refs[i].is_some() {
                continue;
            }
            let id = ids[i].unwrap();
            if mode.pad_fallback {
                if let Some(high) = crate::bus::classify_logic_rail(label) {
                    motor.on_gpio_edge(id, high, 0);
                    continue;
                }
            }
            let (peripheral, pad) = ctx.bus.resolve_physical_pad(label).ok_or_else(|| {
                anyhow!(
                    "{} '{}': control pin '{label}' is not a resolvable MCU pad{}",
                    ctx.device_type(),
                    ctx.device_id(),
                    if mode.device_output {
                        " or device-output reference"
                    } else {
                        ""
                    }
                )
            })?;
            pads.push((id, peripheral, pad, None, false));
        }
        if !pads.is_empty() {
            let mut watch = BridgePadWatch {
                id: ctx.device_id().to_string(),
                motor: motor.clone(),
                pads,
            };
            crate::bus::BusResidentDevice::service(&mut watch, ctx.bus, 0);
            ctx.bus.gpio_devices.push(Box::new(watch));
        }
        for (i, reference) in refs.into_iter().enumerate() {
            if let Some((device, role)) = reference {
                ctx.bind_device_output_observer(device, role, motor.clone(), ids[i].unwrap());
            }
        }
        ctx.bus.observe_device(motor);
    }
    Ok(())
}

#[derive(Debug)]
struct BridgePadWatch {
    id: String,
    motor: Arc<HBridge>,
    pads: Vec<(u8, usize, u8, Option<bool>, bool)>,
}
impl crate::bus::BusResidentDevice for BridgePadWatch {
    fn service(&mut self, pins: &mut dyn crate::bus::DevicePins, _now: u64) {
        for (id, peripheral, pad, previous, previously_driven) in &mut self.pads {
            let level = pins.resolved_pad_bit(*peripheral, *pad);
            let driven = pins.resolved_pad_driven(*peripheral, *pad);
            if *previous != level || (driven && !*previously_driven) {
                // A released or contended terminal fails low, but an initially
                // floating pad is not a command and must not generate an edge.
                self.motor
                    .on_gpio_sample(*id, level.unwrap_or(false), driven);
                *previous = level;
            }
            *previously_driven = driven;
        }
    }
    // Stores are serviced by the write hook. Timer AF edges and external pad
    // drives move a pad without a store, so the ordinary tick samples them.
    // Neither needs the CPU clamped to one instruction per batch.
    fn needs_per_cycle_service(&self) -> bool {
        false
    }
    fn needs_tick_service(&self) -> bool {
        true
    }
    fn service_on_any_peripheral_write(&self) -> bool {
        true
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
impl crate::sim_input::SimInput for BridgePadWatch {
    fn input_channels(&self) -> &[crate::sim_input::InputChannel] {
        &[]
    }
    fn set_input(&mut self, key: &str, value: f64) -> Result<(), crate::sim_input::SimInputError> {
        self.require_channel(key, value).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_parser_requires_nonempty_device_and_role() {
        assert_eq!(
            parse_device_output_ref("device-output://bank/nested/P0"),
            Some(("bank/nested".into(), "P0".into()))
        );
        for label in [
            "device-output://",
            "device-output:///P0",
            "device-output://bank/",
            "GPIO2",
        ] {
            assert_eq!(parse_device_output_ref(label), None);
        }
    }

    #[test]
    fn descriptor_drives_mode_and_electrical_role_order() {
        let desc = DeviceDescriptor::embedded("l298n").unwrap().unwrap();
        let spec = spec(&desc).unwrap();
        let alternate = &spec.modes[0];
        assert!(alternate.types.iter().any(|t| t == "ibt2"));
        assert_eq!(alternate.channels[0].controls[0].keys[0], "rpwm_pin");
        assert_eq!(alternate.channels[0].controls[1].keys[0], "lpwm_pin");
        assert_eq!(
            alternate.channels[0].controls[2].default.as_deref(),
            Some("GND")
        );
        assert_eq!(
            alternate.channels[0].controls[3].default.as_deref(),
            Some("GND")
        );
        assert!(spec.absent_enable_high);
    }

    /// Only the IN1/IN2 mode takes `device-output://` references; the IBT-2
    /// mode accepts MCU pads or logic rails, as the hand-written kit did.
    #[test]
    fn only_the_pad_mode_opts_into_device_output_references() {
        let desc = DeviceDescriptor::embedded("l298n").unwrap().unwrap();
        let spec = spec(&desc).unwrap();
        assert!(
            !spec.modes[0].device_output,
            "IBT-2 mode rejects references"
        );
        assert!(spec.modes[1].device_output, "IN1/IN2 mode takes references");
    }

    /// One parser serves both inspect-side discovery and attach, so a
    /// descriptor may not invent its own prefix.
    #[test]
    fn a_divergent_reference_prefix_is_rejected_at_validation() {
        let mut desc = DeviceDescriptor::embedded("l298n").unwrap().unwrap();
        let mut value = desc.behavior.h_bridge.clone().unwrap();
        value["device_output_prefix"] = serde_yaml::Value::String("ref://".into());
        desc.behavior.h_bridge = Some(value);
        let error = validate_descriptor(&desc).unwrap_err().to_string();
        assert!(error.contains(DEVICE_OUTPUT_PREFIX), "{error}");
    }

    /// The bus discovers `device-output://` links from placement config, so a
    /// reference that only exists as a descriptor default would bind an
    /// observer nobody feeds: the control would sit low forever. Such a
    /// descriptor is refused rather than attached.
    #[test]
    fn a_reference_valued_control_default_is_rejected_at_validation() {
        let mut desc = DeviceDescriptor::embedded("l298n").unwrap().unwrap();
        let mut value = desc.behavior.h_bridge.clone().unwrap();
        value["modes"][1]["channels"][0]["controls"][2]["default"] =
            serde_yaml::Value::String("device-output://expander/P0".into());
        desc.behavior.h_bridge = Some(value);
        let error = validate_descriptor(&desc).unwrap_err().to_string();
        assert!(error.contains("device-output://expander/P0"), "{error}");
        assert!(error.contains("placement config"), "{error}");
    }

    /// A fallback mode samples the MCU pads it binds, so it cannot also claim
    /// reference terminals: that combination would attach with a stuck-low
    /// control instead of reporting the placement error.
    #[test]
    fn a_mode_cannot_mix_pad_fallback_with_device_output_references() {
        let mut desc = DeviceDescriptor::embedded("l298n").unwrap().unwrap();
        let mut value = desc.behavior.h_bridge.clone().unwrap();
        value["modes"][0]["device_output"] = serde_yaml::Value::Bool(true);
        desc.behavior.h_bridge = Some(value);
        let error = validate_descriptor(&desc).unwrap_err().to_string();
        assert!(error.contains("pad_fallback"), "{error}");
    }
}
