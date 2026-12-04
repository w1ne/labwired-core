// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Declarative temperature-dependent resistance, independent of any circuit.
use std::borrow::Cow;

use anyhow::{bail, Context, Result};
use labwired_config::DeviceDescriptor;

use crate::analog::ThermistorConfig;
use crate::peripherals::kit::{AttachCtx, Category, KitMetadata, PeripheralKit, Transport};
use crate::sim_input::{InputChannel, SimInput, SimInputError};

fn thermistor(descriptor: &DeviceDescriptor) -> Result<ThermistorConfig> {
    let spec = descriptor
        .behavior
        .resistance
        .as_ref()
        .context("analog_resistance is missing behavior.resistance")?;
    Ok(ThermistorConfig {
        resistor: "resistance".into(),
        r_ref_ohms: spec.r_ref_ohms.into(),
        beta_kelvin: spec.beta_kelvin.into(),
        reference_c: spec.reference_c.into(),
        min_c: spec.min_c.into(),
        max_c: spec.max_c.into(),
    })
}

pub fn validate_descriptor(descriptor: &DeviceDescriptor) -> Result<()> {
    if descriptor.behavior.primitive != "analog_resistance" {
        bail!("expected analog_resistance primitive");
    }
    if descriptor.behavior.analog.is_some() {
        bail!("an analog_resistance must not declare behavior.analog");
    }
    let spec = descriptor
        .behavior
        .resistance
        .as_ref()
        .context("analog_resistance is missing behavior.resistance")?;
    anyhow::ensure!(
        spec.min_c > -273.15_f32,
        "analog_resistance min_c must be above absolute zero"
    );
    thermistor(descriptor)?
        .validate()
        .context("analog_resistance")?;
    Ok(())
}

pub struct DeclarativeResistanceDevice {
    model: ThermistorConfig,
    channels: Vec<InputChannel>,
    temperature: f64,
}

impl DeclarativeResistanceDevice {
    pub fn output_ohms(&self) -> f64 {
        self.model
            .resistance(self.temperature)
            .expect("validated temperature and resistance")
    }
}

impl SimInput for DeclarativeResistanceDevice {
    fn input_channels(&self) -> &[InputChannel] {
        &self.channels
    }
    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        if key != "temperature" {
            return Err(SimInputError::UnknownChannel(key.into()));
        }
        self.model
            .resistance(value)
            .map_err(|error| SimInputError::Evaluation(format!("analog_resistance: {error}")))?;
        self.temperature = value;
        Ok(())
    }
}

pub struct DeclarativeResistanceKit {
    model: ThermistorConfig,
    metadata: KitMetadata,
}

impl DeclarativeResistanceKit {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let descriptor = DeviceDescriptor::from_yaml(yaml)?;
        validate_descriptor(&descriptor)?;
        let model = thermistor(&descriptor)?;
        let channel = InputChannel {
            key: Cow::Borrowed("temperature"),
            label: Cow::Borrowed("Temperature"),
            unit: Cow::Borrowed("°C"),
            min: model.min_c,
            max: model.max_c,
            default: Some(model.reference_c),
        };
        let meta = descriptor.metadata.as_ref();
        let label = meta
            .and_then(|m| m.label.clone())
            .unwrap_or_else(|| descriptor.r#type.clone());
        let summary = meta
            .and_then(|m| m.summary.clone())
            .unwrap_or_else(|| "Declarative resistance".into());
        let detail = meta
            .and_then(|m| m.detail.clone())
            .unwrap_or_else(|| summary.clone());
        let metadata = KitMetadata {
            device_type: Cow::Owned(descriptor.r#type),
            label: Cow::Owned(label),
            summary: Cow::Owned(summary),
            detail: Cow::Owned(detail),
            transport: Transport::Analog,
            category: Category::Analog,
            config_keys: Cow::Borrowed(&[]),
            labs: Cow::Borrowed(&[]),
            inputs: Cow::Owned(vec![channel]),
        };
        Ok(Self { model, metadata })
    }
    pub fn build(&self) -> Result<DeclarativeResistanceDevice> {
        Ok(DeclarativeResistanceDevice {
            model: self.model.clone(),
            channels: self.metadata.inputs.to_vec(),
            temperature: self.model.reference_c,
        })
    }
}

impl PeripheralKit for DeclarativeResistanceKit {
    fn metadata(&self) -> &KitMetadata {
        &self.metadata
    }
    fn attach(&self, _ctx: &mut AttachCtx<'_>) -> Result<()> {
        bail!("analog_resistance requires a co-simulation circuit binding")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const YAML: &str = "type: test:ntc\nbehavior:\n  primitive: analog_resistance\n  resistance: { r_ref_ohms: 10000, beta_kelvin: 3380, min_c: -55, max_c: 125 }\n";
    #[test]
    fn analog_resistance_validation_and_beta_law() {
        let kit = DeclarativeResistanceKit::from_yaml(YAML).unwrap();
        let mut device = kit.build().unwrap();
        assert_eq!(device.output_ohms(), 10000.0);
        device.set_input("temperature", 50.0).unwrap();
        let expected = 10000.0 * (3380.0_f64 * (1.0 / 323.15 - 1.0 / 298.15)).exp();
        assert!((device.output_ohms() / expected - 1.0).abs() < 1e-6);
        for temp in [-55.5, 125.5] {
            assert!(device.set_input("temperature", temp).is_err());
        }
        for invalid in [
            YAML.replace(
                "  resistance: { r_ref_ohms: 10000, beta_kelvin: 3380, min_c: -55, max_c: 125 }\n",
                "",
            ),
            YAML.replace("beta_kelvin: 3380", "beta_kelvin: 0"),
            YAML.replace("max_c: 125", "max_c: 20"),
            YAML.replace("beta_kelvin: 3380", "beta_kelvin: 0.000000000001")
                .replace("min_c: -55", "min_c: -273.15"),
            format!("{YAML}  analog: {{ formula: '1' }}\n"),
        ] {
            assert!(
                DeclarativeResistanceKit::from_yaml(&invalid).is_err(),
                "{invalid}"
            );
        }
    }
}
