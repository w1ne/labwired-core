// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! `wasm_block` in a build without the `flex-script` feature, which carries
//! the interpreter: every pack is refused, never ignored.

use crate::peripherals::device::{I2cDevice, SpiDevice, UartStreamDevice};
use anyhow::{bail, Result};
use labwired_config::DeviceDescriptor;
use std::collections::BTreeMap;

pub(crate) const PRIMITIVE: &str = "wasm_block";

type Settings = BTreeMap<String, serde_yaml::Value>;

pub(crate) fn validate_descriptor(_: &DeviceDescriptor) -> Result<()> {
    bail!("this build cannot run wasm_block parts (feature flex-script is off)")
}

pub(crate) fn i2c(d: &DeviceDescriptor, _: &str, _: &Settings) -> Result<Box<dyn I2cDevice>> {
    validate_descriptor(d).map(|_| unreachable!("always refused"))
}

pub(crate) fn spi(d: &DeviceDescriptor, _: &str, _: &Settings) -> Result<Box<dyn SpiDevice>> {
    validate_descriptor(d).map(|_| unreachable!("always refused"))
}

pub(crate) fn uart(
    d: &DeviceDescriptor,
    _: &str,
    _: &Settings,
    _: u32,
) -> Result<Box<dyn UartStreamDevice>> {
    validate_descriptor(d).map(|_| unreachable!("always refused"))
}
