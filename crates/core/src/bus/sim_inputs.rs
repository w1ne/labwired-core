// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! SimInput discovery and dispatch on attached devices.

use super::*;

pub(crate) type SimInputVisitor<'a> =
    &'a mut dyn FnMut(&str, &mut dyn crate::sim_input::SimInput) -> bool;
pub(crate) type ExtraSimInputWalk<'a> = &'a mut dyn FnMut(SimInputVisitor<'_>) -> bool;

/// A component whose stimulus manifests as an analog level on an ADC channel
/// rather than as bytes on a bus — a potentiometer wiper, a thermistor
/// divider.
///
/// The device-physics math (voltage divider, Steinhart-Hart / beta equation)
/// stays inside the component; this trait is only the seam that lets the bus
/// ask "given your current state, what level is on the pin?" after a
/// [`crate::sim_input::SimInput`] set. That keeps ONE stimulus path — the
/// component owns its units and its physics, the bus owns the wiring.
pub trait AnalogSource: crate::sim_input::SimInput + Send {
    /// The channel level in millivolts for the source's current state.
    fn output_mv(&self) -> u16;
}

/// One analog source wired to a specific ADC channel.
pub struct AnalogInputSource {
    /// system.yaml `connection:` — the ADC controller that owns the channel.
    pub connection: String,
    /// Channel index within that controller.
    pub channel: u8,
    pub source: Box<dyn AnalogSource>,
    /// Passive transfer from the source pin to the ADC tap (unity if direct).
    pub(crate) adc_gain: f64,
}

impl AnalogInputSource {
    pub fn adc_mv(&self) -> u16 {
        (f64::from(self.source.output_mv()) * self.adc_gain).round() as u16
    }
}

impl SystemBus {
    /// Set the ambient temperature every on-chip temperature sensor on this
    /// bus reports, in °C (today: the STM32F1 ADC's IN16 sensor). Returns how
    /// many peripherals took it — `0` on a chip without a modelled sensor,
    /// and for a non-finite value. One world temperature, fanned out; a
    /// caller does not need to know which peripheral owns the sensor.
    pub fn set_ambient_temperature_c(&mut self, celsius: f64) -> usize {
        if !celsius.is_finite() {
            return 0;
        }
        self.peripherals
            .iter_mut()
            .map(|p| p.dev.set_ambient_temperature_c(celsius))
            .filter(|&took| took)
            .count()
    }

    /// Write `millivolts` into `channel` of the ADC named `connection`.
    ///
    /// Several unrelated ADC controller models exist
    /// ([`crate::peripherals::adc::Adc`] for STM32-class parts, `Esp32s3Sens`
    /// for the ESP32-S3 SAR ADC, `Esp32c3ApbSarAdc` for the C3, `Esp32SarAdc`
    /// for classic ESP32, `Rp2040Adc` for the RP2040), so this is the single
    /// choke point that hides which one a given system.yaml wired up — the
    /// analog kits are controller-agnostic, exactly as the I²C kits are via
    /// `attach_i2c_slave_with_route`.
    ///
    /// Falls back to a bus scan when `connection` names no ADC: S3 manifests
    /// declare `connection: "sar_adc_s3"` while the peripheral is registered as
    /// `sens_s3`, and that mismatch predates this path. The same fallback
    /// covers older playground emits that still say `adc1` on a C3 (real id is
    /// `apb_saradc`).
    pub(crate) fn seed_adc_channel(
        &mut self,
        connection: &str,
        channel: u8,
        millivolts: u16,
    ) -> bool {
        // An analog mux is a channel owner too (its Y inputs); it drives the
        // ADC behind it itself. See `bus/analog_mux.rs`.
        if let Some(accepted) = self.seed_analog_mux_input(connection, channel, millivolts) {
            return accepted;
        }
        if let Some(idx) = self.find_peripheral_index_by_name(connection) {
            if Self::seed_adc_at(self, idx, channel, millivolts) {
                return true;
            }
        } else if self
            .external_device_decls
            .iter()
            .any(|d| d.id == connection)
        {
            // The connection names another external device (a mux declared
            // AFTER this source, or a part that is not an ADC). The bus-scan
            // fallback below would put the level on the same channel number
            // of some unrelated ADC and report success.
            return false;
        }
        for idx in 0..self.peripherals.len() {
            if Self::seed_adc_at(self, idx, channel, millivolts) {
                return true;
            }
        }
        false
    }

    /// Drive the board's shared VDDA / ADC reference in volts. Every ADC
    /// peripheral that declares reference support takes the same rail value.
    pub(crate) fn seed_adc_reference_voltage(&mut self, volts: f64) -> bool {
        if !volts.is_finite() || volts < 0.0 {
            return false;
        }
        let mut found = false;
        let mut accepted = true;
        for peripheral in &mut self.peripherals {
            if peripheral.dev.supports_adc_reference_voltage() {
                found = true;
                // Every declared consumer must accept the rail. In particular,
                // zero may pass only when each model supports being unpowered.
                accepted &= peripheral.dev.set_adc_reference_voltage_v(volts);
            }
        }
        found && accepted
    }

    pub(crate) fn seed_adc_at(&mut self, idx: usize, channel: u8, millivolts: u16) -> bool {
        // Ask through the trait first. `Peripheral::set_adc_channel_input` is
        // where an ADC model says "this is my channel and I took it"; the
        // downcast chain below is the five models that predate the hook, and
        // it shrinks by one every time one of them implements it. A downcast
        // chain is not merely debt here: a new ADC that nobody remembered to
        // add an arm for is silently undrivable, and its lab shows a flat
        // line with no error anywhere.
        if self.peripherals[idx]
            .dev
            .set_adc_channel_input(channel, millivolts)
        {
            return true;
        }
        let Some(any) = self.peripherals[idx].dev.as_any_mut() else {
            return false;
        };
        if let Some(adc) = any.downcast_mut::<crate::peripherals::adc::Adc>() {
            adc.set_channel_input(channel, millivolts);
            return true;
        }
        if let Some(sens) = any.downcast_mut::<crate::peripherals::esp32s3::sens::Esp32s3Sens>() {
            sens.set_channel_input(channel, millivolts);
            return true;
        }
        if let Some(adc) =
            any.downcast_mut::<crate::peripherals::esp32c3::apb_saradc::Esp32c3ApbSarAdc>()
        {
            // ESP32-C3 oneshot path (IDF adc_oneshot / Arduino analogRead).
            adc.set_channel_input(channel, millivolts);
            return true;
        }
        if let Some(adc) = any.downcast_mut::<crate::peripherals::esp32::sar_adc::Esp32SarAdc>() {
            // Classic ESP32 SENS SAR ADC.
            adc.set_channel_input(channel, millivolts);
            return true;
        }
        if let Some(adc) = any.downcast_mut::<crate::peripherals::rp2040::adc::Rp2040Adc>() {
            // RP2040 inputs 0..3 are GPIO26..29; 4 is the temperature sensor.
            adc.set_channel_input(channel, millivolts);
            return true;
        }
        false
    }

    /// Push every analog source's current level onto its ADC channel.
    ///
    /// Called right after a stimulus set rather than per tick: these levels
    /// only change when someone drives them, so a per-cycle pass would be pure
    /// overhead on the hot loop.
    pub(crate) fn sync_analog_inputs(&mut self) {
        if self.analog_inputs.is_empty() {
            return;
        }
        // Snapshot first: seeding borrows `self.peripherals` mutably.
        let pending: Vec<(String, u8, u16)> = self
            .analog_inputs
            .iter()
            .map(|a| (a.connection.clone(), a.channel, a.adc_mv()))
            .collect();
        for (connection, channel, mv) in pending {
            self.seed_adc_channel(&connection, channel, mv);
        }
    }
}

impl SystemBus {
    /// Walk every attached device that accepts simulated input, in bus order,
    /// calling `f(owner_name, device)` for each. `owner_name` is the owning
    /// peripheral's bus name for transport-attached devices (I²C / SPI / UART
    /// stream) and the sensor `id` for devices that live directly on the bus
    /// (HC-SR04). Stops early when `f` returns `true`.
    ///
    /// This is the ONE walk behind `list_inputs` / `set_input`, so a device
    /// reachable here is reachable from discovery, dispatch, the manifest
    /// schema consumers, and every external surface (test-script stimuli, MCP,
    /// WASM) at once.
    ///
    /// What that guarantees, precisely: this walk reaches every attached device
    /// whose controller implements
    /// [`Peripheral::for_each_attached_sim_input`](crate::Peripheral::for_each_attached_sim_input),
    /// plus the bus-resident HC-SR04 sensors and analog sources below. It does
    /// NOT reach devices on a controller that has not implemented that seam —
    /// nothing here can, because the walk deliberately does no downcasting and
    /// so holds no list of controller types.
    ///
    /// It used to hold exactly such a list: a downcast chain over `I2c` / `Spi`
    /// / `Uart`, which meant the ESP32-C3 and ESP32-S3 controllers hosted
    /// devices that were invisible to every stimulus API despite passing their
    /// own unit tests. The chain is gone so that adding a controller can no
    /// longer silently subtract reachability; `crates/core/tests/
    /// sim_input_reachability.rs` is the gate that holds the line per chip.
    pub(crate) fn for_each_sim_input(
        &mut self,
        f: &mut dyn FnMut(&str, &mut dyn crate::sim_input::SimInput) -> bool,
    ) {
        for entry in self.peripherals.iter_mut() {
            // `entry.name` is borrowed for the closure while `entry.dev` is
            // borrowed mutably by the seam, so split the borrow explicitly.
            let name = &entry.name;
            let stop = entry.dev.for_each_attached_sim_input(&mut |si| f(name, si));
            if stop {
                return;
            }
        }
        for device in self.gpio_devices.iter_mut() {
            let id = device.id().to_string();
            if f(&id, device.as_sim_input()) {
                return;
            }
        }
        for analog in self.analog_inputs.iter_mut() {
            let connection = analog.connection.clone();
            if f(&connection, analog.source.as_mut()) {
                return;
            }
        }
    }

    /// Whether one walked device answers to `component`: its stamped
    /// system.yaml id first (the name an author writes), falling back to the
    /// owning peripheral's bus name.
    pub(crate) fn component_matches(
        component: Option<&str>,
        owner: &str,
        si: &dyn crate::sim_input::SimInput,
    ) -> bool {
        component.is_none_or(|c| si.component_id() == Some(c) || c == owner)
    }

    /// Discover every drivable input channel across attached devices, tagged
    /// with the owning component — the "what can an agent drive?" query
    /// behind `labwired_list_inputs` / the browser panel / the MCP stimulus
    /// surface. The owner is the device's system.yaml `external_devices` id
    /// when stamped (so discovery speaks the SAME vocabulary `set_input`'s
    /// `component` accepts), falling back to the peripheral's bus name.
    pub fn list_inputs(&mut self) -> Vec<(String, crate::sim_input::InputChannel)> {
        self.list_inputs_with(&mut |_| false)
    }

    pub(crate) fn list_inputs_with(
        &mut self,
        extra: ExtraSimInputWalk<'_>,
    ) -> Vec<(String, crate::sim_input::InputChannel)> {
        let mut out = Vec::new();
        out.extend(self.motors.iter().flat_map(|motor| {
            let id = match motor {
                crate::bus::motors::MotorRuntime::Dc { id, .. }
                | crate::bus::motors::MotorRuntime::Bldc { id, .. } => id,
            };
            let mut channels = vec![
                (id.clone(), crate::bus::motors::MOTOR_STALL_INPUT),
                (id.clone(), crate::bus::motors::MOTOR_QUADRATIC_DRAG_INPUT),
            ];
            if matches!(motor, crate::bus::motors::MotorRuntime::Bldc { .. }) {
                channels.push((id.clone(), crate::bus::motors::MOTOR_INVERTER_FAULT_INPUT));
                channels.push((
                    id.clone(),
                    crate::bus::motors::MOTOR_OVERCURRENT_FAULT_INPUT,
                ));
                channels.push((
                    id.clone(),
                    crate::bus::motors::MOTOR_UNDERVOLTAGE_FAULT_INPUT,
                ));
            }
            channels
        }));
        let mut push_dev = |name: &str, si: &mut dyn crate::sim_input::SimInput| {
            let owner = si.component_id().unwrap_or(name).to_string();
            for ch in si.input_channels() {
                out.push((owner.clone(), ch.clone()));
            }
            false
        };
        self.for_each_sim_input(&mut push_dev);
        extra(&mut push_dev);
        out
    }

    /// Read-only resolution: the same match/uniqueness rules `set_input`
    /// enforces, returning the matching channel's metadata WITHOUT applying a
    /// value. The pre-run validation primitive for the CLI stimulus surface;
    /// `set_input` resolves through it so validation and dispatch cannot
    /// drift, and callers can range-check against `InputChannel::{min,max}`
    /// before a run starts.
    pub fn resolve_input(
        &mut self,
        component: Option<&str>,
        channel: &str,
    ) -> Result<crate::sim_input::InputChannel, crate::sim_input::SimInputError> {
        self.resolve_input_with(component, channel, &mut |_| false)
    }

    pub(crate) fn resolve_input_with(
        &mut self,
        component: Option<&str>,
        channel: &str,
        extra: ExtraSimInputWalk<'_>,
    ) -> Result<crate::sim_input::InputChannel, crate::sim_input::SimInputError> {
        use crate::sim_input::SimInputError;
        // Motor stall inputs are not SimInput devices but answer the same
        // channel vocabulary; count them so resolution and `set_input` agree
        // on uniqueness before the SimInput walk.
        let mut matches = self.matching_motor_inputs(component, channel);
        let mut found = if matches == 1 {
            super::motors::motor_input_channel(channel)
        } else {
            None
        };
        let mut visit = |name: &str, si: &mut dyn crate::sim_input::SimInput| {
            if Self::component_matches(component, name, si) {
                if let Some(ch) = si.input_channels().iter().find(|c| c.key == channel) {
                    matches += 1;
                    found = Some(ch.clone());
                }
            }
            false
        };
        self.for_each_sim_input(&mut visit);
        extra(&mut visit);
        if matches == 0 {
            let missing = match component {
                Some(c) => format!("{c}/{channel}"),
                None => channel.to_string(),
            };
            return Err(SimInputError::NoDevice(missing));
        }
        if matches > 1 {
            return Err(SimInputError::Ambiguous {
                channel: channel.to_string(),
                matches,
            });
        }
        Ok(found.expect("exactly one match implies a found channel"))
    }

    /// Drive `channel` to `value` (in the channel's engineering unit) on the
    /// unique attached input device that exposes it. Generic over device type
    /// via [`crate::sim_input::SimInput`] — no per-type dispatch.
    ///
    /// `component`, when given, narrows resolution to the named device — the
    /// disambiguator when two devices expose the same channel key (e.g. two
    /// accelerometers on one bus, or `distance` on both a VL53L1X and an
    /// HC-SR04). It matches the external-device id from system.yaml
    /// (`fxos8700`, stamped onto the model at attach) or the owning
    /// peripheral's bus name (`i2c1`). Errors if no device (or more than one,
    /// after narrowing) exposes the channel, or the value is out of range.
    pub fn set_input(
        &mut self,
        component: Option<&str>,
        channel: &str,
        value: f64,
    ) -> Result<(), crate::sim_input::SimInputError> {
        self.set_input_with(component, channel, value, &mut |_| false)
    }

    pub(crate) fn set_input_with(
        &mut self,
        component: Option<&str>,
        channel: &str,
        value: f64,
        extra: ExtraSimInputWalk<'_>,
    ) -> Result<(), crate::sim_input::SimInputError> {
        self.reject_external_input_write(component, channel)?;
        self.apply_input_at_frontier_with(component, channel, value, extra)
    }

    /// Private ownership-bypass used only after a complete mechanical-frame
    /// preflight; no CPU instruction can interleave with this apply pass.
    pub(crate) fn apply_input_at_frontier(
        &mut self,
        component: Option<&str>,
        channel: &str,
        value: f64,
    ) -> Result<(), crate::sim_input::SimInputError> {
        self.apply_input_at_frontier_with(component, channel, value, &mut |_| false)
    }

    pub(crate) fn apply_input_at_frontier_with(
        &mut self,
        component: Option<&str>,
        channel: &str,
        value: f64,
        extra: ExtraSimInputWalk<'_>,
    ) -> Result<(), crate::sim_input::SimInputError> {
        // NoDevice / Ambiguous come from the shared resolution path (motor
        // stall inputs included). The device-level errors (UnknownChannel /
        // OutOfRange) still surface from the apply walk below, which is where
        // `require_channel` runs.
        self.resolve_input_with(component, channel, extra)?;
        // Motor stall inputs live on the motor runtimes, not on a SimInput
        // device; dispatch them after resolution so validation and dispatch
        // share one uniqueness rule.
        if self.set_motor_input(component, channel, value)? {
            return Ok(());
        }
        let mut result = None;
        self.for_each_sim_input(&mut |name, si| {
            if Self::component_matches(component, name, si)
                && si.input_channels().iter().any(|c| c.key == channel)
            {
                result = Some(si.set_input(channel, value));
                true
            } else {
                false
            }
        });
        if result.is_none() {
            extra(&mut |name, si| {
                if Self::component_matches(component, name, si)
                    && si.input_channels().iter().any(|c| c.key == channel)
                {
                    result = Some(si.set_input(channel, value));
                    true
                } else {
                    false
                }
            });
        }
        let result = result.unwrap_or(Ok(()));
        // An analog source's new state only reaches the firmware once its level
        // is on the ADC channel; do it here, at the single apply point, so no
        // caller can drive one and observe a stale conversion.
        if result.is_ok() {
            self.sync_analog_inputs();
            self.flush_gpio_device_inputs(component, channel);
        }
        result
    }

    /// Apply pending contact levels in attachment order, then service the
    /// addressed GPIO resident if it relies on stimulus and MMIO edges.
    pub(crate) fn flush_gpio_device_inputs(&mut self, component: Option<&str>, channel: &str) {
        let now = self.current_cycle;
        self.with_gpio_devices(|bus, devices| {
            let mut addressed = None;
            for (index, device) in devices.iter_mut().enumerate() {
                let owner_matches = component.is_none_or(|name| name == device.id());
                let matches = {
                    let si = device.as_sim_input();
                    (owner_matches || si.component_id() == component)
                        && si.input_channels().iter().any(|c| c.key == channel)
                };
                device.flush_pending_input_drives(bus);
                if matches {
                    addressed = Some(index);
                }
            }
            if let Some(index) = addressed {
                let device = &mut devices[index];
                if device.can_service_on_input() {
                    device.service(bus, now);
                }
            }
        });
    }

    /// Apply several input sets as ONE transaction: every set is resolved and
    /// range-checked first, and only if ALL are valid are any applied — so a
    /// multi-channel pose (an accelerometer's x/y/z, a GPS lat+lon) can never
    /// be half-applied, and the firmware can never observe a torn update
    /// (nothing steps between the applications). All-or-nothing: the first
    /// error aborts the whole batch with nothing written.
    pub fn set_inputs(
        &mut self,
        sets: &[(Option<&str>, &str, f64)],
    ) -> Result<(), crate::sim_input::SimInputError> {
        self.set_inputs_with(sets, &mut |_| false)
    }

    pub(crate) fn set_inputs_with(
        &mut self,
        sets: &[(Option<&str>, &str, f64)],
        extra: ExtraSimInputWalk<'_>,
    ) -> Result<(), crate::sim_input::SimInputError> {
        use crate::sim_input::SimInputError;
        // A one-element transaction uses the complete single-input resolver,
        // including virtual motor inputs that are not SimInput devices. There
        // is no partial-update risk for one set. Multi-input transactions keep
        // their existing device validation pass below.
        if let [(component, channel, value)] = sets {
            return self.set_input_with(*component, channel, *value, extra);
        }
        // Ownership is also a whole-batch preflight, before any writes.
        for &(component, channel, _) in sets {
            self.reject_external_input_write(component, channel)?;
        }
        // Validate pass: unique resolution + range for every set.
        for &(component, channel, value) in sets {
            let mut matches = 0usize;
            let mut range: Result<(), SimInputError> = Ok(());
            let mut visit = |name: &str, si: &mut dyn crate::sim_input::SimInput| {
                if Self::component_matches(component, name, si)
                    && si.input_channels().iter().any(|c| c.key == channel)
                {
                    matches += 1;
                    range = si.require_channel(channel, value).map(|_| ());
                }
                false
            };
            self.for_each_sim_input(&mut visit);
            extra(&mut visit);
            if matches == 0 {
                let missing = match component {
                    Some(c) => format!("{c}/{channel}"),
                    None => channel.to_string(),
                };
                return Err(SimInputError::NoDevice(missing));
            }
            if matches > 1 {
                return Err(SimInputError::Ambiguous {
                    channel: channel.to_string(),
                    matches,
                });
            }
            range?;
        }
        // Apply pass — validated above, so failures here can't strand a
        // partial batch short of a device error, which set_input surfaces.
        for &(component, channel, value) in sets {
            self.set_input_with(component, channel, value, extra)?;
        }
        Ok(())
    }

    fn reject_external_input_write(
        &mut self,
        component: Option<&str>,
        channel: &str,
    ) -> Result<(), crate::sim_input::SimInputError> {
        if self.external_mechanical_inputs.is_empty() {
            return Ok(());
        }
        let owned = self.external_mechanical_inputs.clone();
        let mut blocked = false;
        self.for_each_sim_input(&mut |name, si| {
            let owner = si.component_id().unwrap_or(name);
            blocked = Self::component_matches(component, name, si)
                && owned.iter().any(|(id, key)| id == owner && key == channel);
            blocked
        });
        if blocked {
            return Err(crate::sim_input::SimInputError::Evaluation(format!(
                "input '{channel}' is owned by the external mechanical frame"
            )));
        }
        Ok(())
    }

    /// Canonical identities after strict resolution, including bus-name aliases.
    pub(crate) fn canonical_atomic_input_keys(
        &mut self,
        sets: &[(Option<&str>, &str, f64)],
    ) -> Vec<(String, String)> {
        let mut keys = Vec::new();
        for &(component, channel, _) in sets {
            self.for_each_sim_input(&mut |name, si| {
                if Self::component_matches(component, name, si)
                    && si.input_channels().iter().any(|c| c.key == channel)
                {
                    keys.push((
                        si.component_id().unwrap_or(name).to_owned(),
                        channel.to_owned(),
                    ));
                    return true;
                }
                false
            });
        }
        keys.sort();
        keys
    }

    /// Strict preflight for an external mechanical frame. Unlike the legacy
    /// range-only batch, only devices promising atomic application may join.
    pub(crate) fn validate_atomic_inputs(
        &mut self,
        sets: &[(Option<&str>, &str, f64)],
    ) -> Result<(), crate::sim_input::SimInputError> {
        use crate::sim_input::SimInputError;
        // Resolve every target first. Virtual motor controls are intentionally
        // absent: changing ownership, load or a fault is not sensor feedback.
        for &(component, channel, value) in sets {
            let mut matches = 0usize;
            let mut range = Ok(());
            self.for_each_sim_input(&mut |name, si| {
                if Self::component_matches(component, name, si)
                    && si.input_channels().iter().any(|c| c.key == channel)
                {
                    matches += 1;
                    range = si.require_channel(channel, value).map(|_| ());
                }
                false
            });
            if matches == 0 {
                return Err(SimInputError::NoDevice(component.map_or_else(
                    || channel.to_owned(),
                    |id| format!("{id}/{channel}"),
                )));
            }
            if matches != 1 {
                return Err(SimInputError::Ambiguous {
                    channel: channel.to_owned(),
                    matches,
                });
            }
            range?;
        }
        let mut result = Ok(());
        self.for_each_sim_input(&mut |name, si| {
            let own: Vec<_> = sets
                .iter()
                .filter(|(component, channel, _)| {
                    Self::component_matches(*component, name, si)
                        && si.input_channels().iter().any(|c| c.key == *channel)
                })
                .map(|(_, channel, value)| (*channel, *value))
                .collect();
            if !own.is_empty() {
                result = si.validate_atomic_inputs(&own);
            }
            result.is_err()
        });
        result
    }

    /// Snapshot of the universal bus-transaction trace (logic analyzer):
    /// every I²C/SPI byte recorded so far by peripherals wired to
    /// `self.bus_trace` (see `crate::bus::bus_trace`), oldest first.
    pub fn bus_trace_snapshot(&self) -> Vec<bus_trace::BusTraceEvent> {
        self.bus_trace.snapshot()
    }

    /// Events the shared bus-trace ring dropped because it was full.
    pub fn bus_trace_evicted(&self) -> u64 {
        self.bus_trace.evicted()
    }
}

#[cfg(test)]
mod avr_cpu_sim_input_tests {
    use crate::bus::SystemBus;
    use crate::cpu::avr::Avr;
    use crate::peripherals::i2c::I2cDevice;
    use crate::sim_input::{InputChannel, SimInput, SimInputError};
    use crate::Machine;
    use std::borrow::Cow;

    #[derive(Debug)]
    struct MockI2cSensor {
        id: String,
        ax: f64,
        az: f64,
    }

    impl SimInput for MockI2cSensor {
        fn component_id(&self) -> Option<&str> {
            Some(&self.id)
        }
        fn input_channels(&self) -> &[InputChannel] {
            static CH: [InputChannel; 2] = [
                InputChannel {
                    key: Cow::Borrowed("ax"),
                    label: Cow::Borrowed("Accel X"),
                    unit: Cow::Borrowed("g"),
                    min: -16.0,
                    max: 16.0,
                    default: Some(0.0),
                },
                InputChannel {
                    key: Cow::Borrowed("az"),
                    label: Cow::Borrowed("Accel Z"),
                    unit: Cow::Borrowed("g"),
                    min: -16.0,
                    max: 16.0,
                    default: Some(1.0),
                },
            ];
            &CH
        }
        fn set_input(&mut self, channel: &str, value: f64) -> Result<(), SimInputError> {
            self.require_channel(channel, value)?;
            match channel {
                "ax" => self.ax = value,
                "az" => self.az = value,
                _ => unreachable!(),
            }
            Ok(())
        }
    }

    impl I2cDevice for MockI2cSensor {
        fn address(&self) -> u8 {
            0x68
        }
        fn write(&mut self, _byte: u8) {}
        fn read(&mut self) -> u8 {
            0
        }
        fn as_sim_input_mut(&mut self) -> Option<&mut dyn SimInput> {
            Some(self)
        }
    }

    #[test]
    fn avr_attached_i2c_sim_inputs_are_discoverable_and_drivable() {
        let mut cpu = Avr::new();
        cpu.push_i2c_slave(Box::new(MockI2cSensor {
            id: "imu".to_string(),
            ax: 0.0,
            az: 1.0,
        }));
        let mut machine = Machine::new(cpu, SystemBus::new());

        let inputs = machine.list_inputs();
        assert!(inputs.iter().any(|(c, ch)| c == "imu" && ch.key == "ax"));
        assert!(inputs.iter().any(|(c, ch)| c == "imu" && ch.key == "az"));

        let ch = machine
            .resolve_input(Some("imu"), "ax")
            .expect("imu/ax resolves");
        assert_eq!(ch.unit, "g");

        machine
            .set_input_on("imu", "ax", 0.5)
            .expect("single set applies");
        machine
            .set_inputs(&[(Some("imu"), "ax", -0.5), (Some("imu"), "az", 0.866)])
            .expect("atomic batch applies");
        assert!(machine.set_input_on("imu", "ax", 99.0).is_err());
    }
}
