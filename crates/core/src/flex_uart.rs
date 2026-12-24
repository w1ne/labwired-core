// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Functional UART transport over the same declarative devices as the MCU path.
//! Bytes and model clocks are real; pads, electrical levels and MCU registers are
//! outside this path. A shared half-duplex receiver rejects simultaneous replies.

use crate::cosim::{CosimSignalValue, CosimSignals};
use crate::flex_i2c::{apply_inputs, bind_inputs, InputBinding};
use crate::peripherals::components::declarative_i2c::owned_channels;
use crate::peripherals::components::declarative_uart::DeclarativeUartDevice;
use crate::peripherals::components::declarative_wasm_block as wasm_block;
use crate::peripherals::device::UartStreamDevice;
use crate::{SimResult, SimulationError};
use labwired_config::{FlexUartBus, FlexUartDevice, FLEX_UART_MAX_BAUD};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};

const RX_CAPACITY: usize = 4096;
const TRACE_CAPACITY: usize = 8192;

#[derive(Debug, Clone, Serialize)]
pub struct FlexUartByte {
    pub bus: u32,
    pub time_ns: u64,
    pub direction: &'static str,
    pub byte: u8,
}

#[derive(Debug, Serialize)]
pub struct FlexUartTraceBatch {
    pub time_unit: &'static str,
    pub bytes: Vec<FlexUartByte>,
    pub next_cursor: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FlexUartBusSummary {
    pub name: String,
    pub baud_rate: u32,
    pub direction_signal: Option<String>,
    pub devices: Vec<labwired_config::FlexUartDevice>,
    pub not_modeled: &'static [&'static str],
}

struct Device {
    id: String,
    model: Box<dyn UartStreamDevice>,
    inputs: Vec<InputBinding>,
    outputs: BTreeMap<String, String>,
}

struct Bus {
    name: String,
    baud_rate: u32,
    direction_signal: Option<String>,
    tx_signal: Option<String>,
    devices: Vec<Device>,
    rx: VecDeque<u8>,
    remainder_ns: u64,
    time_ns: u64,
}

pub(crate) struct UartBuses {
    buses: Vec<Bus>,
    summaries: Vec<FlexUartBusSummary>,
    trace: VecDeque<FlexUartByte>,
    recorded: u64,
}

fn error(message: impl Into<String>) -> SimulationError {
    SimulationError::Other(message.into())
}

fn transmitting(bus: &Bus, signals: &CosimSignals) -> SimResult<bool> {
    match bus.direction_signal.as_ref() {
        None => Ok(false),
        Some(signal) => match signals.get(signal) {
            Some(CosimSignalValue::Bool(level)) => Ok(*level),
            _ => Err(error(format!(
                "UART '{}' direction signal '{signal}' is not Boolean",
                bus.name
            ))),
        },
    }
}

/// The model of one declared device, checked against the bus's baud rate.
fn build_model(
    path: &str,
    device: &FlexUartDevice,
    baud_rate: u32,
    parts: &[labwired_config::PartPack],
) -> SimResult<Box<dyn UartStreamDevice>> {
    if let Some(pack) = crate::flex_parts::pack(parts, &device.device_type)
        .filter(|pack| pack.behavior.primitive == wasm_block::PRIMITIVE)
    {
        return wasm_block::uart(pack, &device.id, &device.config, baud_rate)
            .map_err(|cause| error(format!("{path}: {cause:#}")));
    }
    let desc = crate::flex_parts::descriptor(parts, &device.device_type)?
        .filter(|d| d.behavior.primitive == "uart_device")
        .ok_or_else(|| {
            error(format!(
                "{path}: no declarative uart_device for '{}'",
                device.device_type
            ))
        })?;
    if desc
        .behavior
        .uart
        .as_ref()
        .is_some_and(|uart| uart.char_bits() != 10)
    {
        return Err(error(format!(
            "{path}: Flex UART currently supports 8N1 (10-bit characters) only"
        )));
    }
    let mut model = DeclarativeUartDevice::new(device.id.clone(), &desc, owned_channels(&desc))
        .map_err(|e| error(format!("{path}: {e:#}")))?;
    if !model.paced_by_device() {
        return Err(error(format!(
            "{path}: Flex UART requires device-paced output (uart.pace: device or silence framing)"
        )));
    }
    for (key, value) in &device.config {
        if key == "baud" {
            let baud = value
                .as_u64()
                .filter(|v| *v > 0 && *v <= 10_000_000)
                .ok_or_else(|| error(format!("{path}: baud must be 1..=10000000")))?;
            model.set_baud(baud as u32);
        } else if let Some(value) = value.as_i64() {
            if !model.seed_var(key, value) {
                model.seed_input(key, value as f64);
            }
        } else if let Some(value) = value.as_f64() {
            model.seed_input(key, value);
        }
    }
    if let Some(baud) = model.declared_baud() {
        if baud != baud_rate {
            return Err(error(format!(
                "{path}: device baud {baud} differs from controller baud {}",
                baud_rate
            )));
        }
    }
    Ok(Box::new(model))
}

impl UartBuses {
    pub(crate) fn new(
        configs: &[FlexUartBus],
        units: &BTreeMap<String, String>,
        parts: &[labwired_config::PartPack],
    ) -> SimResult<Self> {
        let mut buses = Vec::new();
        let mut summaries = Vec::new();
        for config in configs {
            let mut devices = Vec::new();
            for device in &config.devices {
                let path = format!("UART device '{}'", device.id);
                let mut model = build_model(&path, device, config.baud_rate, parts)?;
                for name in device.outputs.keys() {
                    if model.observed(name).is_none() {
                        return Err(error(format!("{path}: unknown observed variable '{name}'")));
                    }
                }
                let (inputs, _) = bind_inputs(
                    &path,
                    &device.id,
                    model.as_sim_input_mut(),
                    &device.inputs,
                    units,
                )?;
                devices.push(Device {
                    id: device.id.clone(),
                    model,
                    inputs,
                    outputs: device.outputs.clone(),
                });
            }
            summaries.push(FlexUartBusSummary {
                name: config.name.clone(),
                baud_rate: config.baud_rate,
                direction_signal: config.direction_signal.clone(),
                devices: config.devices.clone(),
                not_modeled: &[
                    "electrical_levels",
                    "pad_waveforms",
                    "MCU_registers",
                    "parity_and_stop_bit_faults",
                ],
            });
            buses.push(Bus {
                name: config.name.clone(),
                baud_rate: config.baud_rate,
                direction_signal: config.direction_signal.clone(),
                tx_signal: config.tx_signal.clone(),
                devices,
                rx: VecDeque::new(),
                remainder_ns: 0,
                time_ns: 0,
            });
        }
        Ok(Self {
            buses,
            summaries,
            trace: VecDeque::new(),
            recorded: 0,
        })
    }

    pub(crate) fn device_count(&self) -> u64 {
        self.buses.iter().map(|b| b.devices.len() as u64).sum()
    }
    pub(crate) fn work_cost(&self, delta_ns: u64) -> u64 {
        self.buses
            .iter()
            .map(|b| {
                (b.remainder_ns.saturating_add(delta_ns) / 1000)
                    .saturating_mul(b.devices.len() as u64)
            })
            .fold(0, u64::saturating_add)
    }
    pub(crate) fn chunk_ns(&self, share: u64) -> u64 {
        if self.device_count() == 0 {
            u64::MAX
        } else {
            1000u64.saturating_mul(share.saturating_sub(1))
        }
    }

    /// Why a device model can no longer answer, if one cannot.
    pub(crate) fn fault(&self) -> Option<&str> {
        self.buses
            .iter()
            .flat_map(|bus| &bus.devices)
            .find_map(|device| device.model.fault())
    }

    /// What every device holds, as inspect artifacts named by device id.
    pub(crate) fn artifacts(
        &self,
        opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        self.buses
            .iter()
            .flat_map(|bus| &bus.devices)
            .flat_map(|device| device.model.artifacts(&device.id, opts))
            .collect()
    }

    pub(crate) fn summaries(&self) -> &[FlexUartBusSummary] {
        &self.summaries
    }

    pub(crate) fn bus_id(&self, name: &str) -> SimResult<u32> {
        self.buses
            .iter()
            .position(|b| b.name == name)
            .map(|i| i as u32)
            .ok_or_else(|| error(format!("unknown UART bus '{name}'")))
    }

    pub(crate) fn configure(&mut self, id: u32, baud: u32) -> SimResult<()> {
        let bus = self
            .buses
            .get_mut(id as usize)
            .ok_or_else(|| error("unknown UART bus"))?;
        // Only a device can disagree with the firmware's rate.
        if bus.devices.is_empty() && (1..=FLEX_UART_MAX_BAUD).contains(&baud) {
            bus.baud_rate = baud;
        }
        if baud != bus.baud_rate {
            return Err(error(format!(
                "UART '{}' configured at {baud}; model declares {}",
                bus.name, bus.baud_rate
            )));
        }
        Ok(())
    }

    pub(crate) fn sync_inputs(&mut self, signals: &CosimSignals) -> SimResult<()> {
        for bus in &mut self.buses {
            transmitting(bus, signals)?;
            for device in &mut bus.devices {
                apply_inputs(
                    &device.id,
                    device.model.as_sim_input_mut(),
                    &mut device.inputs,
                    signals,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn publish(&self, signals: &mut CosimSignals) {
        for bus in &self.buses {
            for device in &bus.devices {
                for (variable, signal) in &device.outputs {
                    let Some(value) = device.model.observed(variable) else {
                        continue; // Checked when the device was built.
                    };
                    let value = CosimSignalValue::I64(value);
                    if signals.get(signal) != Some(&value) {
                        signals.insert(signal.clone(), value);
                    }
                }
            }
        }
    }

    fn record(&mut self, event: FlexUartByte) {
        self.recorded += 1;
        if self.trace.len() == TRACE_CAPACITY {
            self.trace.pop_front();
        }
        self.trace.push_back(event);
    }

    pub(crate) fn write(
        &mut self,
        id: u32,
        byte: u8,
        time_ns: u64,
        signals: &CosimSignals,
        levels: &mut crate::flex_pads::PadQueue,
    ) -> SimResult<()> {
        let bus = self
            .buses
            .get_mut(id as usize)
            .ok_or_else(|| error("unknown UART bus"))?;
        if bus.direction_signal.is_some() && !transmitting(bus, signals)? {
            return Err(error(format!(
                "UART '{}' write while half-duplex transmit is disabled",
                bus.name
            )));
        }
        for device in &mut bus.devices {
            device.model.on_tx_byte(byte);
        }
        if let Some(tx) = &bus.tx_signal {
            crate::flex_pads::uart(levels, tx, bus.baud_rate, time_ns, byte);
        }
        self.record(FlexUartByte {
            bus: id,
            time_ns,
            direction: "tx",
            byte,
        });
        Ok(())
    }

    pub(crate) fn available(&self, id: u32) -> SimResult<usize> {
        self.buses
            .get(id as usize)
            .map(|b| b.rx.len())
            .ok_or_else(|| error("unknown UART bus"))
    }

    pub(crate) fn read(&mut self, id: u32) -> SimResult<Option<u8>> {
        self.buses
            .get_mut(id as usize)
            .map(|b| b.rx.pop_front())
            .ok_or_else(|| error("unknown UART bus"))
    }

    pub(crate) fn advance_ns(&mut self, delta_ns: u64, signals: &CosimSignals) -> SimResult<()> {
        let mut emitted = Vec::new();
        for (index, bus) in self.buses.iter_mut().enumerate() {
            let tx = transmitting(bus, signals)?;
            let total = bus.remainder_ns + delta_ns;
            let mut elapsed_us = total / 1000;
            bus.remainder_ns = total % 1000;
            // The descriptor clock has one-microsecond resolution. Use fixed
            // boundaries so arbitrary host partitions cannot move an off-grid
            // response deadline or silence-frame boundary. Each model gets
            // its elapsed time exactly once. Work is bounded before entry.
            let quantum_us = 1;
            while elapsed_us > 0 {
                let step = elapsed_us.min(quantum_us);
                elapsed_us -= step;
                bus.time_ns += step * 1000;
                let mut reply = None;
                for device in &mut bus.devices {
                    if let Some(byte) = device.model.poll(step as u32) {
                        if reply.is_some() {
                            return Err(error(format!(
                                "UART '{}' simultaneous replies: bus collision",
                                bus.name
                            )));
                        }
                        reply = Some(byte);
                    }
                }
                if let Some(byte) = reply {
                    if tx {
                        return Err(error(format!(
                            "UART '{}' device replied while controller transmit was enabled",
                            bus.name
                        )));
                    }
                    if bus.rx.len() == RX_CAPACITY {
                        return Err(error(format!(
                            "UART '{}' receive buffer overflow",
                            bus.name
                        )));
                    }
                    bus.rx.push_back(byte);
                    emitted.push(FlexUartByte {
                        bus: index as u32,
                        time_ns: bus.time_ns,
                        direction: "rx",
                        byte,
                    });
                }
            }
        }
        emitted.sort_by_key(|e| e.time_ns);
        for event in emitted {
            self.record(event);
        }
        Ok(())
    }

    pub(crate) fn snapshot(&self, cursor: u64) -> FlexUartTraceBatch {
        let start = self.recorded.saturating_sub(self.trace.len() as u64);
        FlexUartTraceBatch {
            time_unit: "ns",
            bytes: self
                .trace
                .iter()
                .skip(cursor.saturating_sub(start).min(self.trace.len() as u64) as usize)
                .cloned()
                .collect(),
            next_cursor: self.recorded,
            dropped: start,
        }
    }
}
