// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is dual-licensed:
// 1. Under the MIT License for open-source use
// 2. Under a commercial license for proprietary use
//
// SPDX-License-Identifier: MIT OR LabWired-Commercial

//! Generic declarative I²S serial-audio slot source (`primitive: i2s_device`).
//!
//! Drives a single stereo half (left or right) of an I²S frame with a
//! deterministic integer triangle tone packed into `slot_bits` at `align`
//! (`msb` or `lsb`), and tri-states (returns `0`) on the unselected half so
//! wrong-channel bring-up mistakes reproduce faithfully.

use std::any::Any;
use std::borrow::Cow;
use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use labwired_config::{DeviceDescriptor, I2sAlign, I2sChannelSide, I2sSpec};

use super::declarative_i2c::owned_i2s_metadata;
use crate::peripherals::device::I2sDevice;
use crate::peripherals::kit::{AttachCtx, KitMetadata, PeripheralKit};

/// Validate a declarative `i2s_device` descriptor before construction.
pub fn validate_descriptor(descriptor: &DeviceDescriptor) -> Result<&I2sSpec> {
    let behavior = &descriptor.behavior;
    if behavior.primitive != "i2s_device" {
        bail!(
            "expected primitive 'i2s_device', got '{}'",
            behavior.primitive
        );
    }
    let spec = behavior
        .i2s
        .as_ref()
        .context("i2s_device descriptor missing `behavior.i2s` block")?;
    if spec.data_bits == 0 || spec.data_bits > 32 {
        bail!(
            "behavior.i2s.data_bits must be in 1..=32 (got {})",
            spec.data_bits
        );
    }
    if spec.slot_bits < spec.data_bits || spec.slot_bits > 32 {
        bail!(
            "behavior.i2s.slot_bits ({}) must be in data_bits ({})..=32",
            spec.slot_bits,
            spec.data_bits
        );
    }
    if spec.tone_period_frames < 2 || spec.tone_period_frames % 2 != 0 {
        bail!(
            "behavior.i2s.tone_period_frames must be >= 2 and even (got {})",
            spec.tone_period_frames
        );
    }
    if !spec.default_level_pct.is_finite() || !(0.0..=100.0).contains(&spec.default_level_pct) {
        bail!(
            "behavior.i2s.default_level_pct must be finite in 0.0..=100.0 (got {})",
            spec.default_level_pct
        );
    }
    Ok(spec)
}

/// Generic declarative I²S slot source driven by a [`DeviceDescriptor`].
#[derive(Debug, serde::Serialize)]
pub struct DeclarativeI2sDevice {
    id: String,
    #[serde(skip)]
    spec: I2sSpec,
    channel: I2sChannelSide,
    level_pct: f64,
    phase: u32,
    driven_slots: u64,
    declined_slots: u64,
}

impl DeclarativeI2sDevice {
    /// Construct from a validated [`DeviceDescriptor`].
    pub fn from_descriptor(id: impl Into<String>, descriptor: &DeviceDescriptor) -> Result<Self> {
        let spec = validate_descriptor(descriptor)?.clone();
        let channel = spec.default_channel;
        let level_pct = spec.default_level_pct.clamp(0.0, 100.0);
        Ok(Self {
            id: id.into(),
            spec,
            channel,
            level_pct,
            phase: 0,
            driven_slots: 0,
            declined_slots: 0,
        })
    }

    /// Construct directly from embedded/inline YAML text.
    pub fn from_yaml(id: impl Into<String>, yaml: &str) -> Result<Self> {
        let descriptor: DeviceDescriptor =
            serde_yaml::from_str(yaml).context("parsing i2s_device YAML descriptor")?;
        Self::from_descriptor(id, &descriptor)
    }

    /// Override which stereo half this device drives.
    pub fn with_channel(mut self, channel: I2sChannelSide) -> Self {
        self.channel = channel;
        self
    }

    /// Set the synthetic tone amplitude percentage (`0.0..=100.0`).
    pub fn set_level_pct(&mut self, pct: f64) {
        if pct.is_finite() {
            self.level_pct = pct.clamp(0.0, 100.0);
        }
    }

    /// Stereo half this device drives.
    pub fn channel(&self) -> I2sChannelSide {
        self.channel
    }

    /// Number of slots driven on the selected channel.
    pub fn driven_slots(&self) -> u64 {
        self.driven_slots
    }

    /// Number of slots declined (tri-stated to 0) on the unselected channel.
    pub fn declined_slots(&self) -> u64 {
        self.declined_slots
    }

    fn next_sample(&mut self) -> i32 {
        let full_scale: i64 = (1i64 << (self.spec.data_bits - 1)) - 1;
        let half = self.spec.tone_period_frames / 2;
        let pos = self.phase % self.spec.tone_period_frames;
        let tri = if pos < half {
            (pos as i64 * 2 * full_scale) / half as i64 - full_scale
        } else {
            full_scale - ((pos - half) as i64 * 2 * full_scale) / half as i64
        };
        self.phase = self.phase.wrapping_add(1);
        let scaled = (tri * self.level_pct.clamp(0.0, 100.0) as i64) / 100;
        scaled as i32
    }

    fn pack_slot(&self, sample: i32) -> u32 {
        let mask: u32 = if self.spec.data_bits == 32 {
            u32::MAX
        } else {
            (1u32 << self.spec.data_bits) - 1
        };
        let masked = (sample as u32) & mask;
        match self.spec.align {
            I2sAlign::Msb => masked << (self.spec.slot_bits - self.spec.data_bits),
            I2sAlign::Lsb => masked,
        }
    }
}

impl I2sDevice for DeclarativeI2sDevice {
    fn next_slot(&mut self, right: bool) -> u32 {
        let mine = match self.channel {
            I2sChannelSide::Left => !right,
            I2sChannelSide::Right => right,
        };
        if !mine {
            self.declined_slots += 1;
            return 0;
        }
        self.driven_slots += 1;
        let sample = self.next_sample();
        self.pack_slot(sample)
    }

    fn component_id(&self) -> Option<&str> {
        Some(&self.id)
    }

    fn artifacts(
        &self,
        id: &str,
        _opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        vec![crate::inspect::Artifact {
            kind: self.spec.artifact_kind.clone(),
            id: id.to_string(),
            meta: serde_json::json!({
                "channel": match self.channel {
                    I2sChannelSide::Left => "left",
                    I2sChannelSide::Right => "right",
                },
                "driven_slots": self.driven_slots,
                "declined_slots": self.declined_slots,
                "level_pct": self.level_pct,
                "bits": self.spec.data_bits,
                "encoding": self.spec.encoding_label,
                "signal": self.spec.signal_note,
            }),
            bytes: None,
        }]
    }

    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}

/// [`PeripheralKit`] backed by any `primitive: i2s_device` descriptor.
pub struct DeclarativeI2sKit {
    descriptor: DeviceDescriptor,
    meta: KitMetadata,
}

impl DeclarativeI2sKit {
    /// Build a kit from a parsed descriptor.
    pub fn from_descriptor(descriptor: DeviceDescriptor) -> Result<Self> {
        validate_descriptor(&descriptor)?;
        let meta = owned_i2s_metadata(&descriptor, Cow::Borrowed(&[]));
        Ok(Self { descriptor, meta })
    }

    /// Build a kit from YAML text.
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let descriptor: DeviceDescriptor =
            serde_yaml::from_str(yaml).context("parsing i2s_device YAML descriptor")?;
        Self::from_descriptor(descriptor)
    }
}

impl PeripheralKit for DeclarativeI2sKit {
    fn metadata(&self) -> &KitMetadata {
        &self.meta
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        let default_channel = self
            .descriptor
            .behavior
            .i2s
            .as_ref()
            .map(|s| s.default_channel)
            .unwrap_or_default();
        let channel = match ctx.config_str("channel") {
            None => default_channel,
            Some("left" | "LEFT" | "Left") => I2sChannelSide::Left,
            Some("right" | "RIGHT" | "Right") => I2sChannelSide::Right,
            Some(other) => bail!(
                "{} '{}': channel '{}' is not a side of an I2S frame. Use \"left\" \
                 (L/R tied low) or \"right\" (L/R tied high) -- the mic drives exactly one.",
                self.meta.device_type,
                ctx.device_id(),
                other,
            ),
        };
        let dev = DeclarativeI2sDevice::from_descriptor(ctx.device_id(), &self.descriptor)?
            .with_channel(channel);
        ctx.attach_i2s_device(Box::new(dev))
    }
}

impl PeripheralKit for LazyLock<DeclarativeI2sKit> {
    fn metadata(&self) -> &KitMetadata {
        (**self).metadata()
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        (**self).attach(ctx)
    }
}

/// TDK InvenSense INMP441 24-bit I²S MEMS microphone (declarative `inmp441.yaml`).
pub static INMP441_KIT: LazyLock<DeclarativeI2sKit> = LazyLock::new(|| {
    DeclarativeI2sKit::from_yaml(
        labwired_config::embedded_device_yaml("inmp441").expect("inmp441 descriptor is embedded"),
    )
    .expect("inmp441.yaml is a valid declarative i2s descriptor")
});

/// Construct an INMP441 declarative I²S microphone on the given stereo channel.
pub fn inmp441(id: impl Into<String>, channel: I2sChannelSide) -> DeclarativeI2sDevice {
    DeclarativeI2sDevice::from_yaml(
        id,
        labwired_config::embedded_device_yaml("inmp441").expect("inmp441 descriptor is embedded"),
    )
    .expect("inmp441.yaml is a valid declarative i2s descriptor")
    .with_channel(channel)
}
