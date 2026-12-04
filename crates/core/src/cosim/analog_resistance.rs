// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Route a declarative temperature-dependent resistance into a circuit.
use crate::analog::{AnalogChannel, AnalogTrace, AnalogTraceHandle};
use crate::cosim::{CosimAdapter, CosimInputKind, CosimSignalValue, CosimStep, CosimStepResult};
use crate::peripherals::components::declarative_resistance::{
    DeclarativeResistanceDevice, DeclarativeResistanceKit,
};
use crate::sim_input::SimInput;
use crate::{SimResult, SimulationError};
use labwired_config::{CosimModelConfig, DeviceDescriptor};
use serde_yaml::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, MutexGuard};

pub(super) fn build_analog_resistance_adapter(
    config: &CosimModelConfig,
) -> SimResult<Box<dyn CosimAdapter>> {
    let device_type = config
        .config
        .get("device_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let descriptor = super::behavior::catalog_descriptor(device_type)
        .map_err(|error| {
            SimulationError::Other(format!(
                "analog-resistance model '{}': {error:#}",
                config.id
            ))
        })?
        .ok_or_else(|| {
            SimulationError::Other(format!(
                "analog-resistance model '{}': unknown device_type '{device_type}'",
                config.id
            ))
        })?;
    build_analog_resistance_adapter_from(config, &descriptor)
}

pub(super) fn build_analog_resistance_adapter_from(
    config: &CosimModelConfig,
    descriptor: &DeviceDescriptor,
) -> SimResult<Box<dyn CosimAdapter>> {
    Adapter::new(config, descriptor)
        .map(|adapter| Box::new(adapter) as Box<dyn CosimAdapter>)
        .map_err(|error| {
            SimulationError::Other(format!(
                "analog-resistance model '{}': {error:#}",
                config.id
            ))
        })
}

struct Adapter {
    device: DeclarativeResistanceDevice,
    input_units: HashMap<String, String>,
    input_defaults: HashMap<String, CosimSignalValue>,
    output_alias: String,
    trace: Option<(AnalogTraceHandle, usize)>,
    trace_cycle: u64,
}
impl Adapter {
    fn new(config: &CosimModelConfig, descriptor: &DeviceDescriptor) -> anyhow::Result<Self> {
        anyhow::ensure!(config.model.is_none(), "model paths are not supported");
        anyhow::ensure!(config.step_ns > 0, "step_ns must be greater than zero");
        anyhow::ensure!(
            config.config.len() == 1 && config.config.contains_key("device_type"),
            "config must contain only device_type"
        );
        let device_type = config
            .config
            .get("device_type")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("config.device_type must be a nonempty string"))?;
        anyhow::ensure!(
            device_type == descriptor.r#type,
            "device_type does not match descriptor"
        );
        anyhow::ensure!(
            config.outputs.len() == 1,
            "an analog_resistance must declare exactly one output (ohms)"
        );
        anyhow::ensure!(
            config.inputs.len() == 1 && config.inputs.contains_key("temperature"),
            "an analog_resistance must declare exactly one input: temperature"
        );
        let device =
            DeclarativeResistanceKit::from_yaml(&serde_yaml::to_string(descriptor)?)?.build()?;
        let channel = &device.input_channels()[0];
        let input_units = HashMap::from([(channel.key.to_string(), channel.unit.to_string())]);
        let input_defaults = HashMap::from([(
            channel.key.to_string(),
            CosimSignalValue::F64(channel.default.unwrap()),
        )]);
        Ok(Self {
            device,
            input_units,
            input_defaults,
            output_alias: config.outputs.keys().next().unwrap().clone(),
            trace: None,
            trace_cycle: 0,
        })
    }
}
impl CosimAdapter for Adapter {
    fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
        let value = step.inputs.get("temperature").ok_or_else(|| {
            SimulationError::Other("missing analog-resistance input 'temperature'".into())
        })?;
        let value = match value {
            CosimSignalValue::F64(v) => *v,
            CosimSignalValue::I64(v) => *v as f64,
            other => {
                return Err(SimulationError::Other(format!(
                    "analog-resistance temperature requires a number, got {other:?}"
                )))
            }
        };
        self.device
            .set_input("temperature", value)
            .map_err(|error| {
                SimulationError::Other(format!("analog-resistance input 'temperature': {error}"))
            })?;
        let ohms = self.device.output_ohms();
        if let Some((trace, base)) = &self.trace {
            lock(trace).push(*base, self.trace_cycle, step.time_ns, &[ohms]);
        }
        self.trace_cycle = self.trace_cycle.saturating_add(1);
        Ok(CosimStepResult {
            outputs: BTreeMap::from([(self.output_alias.clone(), CosimSignalValue::F64(ohms))]),
        })
    }
    fn attach_analog_trace(&mut self, trace: &AnalogTraceHandle, prefix: &str) {
        let channel = AnalogChannel {
            name: format!("{prefix}{}", self.output_alias),
            unit: "ohm".into(),
        };
        let base = lock(trace).register_channels(&[channel]);
        self.trace = Some((Arc::clone(trace), base));
    }
    fn input_kind(&self, name: &str) -> Option<CosimInputKind> {
        self.input_units
            .contains_key(name)
            .then_some(CosimInputKind::Number)
    }
    fn input_unit(&self, name: &str) -> Option<&str> {
        self.input_units.get(name).map(String::as_str)
    }
    fn input_initial_value(&self, name: &str) -> Option<CosimSignalValue> {
        self.input_defaults.get(name).cloned()
    }
}
fn lock(trace: &AnalogTraceHandle) -> MutexGuard<'_, AnalogTrace> {
    trace.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analog_resistance_adapter_routes_temperature_and_ohms() {
        let descriptor = DeviceDescriptor::from_yaml(
            r#"
type: test:ntc
behavior:
  primitive: analog_resistance
  resistance: { r_ref_ohms: 10000, beta_kelvin: 3380, min_c: -55, max_c: 125 }
"#,
        )
        .unwrap();
        let config: CosimModelConfig = serde_yaml::from_str(
            r#"
id: ntc
adapter: behavior
step_ns: 1000
inputs: { temperature: env.temperature }
outputs: { resistance: sensor.ohms }
config: { device_type: "test:ntc" }
"#,
        )
        .unwrap();
        let mut adapter = build_analog_resistance_adapter_from(&config, &descriptor).unwrap();
        assert_eq!(adapter.input_unit("temperature"), Some("°C"));
        assert_eq!(
            adapter.input_initial_value("temperature"),
            Some(CosimSignalValue::F64(25.0))
        );
        let trace = Arc::new(std::sync::Mutex::new(AnalogTrace::new(8)));
        adapter.attach_analog_trace(&trace, "ntc.");
        assert_eq!(lock(&trace).channels()[0].unit, "ohm");
        let output = adapter
            .step(CosimStep {
                time_ns: 1000,
                dt_ns: 1000,
                inputs: BTreeMap::from([("temperature".into(), CosimSignalValue::F64(25.0))]),
            })
            .unwrap();
        assert_eq!(output.outputs["resistance"], CosimSignalValue::F64(10000.0));
        let error = adapter
            .step(CosimStep {
                time_ns: 2000,
                dt_ns: 1000,
                inputs: BTreeMap::from([("temperature".into(), CosimSignalValue::F64(126.0))]),
            })
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("thermistor temperature must be within -55..125 C"));
        let mut invalid = config.clone();
        invalid.config.insert("channel".into(), Value::from(0));
        assert!(build_analog_resistance_adapter_from(&invalid, &descriptor).is_err());
        invalid = config.clone();
        invalid.outputs.clear();
        assert!(build_analog_resistance_adapter_from(&invalid, &descriptor).is_err());
    }
}
