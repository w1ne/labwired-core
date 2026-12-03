// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Compose existing analog sources and GPIO contacts under one component id.

use std::borrow::Cow;
use std::collections::HashMap;

use anyhow::{bail, ensure, Context, Result};
use labwired_config::{
    AnalogMap, DeviceDescriptor, ExternalDevice, InputSpec, PartGroupEntry, PartPack,
};

use super::declarative_analog::{self, DeclarativeAnalogDevice, DeclarativeAnalogKit};
use crate::bus::{sim_inputs::AnalogSource, SystemBus};
use crate::peripherals::kit::{AttachCtx, KitMetadata, PeripheralKit};
use crate::sim_input::{InputChannel, SimInput, SimInputError};

pub struct DeclarativePartGroupKit {
    descriptor: DeviceDescriptor,
    metadata: KitMetadata,
}

impl DeclarativePartGroupKit {
    pub fn from_descriptor(descriptor: DeviceDescriptor) -> Self {
        let channels = declarative_analog::owned_channels(&descriptor);
        let metadata = declarative_analog::owned_metadata(&descriptor, channels);
        Self {
            descriptor,
            metadata,
        }
    }
}

impl PeripheralKit for DeclarativePartGroupKit {
    fn metadata(&self) -> &KitMetadata {
        &self.metadata
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        ctx.bus
            .attach_part_group_with_packs(ctx.ext, &self.descriptor, ctx.part_packs)
    }
}

pub(crate) fn validate_descriptor(desc: &DeviceDescriptor) -> Result<()> {
    validate_descriptor_with_packs(desc, &[])
}

pub(crate) fn validate_descriptor_with_packs(
    desc: &DeviceDescriptor,
    packs: &[PartPack],
) -> Result<()> {
    resolve_parts(desc, packs, &desc.r#type).map(|_| ())
}

struct ResolvedPart<'a> {
    entry: &'a PartGroupEntry,
    public: &'a InputSpec,
    child: Cow<'a, DeviceDescriptor>,
    mount: Mount<'a>,
}

enum Mount<'a> {
    Analog(&'a str),
    Gpio(&'a str),
}

impl Mount<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Analog(key) | Self::Gpio(key) => key,
        }
    }
}

fn resolve_parts<'a>(
    desc: &'a DeviceDescriptor,
    packs: &'a [PartPack],
    id: &str,
) -> Result<Vec<ResolvedPart<'a>>> {
    ensure!(
        desc.behavior.primitive == "part_group",
        "part_group '{id}' requires behavior.primitive: part_group, got '{}'",
        desc.behavior.primitive
    );
    let entries = desc
        .behavior
        .parts
        .as_deref()
        .filter(|entries| !entries.is_empty())
        .with_context(|| format!("part_group '{id}' requires a non-empty behavior.parts list"))?;
    let inputs = desc
        .metadata
        .as_ref()
        .map_or(&[][..], |metadata| metadata.inputs.as_slice());
    let mut declared = HashMap::with_capacity(inputs.len());
    for input in inputs {
        ensure!(
            declared.insert(input.key.as_str(), Some(input)).is_none(),
            "part_group '{id}' declares input '{}' more than once in metadata.inputs",
            input.key
        );
    }

    let mut resolved = Vec::with_capacity(entries.len());
    for entry in entries {
        let context = || format!("part_group '{id}' part '{}'", entry.input);
        let public = declared
            .get_mut(entry.input.as_str())
            .context("input is not declared in metadata.inputs")
            .with_context(context)?
            .take()
            .context("input is used more than once in behavior.parts")
            .with_context(context)?;
        resolved.push(ResolvedPart::resolve(entry, public, packs).with_context(context)?);
    }
    if let Some(input) = inputs
        .iter()
        .find(|input| declared[input.key.as_str()].is_some())
    {
        bail!("part_group '{id}' declares input '{}' in metadata.inputs without an entry in behavior.parts", input.key);
    }
    Ok(resolved)
}

fn resolve_child<'a>(part: &str, packs: &'a [PartPack]) -> Result<Cow<'a, DeviceDescriptor>> {
    if let Some(child) = labwired_config::resolve_part_pack(packs, part) {
        crate::bus::part_pack::validate_shadowing(child)?;
        return Ok(Cow::Borrowed(child));
    }
    DeviceDescriptor::embedded(part)?
        .map(Cow::Owned)
        .with_context(|| format!("child '{part}' has no embedded or part-pack descriptor"))
}

fn child_input(entry: &PartGroupEntry) -> &str {
    entry.child_input.as_deref().unwrap_or(&entry.input)
}

impl SystemBus {
    pub(crate) fn attach_part_group(
        &mut self,
        ext: &ExternalDevice,
        desc: &DeviceDescriptor,
    ) -> Result<()> {
        self.attach_part_group_with_packs(ext, desc, &[])
    }

    fn attach_part_group_with_packs(
        &mut self,
        ext: &ExternalDevice,
        desc: &DeviceDescriptor,
        packs: &[PartPack],
    ) -> Result<()> {
        let parts = resolve_parts(desc, packs, &ext.id)?;
        let mut attached = false;
        for part in parts.iter() {
            if let Some(wiring) = ext.config.get(part.mount.key()) {
                part.attach(self, ext, wiring).with_context(|| {
                    format!("part_group '{}' part '{}'", ext.id, part.entry.input)
                })?;
                attached = true;
            }
        }
        if !attached {
            let keys = parts
                .iter()
                .map(|part| part.mount.key())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "part_group '{}': wire at least one of these config keys: {keys}",
                ext.id
            );
        }
        Ok(())
    }
}

impl<'a> ResolvedPart<'a> {
    fn resolve(
        entry: &'a PartGroupEntry,
        public: &'a InputSpec,
        packs: &'a [PartPack],
    ) -> Result<Self> {
        let child = resolve_child(&entry.part, packs)?;
        let child_key = child_input(entry);
        let mount = match child.behavior.primitive.as_str() {
            "analog_source" => Mount::Analog(entry.channel_key.as_deref()
                .context("an analog_source child requires channel_key")?),
            "gpio_device" => {
                ensure!(
                    child_key == entry.input,
                    "a gpio_device child_input must match input '{}'",
                    entry.input
                );
                Mount::Gpio(entry.pin_key.as_deref().context("a gpio_device child requires pin_key")?)
            }
            "part_group" => bail!("nested part_group child '{}' is unsupported", entry.part),
            other => bail!(
                "child '{}' uses unsupported primitive '{other}', expected analog_source or gpio_device",
                entry.part
            ),
        };
        if let Some(map) = &entry.map {
            ensure!(map.from[0] != map.from[1], "map.from endpoints must differ");
        }
        let declares_child_key = child
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.inputs.iter().any(|input| input.key == child_key));
        ensure!(
            declares_child_key,
            "child '{}' does not declare input '{child_key}' in metadata.inputs",
            entry.part
        );
        Ok(Self {
            entry,
            public,
            child,
            mount,
        })
    }

    fn attach(
        &self,
        bus: &mut SystemBus,
        ext: &ExternalDevice,
        wiring: &serde_yaml::Value,
    ) -> Result<()> {
        let entry = self.entry;
        match self.mount {
            Mount::Analog(key) => {
                let channel = wiring
                    .as_u64()
                    .and_then(|value| u8::try_from(value).ok())
                    .with_context(|| format!("config '{key}' must be an integer in 0..=255"))?;
                let parent = AttachCtx::new(bus, ext);
                let connection = entry
                    .connection_key
                    .as_deref()
                    .and_then(|key| parent.config_str(key))
                    .or(entry.connection.as_deref())
                    .unwrap_or(&ext.connection);
                let seed = parent
                    .config_f64(&entry.input)
                    .or(self.public.default)
                    .unwrap_or(0.0);
                let mut placement = ext.clone();
                placement.r#type.clone_from(&self.child.r#type);
                placement.connection = connection.to_owned();
                placement.config = entry
                    .config
                    .iter()
                    .filter_map(|(child_key, parent_key)| {
                        ext.config
                            .get(parent_key)
                            .map(|value| (child_key.clone(), value.clone()))
                    })
                    .collect();

                let mut ctx = AttachCtx::new(bus, &placement);
                let kit = DeclarativeAnalogKit::from_descriptor(self.child.as_ref().clone())?;
                let mut child = kit.build(channel)?;
                kit.configure_placement(&mut child, &ctx)?;
                let mut axis = GroupAxis {
                    public: declarative_analog::owned_channel(self.public),
                    child_input: child_input(entry).to_owned(),
                    map: entry.map,
                    child,
                };
                axis.set_input(&entry.input, seed)?;
                ctx.attach_analog_source(channel, Box::new(axis))
            }
            Mount::Gpio(key) => {
                let pin = wiring
                    .as_str()
                    .with_context(|| format!("config '{key}' must be a GPIO pad label"))?;
                let placement = ExternalDevice {
                    id: ext.id.clone(),
                    r#type: self.child.r#type.clone(),
                    connection: entry.connection.clone().unwrap_or_else(|| "gpio".into()),
                    channel: None,
                    route: Default::default(),
                    config: [("pin".into(), serde_yaml::Value::from(pin))].into(),
                };
                bus.attach_gpio_device(&placement, &self.child, Some(&[entry.input.as_str()]))
            }
        }
    }
}

struct GroupAxis {
    public: InputChannel,
    child_input: String,
    map: Option<AnalogMap>,
    child: DeclarativeAnalogDevice,
}

impl GroupAxis {
    fn translate(&self, value: f64) -> f64 {
        self.map.map_or(value, |AnalogMap { from, to }| {
            to[0] + (value - from[0]) / (from[1] - from[0]) * (to[1] - to[0])
        })
    }
}

impl SimInput for GroupAxis {
    fn input_channels(&self) -> &[InputChannel] {
        std::slice::from_ref(&self.public)
    }

    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        self.child
            .set_input(&self.child_input, self.translate(value))
    }

    fn component_id(&self) -> Option<&str> {
        self.child.component_id()
    }

    fn set_component_id(&mut self, id: String) {
        self.child.set_component_id(id);
    }
}

impl AnalogSource for GroupAxis {
    fn output_mv(&self) -> u16 {
        self.child.output_mv()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use labwired_config::{ChipDescriptor, SystemManifest, PART_PACK_SCHEMA};

    fn descriptor() -> DeviceDescriptor {
        DeviceDescriptor::from_yaml(
            "
type: test-group
schema: labwired.part/v1
metadata:
  inputs:
    - {key: travel, label: Travel, unit: mm, min: 2, max: 6, default: 3}
    - {key: pressed, label: Pressed, unit: bool, min: 0, max: 1}
behavior:
  primitive: part_group
  parts:
    - input: travel
      part: potentiometer
      channel_key: travel_adc
      child_input: position
      map: {from: [2, 6], to: [0, 100]}
      config: {supply_mv: rail_mv}
    - {input: pressed, part: pushbutton, pin_key: switch_pad}
",
        )
        .unwrap()
    }

    fn assert_invalid(edit: impl FnOnce(&mut DeviceDescriptor), expected: &str) {
        let mut desc = descriptor();
        edit(&mut desc);
        let error = validate_descriptor(&desc).unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }

    #[test]
    fn rejects_undeclared_input() {
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap()[0].input = "speed".into(),
            "part 'speed': input is not declared in metadata.inputs",
        );
    }

    #[test]
    fn rejects_input_declared_but_unused() {
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap().truncate(1),
            "declares input 'pressed' in metadata.inputs without an entry",
        );
    }

    #[test]
    fn rejects_nested_group() {
        let mut desc = descriptor();
        desc.behavior.parts.as_mut().unwrap()[0].part = desc.r#type.clone();
        let parts = [PartPack::Inline(Box::new(desc.clone()))];
        let error = validate_descriptor_with_packs(&desc, &parts).unwrap_err();
        assert!(format!("{error:#}").contains("nested part_group child 'test-group'"));
    }

    #[test]
    fn rejects_degenerate_map() {
        assert_invalid(
            |desc| {
                desc.behavior.parts.as_mut().unwrap()[0]
                    .map
                    .as_mut()
                    .unwrap()
                    .from = [1.0; 2]
            },
            "map.from endpoints must differ",
        );
    }

    #[test]
    fn rejects_unknown_child_or_primitive() {
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap()[0].part = "missing-part".into(),
            "child 'missing-part' has no embedded or part-pack descriptor",
        );
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap()[0].part = "tmp102".into(),
            "child 'tmp102' uses unsupported primitive 'i2c_device'",
        );
    }

    #[test]
    fn rejects_contact_rename() {
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap()[1].child_input = Some("touch".into()),
            "a gpio_device child_input must match input 'pressed'",
        );
    }

    #[test]
    fn translates_affinely_and_forwards_to_child() {
        let desc = descriptor();
        let part = &resolve_parts(&desc, &[], "test-group").unwrap()[0];
        let child = DeclarativeAnalogKit::from_descriptor(part.child.as_ref().clone())
            .unwrap()
            .build(0)
            .unwrap();
        let mut axis = GroupAxis {
            public: declarative_analog::owned_channel(part.public),
            child_input: child_input(part.entry).into(),
            map: part.entry.map,
            child,
        };
        for (value, translated, mv) in [(2.0, 0.0, 0), (3.0, 25.0, 825), (6.0, 100.0, 3300)] {
            assert_eq!(axis.translate(value), translated);
            axis.set_input("travel", value).unwrap();
            assert_eq!(axis.output_mv(), mv);
        }
        axis.map = None;
        assert_eq!(axis.translate(4.0), 4.0);
    }

    #[test]
    fn unwired_children_are_skipped_and_private_children_resolve() {
        let mut group = descriptor();
        let mut child = DeviceDescriptor::embedded("potentiometer")
            .unwrap()
            .unwrap();
        child.r#type = "test-divider".into();
        child.schema = Some(PART_PACK_SCHEMA.into());
        group.behavior.parts.as_mut().unwrap()[0].part = child.r#type.clone();
        let mut manifest = SystemManifest::from_yaml(
            "
name: part-group-test
chip: atmega328p
external_devices:
  - id: wired-group
    type: test-group
    connection: adc
    config: {travel_adc: 0, rail_mv: 5000}
",
        )
        .unwrap();
        manifest.parts = vec![
            PartPack::Inline(Box::new(group)),
            PartPack::Inline(Box::new(child)),
        ];
        let chip = ChipDescriptor::from_file(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../configs/chips/atmega328p.yaml"),
        )
        .unwrap();

        let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
        let inputs = bus.list_inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].0, "wired-group");
        assert_eq!(inputs[0].1.key, "travel");
        assert_eq!(bus.analog_inputs[0].source.output_mv(), 1250);

        manifest.external_devices[0].config.clear();
        let Err(error) = SystemBus::from_config(&chip, &manifest) else {
            panic!("a group with no wired children must fail to attach");
        };
        assert!(format!("{error:#}").contains("part_group 'wired-group': wire at least one of these config keys: travel_adc, switch_pad"));
    }
}
