// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! `onewire_device` primitive on the MCU GPIO path.
//!
//! The part is the generic [`OneWireDevice`] the descriptor describes, the
//! same model the Flex co-simulation adapter (`cosim/onewire_device.rs`)
//! drives. Its one pin role binds to one GPIO pad as an open-drain,
//! wired-AND line:
//!
//! * the host level is what the MCU drives on the output register, with a
//!   disabled driver read as released (high, through the pull-up);
//! * the level the MCU samples on the input register is the host level AND
//!   NOT the part holding the line low.
//!
//! Device time is the bus cycle converted to nanoseconds with the resolved
//! `cpu_hz`. A store to the output register services the part at once, so a
//! slot edge has the cycle of the store; the per-cycle pass ends the presence
//! pulse and the read-zero hold on time.

use anyhow::{anyhow, Result};
use labwired_config::{DeviceDescriptor, ExternalDevice, PinBinding};

use super::{BusResidentDevice, DevicePins, SystemBus};
use crate::peripherals::components::declarative_onewire::OneWireDevice;

/// An [`OneWireDevice`] bound to one GPIO pad.
pub(crate) struct OneWirePad {
    device: OneWireDevice,
    /// Output-register (address, bit) the host drives.
    odr: (u64, u8),
    /// Input-register (address, bit) the MCU samples.
    idr: (u64, u8),
    /// The one write-hook address: `odr.0`.
    edge_addrs: [u64; 1],
    cpu_hz: u64,
    powered: bool,
    last_line: Option<bool>,
}

impl std::fmt::Debug for OneWirePad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OneWirePad")
            .field("id", &self.device.id())
            .field("odr", &self.odr)
            .field("idr", &self.idr)
            .field("cpu_hz", &self.cpu_hz)
            .finish()
    }
}

impl OneWirePad {
    fn time_ns(&self, cycle: u64) -> u64 {
        (u128::from(cycle) * 1_000_000_000 / u128::from(self.cpu_hz.max(1))) as u64
    }

    fn drive_line(&mut self, pins: &mut dyn DevicePins, line: bool) {
        if self.last_line == Some(line) {
            return;
        }
        self.last_line = Some(line);
        let (addr, bit) = self.idr;
        let _ = pins.drive_input_bit(addr, bit, line);
        pins.drive_idr_bit(addr, bit, line);
    }
}

impl SystemBus {
    /// `onewire_device` primitive → [`OneWirePad`]. The single pin role
    /// resolves through `behavior.pins[role]` to a `config:` key carrying the
    /// pad label, as for `gpio_device`; that pad binds at both ends.
    pub(super) fn attach_onewire_device(
        &mut self,
        ext: &ExternalDevice,
        desc: &DeviceDescriptor,
    ) -> Result<()> {
        let (role, binding) = desc
            .behavior
            .pins
            .iter()
            .next()
            .ok_or_else(|| anyhow!("onewire_device '{}' has no pin role", ext.id))?;
        let PinBinding::Scalar(key) = binding else {
            return Err(anyhow!(
                "onewire_device '{}' pin role '{role}' must bind a single pad",
                ext.id
            ));
        };
        let label = ext
            .config
            .get(key)
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .or_else(|| desc.behavior.pin_config_defaults.get(key).cloned())
            .ok_or_else(|| {
                anyhow!(
                    "onewire_device '{}' pin role '{role}' needs config key '{key}', which \
                     this placement does not set",
                    ext.id
                )
            })?;
        let odr = Self::resolve_pin_odr(self, &label).ok_or_else(|| {
            anyhow!(
                "onewire_device '{}' pin '{role}' ({label}) could not be resolved to a GPIO output",
                ext.id
            )
        })?;
        let idr = Self::resolve_pin_idr(self, &label).ok_or_else(|| {
            anyhow!(
                "onewire_device '{}' pin '{role}' ({label}) could not be resolved to a GPIO input",
                ext.id
            )
        })?;
        let device = OneWireDevice::from_descriptor(ext.id.clone(), desc, |key| {
            ext.config.get(key).and_then(|value| value.as_f64())
        })?;
        self.gpio_devices.push(Box::new(OneWirePad {
            device,
            odr,
            idr,
            edge_addrs: [odr.0],
            cpu_hz: super::declarative_device::param_cpu_hz(desc, ext, self.cpu_hz),
            powered: crate::peripherals::components::supply::powered_from_placement(ext),
            last_line: None,
        }));
        Ok(())
    }
}

impl BusResidentDevice for OneWirePad {
    fn service(&mut self, pins: &mut dyn DevicePins, now: u64) {
        let (addr, bit) = self.odr;
        let host = pins.released_output_bit(addr, bit).unwrap_or(true);
        if !self.powered {
            self.drive_line(pins, host);
            return;
        }
        let time_ns = self.time_ns(now);
        self.device.host_level(time_ns, host);
        self.device.service(time_ns);
        let line = host && !self.device.pulls_low(time_ns);
        self.drive_line(pins, line);
    }

    fn edge_service_addrs(&self) -> &[u64] {
        &self.edge_addrs
    }

    fn evidence(&self) -> Option<&dyn crate::inspect::DeviceEvidence> {
        Some(self)
    }

    fn as_sim_input(&mut self) -> &mut dyn crate::sim_input::SimInput {
        &mut self.device
    }

    fn id(&self) -> &str {
        self.device.id()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl crate::inspect::DeviceEvidence for OneWirePad {
    fn artifacts(
        &self,
        id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        let mut artifacts = self.device.artifacts(id);
        if !self.powered {
            artifacts = artifacts
                .into_iter()
                .map(crate::peripherals::components::supply::mark_unpowered)
                .collect();
        }
        artifacts
    }
}
