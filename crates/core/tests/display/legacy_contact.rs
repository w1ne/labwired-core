// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Frozen oracle for the pre-V3 `Button` used by the SPDT parity harness.
//!
//! Scope: pin truth tables and channel rejection. The oracle pins the legacy
//! one-channel exposure too (`pressed` is the only discoverable input); choosing
//! a different exposed subset through `with_exposed_inputs` is a caller concern
//! covered by the board_io tests, not by this oracle.

use std::borrow::Cow;

use labwired_core::bus::{BusResidentDevice, DevicePins};
use labwired_core::sim_input::{InputChannel, SimInput, SimInputError};

pub(super) const CHANNELS: &[InputChannel] = &[
    channel("pressed", "Pressed"),
    channel("obstacle", "Obstacle detected"),
    channel("field", "Magnetic field"),
    channel("vibration", "Vibration"),
    channel("motion", "Motion detected"),
    channel("touch", "Touched"),
];

const fn channel(key: &'static str, label: &'static str) -> InputChannel {
    InputChannel {
        key: Cow::Borrowed(key),
        label: Cow::Borrowed(label),
        unit: Cow::Borrowed("bool"),
        min: 0.0,
        max: 1.0,
        default: None,
    }
}

#[derive(Debug)]
pub(super) struct LegacyContact {
    id: String,
    pressed: bool,
    contacts: Vec<Contact>,
}

#[derive(Debug)]
struct Contact {
    gpio: (u64, u8),
    active_high: bool,
    last_high: Option<bool>,
}

impl LegacyContact {
    pub(super) fn new(id: String, gpio: (u64, u8), active_high: bool) -> Self {
        let mut device = Self {
            id,
            pressed: false,
            contacts: Vec::new(),
        };
        device.add_contact(gpio, active_high);
        device
    }

    pub(super) fn add_contact(&mut self, gpio: (u64, u8), active_high: bool) {
        self.contacts.push(Contact {
            gpio,
            active_high,
            last_high: None,
        });
    }
}

impl SimInput for LegacyContact {
    fn input_channels(&self) -> &[InputChannel] {
        &CHANNELS[..1]
    }

    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        self.pressed = value >= 0.5;
        Ok(())
    }

    fn component_id(&self) -> Option<&str> {
        Some(&self.id)
    }
}

impl BusResidentDevice for LegacyContact {
    fn service(&mut self, pins: &mut dyn DevicePins, _now: u64) {
        self.flush_pending_input_drives(pins);
    }

    fn flush_pending_input_drives(&mut self, pins: &mut dyn DevicePins) {
        for contact in &mut self.contacts {
            let level = if self.pressed {
                contact.active_high
            } else {
                !contact.active_high
            };
            if contact.last_high != Some(level) {
                contact.last_high = Some(level);
                pins.drive_input_bit(contact.gpio.0, contact.gpio.1, level);
            }
        }
    }

    fn as_sim_input(&mut self) -> &mut dyn SimInput {
        self
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn needs_per_cycle_service(&self) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
