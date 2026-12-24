// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The `wasm_block` primitive: a part whose behaviour is a sandboxed
//! WebAssembly module carried by its part pack. It implements the device
//! traits of the I2C, SPI and UART buses, so a bus treats it as any other
//! model. `docs/part-packs.md` ("Parts that are code") documents the functions
//! a module exports and imports.
//!
//! The module is untrusted ([`super::declarative_wasm_sandbox`]): it sees no
//! clock, random source, file or network, and its size, memory and the work of
//! each call are limited. Its first failure is permanent and names the part.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, ensure, Context, Result};
use labwired_config::DeviceDescriptor;
use wasmi::{Store, TypedFunc, WasmParams, WasmResults};

use super::declarative_i2c::owned_channels;
use super::declarative_wasm_sandbox::{decode, describe, export, start, Host, FUEL_PER_CALL};
use crate::inspect::{Artifact, InspectOpts};
use crate::peripherals::device::{I2cDevice, SpiDevice, UartStreamDevice};
use crate::sim_input::{InputChannel, SimInput, SimInputError};

pub(crate) const PRIMITIVE: &str = "wasm_block";

/// The longest time one `lw_advance_us` call covers, so that a long wait does
/// not have to fit in the work limit of one call.
const MAX_ADVANCE_US: u64 = 1_000;

type Settings = BTreeMap<String, serde_yaml::Value>;

/// The bus a block is placed on.
#[derive(Clone, Copy, PartialEq)]
enum Bus {
    I2c,
    Spi,
    Uart { baud: u32 },
}

struct Exports {
    advance: TypedFunc<i32, ()>,
    i2c_write: Option<TypedFunc<i32, ()>>,
    i2c_read: Option<TypedFunc<(), i32>>,
    spi: Option<TypedFunc<i32, i32>>,
    uart_rx: Option<TypedFunc<i32, ()>>,
    end: Option<TypedFunc<(), ()>>,
    input: Option<TypedFunc<(i32, f64), ()>>,
}

struct WasmBlock {
    /// The part as an error message names it.
    label: String,
    store: Store<Host>,
    exports: Exports,
    channels: Vec<InputChannel>,
    outputs: Vec<String>,
    fault: Option<String>,
    address: u8,
    /// One 10-bit character on the UART line.
    char_ns: u64,
    now_ns: u64,
    /// When the first queued byte has left the UART line.
    tx_due_ns: Option<u64>,
}

/// Check a pack before any bus is built: load the module as a bus would.
pub(crate) fn validate_descriptor(pack: &DeviceDescriptor) -> Result<()> {
    WasmBlock::load(pack, &pack.r#type, &Settings::new(), None).map(drop)
}

pub(crate) fn i2c(
    pack: &DeviceDescriptor,
    id: &str,
    settings: &Settings,
) -> Result<Box<dyn I2cDevice>> {
    Ok(Box::new(WasmBlock::load(
        pack,
        id,
        settings,
        Some(Bus::I2c),
    )?))
}

pub(crate) fn spi(
    pack: &DeviceDescriptor,
    id: &str,
    settings: &Settings,
) -> Result<Box<dyn SpiDevice>> {
    Ok(Box::new(WasmBlock::load(
        pack,
        id,
        settings,
        Some(Bus::Spi),
    )?))
}

pub(crate) fn uart(
    pack: &DeviceDescriptor,
    id: &str,
    settings: &Settings,
    baud: u32,
) -> Result<Box<dyn UartStreamDevice>> {
    let bus = Bus::Uart { baud };
    Ok(Box::new(WasmBlock::load(pack, id, settings, Some(bus))?))
}

impl WasmBlock {
    /// Decode, check and start the pack's module, then give it its inputs.
    /// `bus: None` checks the pack alone, before a placement is known.
    fn load(
        pack: &DeviceDescriptor,
        id: &str,
        settings: &Settings,
        bus: Option<Bus>,
    ) -> Result<Self> {
        let spec = pack
            .behavior
            .wasm
            .as_ref()
            .context("a wasm_block part needs a behavior.wasm section")?;
        let on_uart = matches!(bus, None | Some(Bus::Uart { .. }));
        let outputs = pack.behavior.outputs.len();
        let (store, instance, sends) = start(&decode(spec)?, outputs, on_uart)?;
        let reset = export::<(), ()>(&instance, &store, "lw_reset")?
            .context("the module does not export lw_reset")?;
        let exports = Exports {
            advance: export(&instance, &store, "lw_advance_us")?
                .context("the module does not export lw_advance_us")?,
            i2c_write: export(&instance, &store, "lw_i2c_write")?,
            i2c_read: export(&instance, &store, "lw_i2c_read")?,
            spi: export(&instance, &store, "lw_spi")?,
            uart_rx: export(&instance, &store, "lw_uart_rx")?,
            end: export(&instance, &store, "lw_end")?,
            input: export(&instance, &store, "lw_input")?,
        };
        let (answers, bus_name, bus_setting) = match bus {
            None => (true, "", ""),
            Some(Bus::I2c) => (
                exports.i2c_write.is_some() || exports.i2c_read.is_some(),
                "an I2C",
                "i2c_address",
            ),
            Some(Bus::Spi) => (exports.spi.is_some(), "an SPI", ""),
            Some(Bus::Uart { .. }) => (exports.uart_rx.is_some() || sends, "a UART", "baud"),
        };
        ensure!(
            answers,
            "part '{}' has no function for {bus_name} bus",
            pack.r#type
        );
        let mut channels = owned_channels(pack).into_owned();
        ensure!(
            channels.is_empty() || exports.input.is_some(),
            "the part declares inputs, but the module does not export lw_input"
        );
        for (key, value) in settings.iter().filter(|(key, _)| *key != bus_setting) {
            let channel = channels.iter_mut().find(|channel| channel.key == *key);
            let (Some(channel), Some(value)) = (channel, value.as_f64()) else {
                bail!("config '{key}' is not a number for an input of the part");
            };
            channel.default = Some(value);
        }
        let address = match settings.get("i2c_address") {
            Some(value) => value.as_u64().and_then(|value| u8::try_from(value).ok()),
            None => spec.i2c_address,
        };
        ensure!(
            address.is_some() || bus != Some(Bus::I2c),
            "the part needs an I2C address: behavior.wasm.i2c_address or config.i2c_address"
        );
        let char_ns = match bus {
            Some(Bus::Uart { baud }) => {
                ensure!(
                    settings
                        .get("baud")
                        .is_none_or(|own| own.as_u64() == Some(baud.into())),
                    "config 'baud' differs from the controller's {baud}"
                );
                10_000_000_000 / u64::from(baud)
            }
            _ => 0,
        };
        let mut block = Self {
            label: format!("part '{id}' ({})", pack.r#type),
            store,
            exports,
            channels,
            outputs: pack.behavior.outputs.clone(),
            fault: None,
            address: address.unwrap_or(0),
            char_ns,
            now_ns: 0,
            tx_due_ns: None,
        };
        block.call("lw_reset", Some(reset), ());
        for channel in block.channels.clone() {
            if let Some(value) = channel.default {
                block
                    .set_input(&channel.key, value)
                    .map_err(|cause| anyhow!("input '{}': {cause}", channel.key))?;
            }
        }
        match block.fault.take() {
            Some(fault) => bail!(fault),
            None => Ok(block),
        }
    }

    /// Call `function` with a full work limit. `None`: the module does not
    /// have it, or the part failed now or before.
    fn call<P: WasmParams, R: WasmResults>(
        &mut self,
        name: &str,
        function: Option<TypedFunc<P, R>>,
        arguments: P,
    ) -> Option<R> {
        let function = function.filter(|_| self.fault.is_none())?;
        let result = self
            .store
            .set_fuel(FUEL_PER_CALL)
            .and_then(|_| function.call(&mut self.store, arguments));
        match result {
            Ok(value) => Some(value),
            Err(cause) => {
                self.fail(name, &describe(&cause));
                None
            }
        }
    }

    fn fail(&mut self, name: &str, cause: &str) {
        let last = self.store.data().log.back();
        let last = last.map_or(String::new(), |line| format!("; its last log line: {line}"));
        self.fault = Some(format!("{} failed in {name}: {cause}{last}", self.label));
    }

    /// A byte the module answered; an idle line where it has no answer.
    fn answer(&mut self, name: &str, value: Option<i32>) -> u8 {
        let Some(value) = value else { return 0xff };
        u8::try_from(value).unwrap_or_else(|_| {
            self.fail(name, &format!("it returned {value}, which is not a byte"));
            0xff
        })
    }

    fn advance(&mut self, mut us: u64) {
        while us > 0 && self.fault.is_none() {
            let step = us.min(MAX_ADVANCE_US);
            us -= step;
            self.call("lw_advance_us", Some(self.exports.advance), step as i32);
        }
    }

    fn end(&mut self) {
        self.call("lw_end", self.exports.end, ());
    }

    /// Start the character time of the first queued byte.
    fn arm_tx(&mut self) {
        let waiting = self
            .store
            .data()
            .tx
            .as_ref()
            .is_some_and(|tx| !tx.is_empty());
        if waiting && self.tx_due_ns.is_none() {
            self.tx_due_ns = Some(self.now_ns + self.char_ns);
        }
    }

    fn state(&self, id: &str) -> Vec<Artifact> {
        let host = self.store.data();
        let outputs: BTreeMap<_, _> = self.outputs.iter().zip(&host.outputs).collect();
        vec![Artifact {
            kind: "device_state".into(),
            id: id.into(),
            meta: serde_json::json!({ "outputs": outputs, "log": host.log }),
            bytes: None,
        }]
    }
}

impl I2cDevice for WasmBlock {
    fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }
    fn address(&self) -> u8 {
        self.address
    }
    fn read(&mut self) -> u8 {
        let value = self.call("lw_i2c_read", self.exports.i2c_read, ());
        self.answer("lw_i2c_read", value)
    }
    fn write(&mut self, data: u8) {
        self.call("lw_i2c_write", self.exports.i2c_write, data.into());
    }
    fn stop(&mut self) {
        self.end();
    }
    fn advance_time_us(&mut self, us: u64) {
        self.advance(us);
    }
    fn artifacts(&self, id: &str, _: &InspectOpts) -> Vec<Artifact> {
        self.state(id)
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn SimInput> {
        Some(self)
    }
}

impl SpiDevice for WasmBlock {
    fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }
    fn transfer(&mut self, mosi_byte: u8) -> u8 {
        let value = self.call("lw_spi", self.exports.spi, mosi_byte.into());
        self.answer("lw_spi", value)
    }
    fn cs_release(&mut self) {
        self.end();
    }
    fn cs_pin(&self) -> &str {
        "" // The Flex bus selects by number.
    }
    fn advance_time_us(&mut self, us: u64) {
        self.advance(us);
    }
    fn artifacts(&self, id: &str, _: &InspectOpts) -> Vec<Artifact> {
        self.state(id)
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn SimInput> {
        Some(self)
    }
}

impl UartStreamDevice for WasmBlock {
    fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }
    fn observed(&self, name: &str) -> Option<i64> {
        let index = self.outputs.iter().position(|output| output == name)?;
        Some(self.store.data().outputs[index])
    }
    fn paced_by_device(&self) -> bool {
        true
    }
    fn on_tx_byte(&mut self, byte: u8) {
        self.call("lw_uart_rx", self.exports.uart_rx, byte.into());
        self.arm_tx();
    }
    fn poll(&mut self, elapsed_us: u32) -> Option<u8> {
        self.arm_tx();
        self.advance(elapsed_us.into());
        self.now_ns += u64::from(elapsed_us) * 1_000;
        self.arm_tx();
        let due = self.tx_due_ns.filter(|due| *due <= self.now_ns)?;
        let tx = self.store.data_mut().tx.as_mut()?;
        let byte = tx.pop_front();
        self.tx_due_ns = (!tx.is_empty()).then_some(due + self.char_ns);
        byte
    }
    fn artifacts(&self, id: &str, _: &InspectOpts) -> Vec<Artifact> {
        self.state(id)
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn SimInput> {
        Some(self)
    }
}

impl SimInput for WasmBlock {
    fn input_channels(&self) -> &[InputChannel] {
        &self.channels
    }
    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        let index = self.channels.iter().position(|channel| channel.key == key);
        let index = index.map_or(-1, |index| index as i32);
        self.call("lw_input", self.exports.input, (index, value));
        match &self.fault {
            Some(fault) => Err(SimInputError::Evaluation(fault.clone())),
            None => Ok(()),
        }
    }
}
