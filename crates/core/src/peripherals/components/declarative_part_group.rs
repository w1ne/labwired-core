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
    Analog { key: &'a str, child_range: [f64; 2] },
    Gpio(&'a str),
}

impl Mount<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Analog { key, .. } | Self::Gpio(key) => key,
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
    let explicit_input_defaults = desc
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.explicit_input_defaults);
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
        resolved.push(
            ResolvedPart::resolve(entry, public, explicit_input_defaults, packs)
                .with_context(context)?,
        );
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
    // A group's children are pinned to the embedded catalog just as the old
    // joystick kit pinned its children. Packs only supply types it doesn't ship.
    if let Some(child) = DeviceDescriptor::embedded(part)? {
        return Ok(Cow::Owned(child));
    }
    if let Some(child) = labwired_config::resolve_part_pack(packs, part) {
        crate::bus::part_pack::validate_shadowing(child)?;
        return Ok(Cow::Borrowed(child));
    }
    bail!("child '{part}' has no embedded or part-pack descriptor")
}

fn child_input(entry: &PartGroupEntry) -> &str {
    entry.child_input.as_deref().unwrap_or(&entry.input)
}

fn translate_axis(map: Option<AnalogMap>, value: f64) -> f64 {
    map.map_or(value, |AnalogMap { from, to }| {
        to[0] + (value - from[0]) / (from[1] - from[0]) * (to[1] - to[0])
    })
}

fn validate_axis_range(
    map: Option<AnalogMap>,
    public: &InputSpec,
    child_type: &str,
    input: &InputSpec,
) -> Result<()> {
    let range = if map.is_some() {
        "map sends the public range"
    } else {
        "public range"
    };
    let tolerance = |bound: f64| 1e-15 * bound.abs().max(1.0);
    let accepted = (input.min - tolerance(input.min))..=(input.max + tolerance(input.max));
    let [mapped_min, mapped_max] = [public.min, public.max].map(|value| translate_axis(map, value));
    ensure!(
        input.min <= input.max
            && [mapped_min, mapped_max]
                .into_iter()
                .all(|mapped| mapped.is_finite() && accepted.contains(&mapped)),
        "{range} [{}, {}] outside child '{child_type}' input '{}' range [{}, {}]",
        public.min,
        public.max,
        input.key,
        input.min,
        input.max
    );
    // A span of one ulp is not a range: clamping at the child's bounds would
    // deliver a single value for every public stimulus. Require the mapped span
    // to be a meaningful fraction of the child's own range (1e-9 of it), which
    // still accepts ordinary curves and the float noise at a range bound.
    let child_span = input.max - input.min;
    let minimum_span = 1e-9 * child_span.max(f64::MIN_POSITIVE);
    ensure!(
        public.max <= public.min || mapped_max - mapped_min >= minimum_span,
        "map must send the public range [{}, {}] to an increasing range of at least {minimum_span}, \
         got [{mapped_min}, {mapped_max}] for child '{child_type}' input '{}'",
        public.min,
        public.max,
        input.key
    );
    Ok(())
}

fn validate_contact_input(
    public: &InputSpec,
    explicit_group_defaults: bool,
    child_type: &str,
    input: &InputSpec,
    explicit_child_defaults: bool,
) -> Result<()> {
    macro_rules! require_match {
        ($field:ident) => {
            ensure!(
                public.$field == input.$field,
                "public input '{}' {} '{}' differs from contact child '{child_type}' '{}'",
                public.key,
                stringify!($field),
                public.$field,
                input.$field
            );
        };
    }

    require_match!(label);
    require_match!(unit);
    require_match!(min);
    require_match!(max);
    let advertised_default =
        |input: &InputSpec, explicit: bool| input.default.or((!explicit).then_some(0.0));
    let group_default = advertised_default(public, explicit_group_defaults);
    let child_default = advertised_default(input, explicit_child_defaults);
    // Legacy group metadata can advertise the implicit zero for a contact.
    // Runtime discovery still uses the child's own default policy.
    let legacy_zero =
        !explicit_group_defaults && group_default == Some(0.0) && child_default.is_none();
    ensure!(
        group_default == child_default || legacy_zero,
        "public input '{}' default {group_default:?} differs from contact child '{child_type}' {child_default:?}",
        public.key
    );
    Ok(())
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
            if let Some(wiring) = ext.config.get(part.mount.key()).filter(|w| !w.is_null()) {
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
        explicit_group_defaults: bool,
        packs: &'a [PartPack],
    ) -> Result<Self> {
        let child = resolve_child(&entry.part, packs)?;
        let child_key = child_input(entry);
        let input_spec = || {
            child
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.inputs.iter().find(|input| input.key == child_key))
                .with_context(|| {
                    format!(
                        "child '{}' does not declare input '{child_key}' in metadata.inputs",
                        entry.part
                    )
                })
        };
        if let Some(map) = entry.map {
            for (name, [start, end]) in [("from", map.from), ("to", map.to)] {
                ensure!(
                    start.is_finite() && end.is_finite(),
                    "map.{name} endpoints must be finite"
                );
                let span = end - start;
                ensure!(
                    span.is_finite(),
                    "map.{name} span must be finite (end minus start), got {span}"
                );
                ensure!(span != 0.0, "map.{name} endpoints must differ");
            }
        }
        let mount = match child.behavior.primitive.as_str() {
            "analog_source" => {
                let key = entry.channel_key.as_deref()
                    .context("an analog_source child requires channel_key")?;
                let input = input_spec()?;
                validate_axis_range(entry.map, public, &entry.part, input)?;
                Mount::Analog { key, child_range: [input.min, input.max] }
            }
            "gpio_device" => {
                let key = entry.pin_key.as_deref().context("a gpio_device child requires pin_key")?;
                let public_key = &public.key;
                ensure!(
                    child_key == public_key,
                    "public input '{public_key}' key '{public_key}' differs from contact child '{}' '{child_key}' (a gpio_device child_input must match input '{public_key}')",
                    entry.part
                );
                let behavior = &child.behavior;
                let bindings = || behavior.outputs.iter().map(|role| {
                    (role, behavior.output_pins.get(role).unwrap_or(role))
                });
                ensure!(
                    bindings().any(|(_, key)| key == "pin"),
                    "contact child '{}' must bind its pad from the 'pin' config key (output role bindings: {:?})",
                    entry.part,
                    bindings().collect::<Vec<_>>()
                );
                validate_contact_input(
                    public,
                    explicit_group_defaults,
                    &entry.part,
                    input_spec()?,
                    child.metadata.as_ref().is_some_and(|metadata| metadata.explicit_input_defaults),
                )?;
                crate::bus::declarative_device::validate_descriptor(&child)?;
                Mount::Gpio(key)
            }
            "part_group" => bail!("nested part_group child '{}' is unsupported", entry.part),
            other => bail!(
                "child '{}' uses unsupported primitive '{other}', expected analog_source or gpio_device",
                entry.part
            ),
        };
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
            Mount::Analog { key, child_range } => {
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
                    child_range,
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
    child_range: [f64; 2],
    child: DeclarativeAnalogDevice,
}

impl GroupAxis {
    fn translate(&self, value: f64) -> f64 {
        translate_axis(self.map, value)
    }
}

impl SimInput for GroupAxis {
    fn input_channels(&self) -> &[InputChannel] {
        std::slice::from_ref(&self.public)
    }

    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        // Preflight allows rounding at either endpoint, while the child checks
        // its range exactly.
        let [min, max] = self.child_range;
        let translated = self.translate(value).clamp(min, max);
        self.child.set_input(&self.child_input, translated)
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
    use labwired_config::{ChipDescriptor, Event, SystemManifest, PART_PACK_SCHEMA};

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

    fn chip() -> ChipDescriptor {
        ChipDescriptor::from_file(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../configs/chips/atmega328p.yaml"),
        )
        .unwrap()
    }

    fn manifest(device_type: &str, config: &str) -> SystemManifest {
        SystemManifest::from_yaml(&format!(
            "
name: part-group-test
chip: atmega328p
external_devices:
  - id: wired-group
    type: {device_type}
    connection: adc
    config: {config}
"
        ))
        .unwrap()
    }

    fn private_contact(group: &mut DeviceDescriptor) -> DeviceDescriptor {
        let mut child = DeviceDescriptor::embedded("pushbutton").unwrap().unwrap();
        child.r#type = "test-contact".into();
        child.schema = Some(PART_PACK_SCHEMA.into());
        group.behavior.parts.as_mut().unwrap()[1].part = child.r#type.clone();
        child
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
    fn rejects_invalid_map_spans_and_endpoints() {
        for (from, to, expected) in [
            ([1.0; 2], [0.0, 100.0], "map.from endpoints must differ"),
            ([2.0, 6.0], [1.0; 2], "map.to endpoints must differ"),
            (
                [f64::INFINITY, 6.0],
                [0.0, 100.0],
                "map.from endpoints must be finite",
            ),
            (
                [2.0, 6.0],
                [0.0, f64::NAN],
                "map.to endpoints must be finite",
            ),
            (
                [-1e308, 1e308],
                [0.0, 100.0],
                "map.from span must be finite",
            ),
            ([2.0, 6.0], [-1e308, 1e308], "map.to span must be finite"),
        ] {
            assert_invalid(
                |desc| desc.behavior.parts.as_mut().unwrap()[0].map = Some(AnalogMap { from, to }),
                expected,
            );
        }
    }

    #[test]
    fn rejects_clipping_on_a_small_range() {
        let mut group = descriptor();
        let travel = &mut group.metadata.as_mut().unwrap().inputs[0];
        travel.min = 0.0;
        travel.max = 1e-10;
        travel.default = Some(0.0);
        let mut child = DeviceDescriptor::embedded("potentiometer")
            .unwrap()
            .unwrap();
        child.r#type = "test-divider".into();
        child.schema = Some(PART_PACK_SCHEMA.into());
        child.metadata.as_mut().unwrap().inputs[0].max = 1e-12;
        let entry = &mut group.behavior.parts.as_mut().unwrap()[0];
        entry.part = child.r#type.clone();
        entry.map = None;

        let packs = [PartPack::Inline(Box::new(child))];
        let error = validate_descriptor_with_packs(&group, &packs).unwrap_err();
        assert!(format!("{error:#}").contains(
            "public range [0, 0.0000000001] outside child 'test-divider' input 'position' range [0, 0.000000000001]"
        ), "{error:#}");
    }

    #[test]
    fn rejects_maps_that_collapse_or_reverse_the_axis() {
        for map in [
            AnalogMap {
                from: [0.0, 1e308],
                to: [50.0, 100.0],
            },
            AnalogMap {
                from: [2.0, 6.0],
                to: [100.0, 0.0],
            },
            // One ulp of span is not a range: clamping would deliver 100 for
            // every public stimulus, so it must be refused like a collapse.
            AnalogMap {
                from: [2.0, 6.0],
                to: [100.0, 100.00000000000001],
            },
        ] {
            assert_invalid(
                |desc| desc.behavior.parts.as_mut().unwrap()[0].map = Some(map),
                "map must send the public range [2, 6] to an increasing range",
            );
        }
    }

    #[test]
    fn rejects_public_range_outside_analog_child_range() {
        assert_invalid(
            |desc| desc.behavior.parts.as_mut().unwrap()[0].map.as_mut().unwrap().to = [0.0, 200.0],
            "part 'travel': map sends the public range [2, 6] outside child 'potentiometer' input 'position' range [0, 100]",
        );
        assert_invalid(
            |desc| {
                desc.behavior.parts.as_mut().unwrap()[0].map = None;
                desc.metadata.as_mut().unwrap().inputs[0].min = -1.0;
            },
            "part 'travel': public range [-1, 6] outside child 'potentiometer' input 'position' range [0, 100]",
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
    fn rejects_contact_without_pin_binding() {
        let mut group = descriptor();
        let mut child = private_contact(&mut group);
        child
            .behavior
            .output_pins
            .insert("SIG".into(), "signal".into());
        child
            .behavior
            .pin_config_defaults
            .insert("signal".into(), "PD3".into());
        crate::bus::declarative_device::validate_descriptor(&child).unwrap();
        let packs = [PartPack::Inline(Box::new(child))];
        let error = validate_descriptor_with_packs(&group, &packs).unwrap_err();
        assert!(format!("{error:#}").contains(
            "part 'pressed': contact child 'test-contact' must bind its pad from the 'pin' config key (output role bindings: [(\"SIG\", \"signal\")])"
        ), "{error:#}");
    }

    #[test]
    fn contact_with_implicit_pin_binding_drives_the_configured_pad() {
        let mut group = descriptor();
        let child = DeviceDescriptor::from_yaml(
            "
type: test-contact
schema: labwired.part/v1
metadata:
  inputs:
    - {key: pressed, label: Pressed, unit: bool, min: 0, max: 1}
behavior:
  primitive: gpio_device
  outputs: [pin]
  rules:
    - {on: {input: pressed}, do: [{pin: pin, level: 'input(pressed)'}]}
",
        )
        .unwrap();
        group.behavior.parts.as_mut().unwrap()[1].part = child.r#type.clone();
        let mut manifest = manifest("test-group", "{switch_pad: PD2}");
        manifest.parts = vec![
            PartPack::Inline(Box::new(group)),
            PartPack::Inline(Box::new(child)),
        ];
        let mut bus = SystemBus::from_config(&chip(), &manifest).unwrap();
        let portd = bus.find_peripheral_index_by_name("portd").unwrap();
        for (pressed, level) in [(1.0, true), (0.0, false)] {
            bus.set_input(Some("wired-group"), "pressed", pressed)
                .unwrap();
            assert_eq!(bus.peripherals[portd].dev.read_gpio_input(2), Some(level));
        }
    }

    #[test]
    fn rejects_contact_input_spec_mismatch() {
        assert_invalid(
            |desc| desc.metadata.as_mut().unwrap().inputs[1].max = 0.5,
            "part 'pressed': public input 'pressed' max '0.5' differs from contact child 'pushbutton' '1'",
        );
        assert_invalid(
            |desc| desc.metadata.as_mut().unwrap().inputs[1].default = Some(1.0),
            "part 'pressed': public input 'pressed' default Some(1.0) differs from contact child 'pushbutton' None",
        );
    }

    #[test]
    fn contact_discovery_preserves_explicit_input_defaults() {
        let mut group = descriptor();
        group.metadata.as_mut().unwrap().explicit_input_defaults = true;
        let mut child = private_contact(&mut group);
        child.metadata.as_mut().unwrap().explicit_input_defaults = true;
        let mut manifest = manifest("test-group", "{switch_pad: PD2}");
        manifest.parts = vec![
            PartPack::Inline(Box::new(group.clone())),
            PartPack::Inline(Box::new(child.clone())),
        ];
        let mut bus = SystemBus::from_config(&chip(), &manifest).unwrap();
        let inputs = bus.list_inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].0, "wired-group");
        assert_eq!(inputs[0].1.key, "pressed");
        assert_eq!(inputs[0].1.default, None);

        child.metadata.as_mut().unwrap().explicit_input_defaults = false;
        let packs = [PartPack::Inline(Box::new(child))];
        let error = validate_descriptor_with_packs(&group, &packs).unwrap_err();
        assert!(format!("{error:#}").contains(
            "public input 'pressed' default None differs from contact child 'test-contact' Some(0.0)"
        ), "{error:#}");
    }

    #[test]
    fn validates_contact_rules_in_preflight_and_programmatic_attachment() {
        let mut group = descriptor();
        let mut child = private_contact(&mut group);
        child.behavior.rules[1].on = Event::Input {
            key: "missing".into(),
        };
        let packs = vec![
            PartPack::Inline(Box::new(group.clone())),
            PartPack::Inline(Box::new(child)),
        ];
        let error = validate_descriptor_with_packs(&group, &packs).unwrap_err();
        let reason = "part 'pressed': part 'test-contact' names something it does not declare: rules[1] (on.input): no input channel named 'missing'";
        assert!(format!("{error:#}").contains(reason), "{error:#}");

        let mut manifest = manifest("test-group", "{switch_pad: PD2}");
        let empty_manifest =
            SystemManifest::from_yaml("name: part-group-test\nchip: atmega328p\n").unwrap();
        let mut bus = SystemBus::from_config(&chip(), &empty_manifest).unwrap();
        manifest.parts = packs;
        let error = bus.attach_manifest_external_devices(&manifest).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!("part_group 'wired-group' {reason}")
        );
    }

    #[test]
    fn embedded_children_win_over_pack_overrides() {
        let mut manifest = manifest("joystick", "{x_channel: 0, sw_pin: PD2}");
        let mut child = DeviceDescriptor::embedded("potentiometer")
            .unwrap()
            .unwrap();
        child.schema = Some(PART_PACK_SCHEMA.into());
        child.overrides = Some(child.r#type.clone());
        child.metadata.as_mut().unwrap().inputs[0].key = "other_position".into();
        child.behavior.analog.as_mut().unwrap().curve = vec![(0.0, 0.0), (100.0, 1000.0)];
        manifest.parts.push(PartPack::Inline(Box::new(child)));

        let chip = chip();
        let bus = SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.analog_inputs[0].source.output_mv(), 1650);

        manifest.external_devices[0].config.remove("x_channel");
        let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
        let inputs = bus.list_inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].0, "wired-group");
        assert_eq!(inputs[0].1.key, "pressed");
        assert_eq!(inputs[0].1.default, None);
    }

    #[test]
    fn null_wiring_is_skipped_but_wrong_types_are_rejected() {
        let mut manifest = manifest("joystick", "{x_channel: 0, y_channel: null, sw_pin: null}");
        let chip = chip();
        let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
        let inputs = bus.list_inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].1.key, "x");

        manifest.external_devices[0]
            .config
            .insert("sw_pin".into(), serde_yaml::Value::from(2));
        let Err(error) = SystemBus::from_config(&chip, &manifest) else {
            panic!("a non-null wiring value of the wrong type must fail to attach");
        };
        assert!(
            format!("{error:#}").contains("config 'sw_pin' must be a GPIO pad label"),
            "{error:#}"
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
        let Mount::Analog { child_range, .. } = part.mount else {
            panic!("travel must resolve to an analog child");
        };
        let mut axis = GroupAxis {
            public: declarative_analog::owned_channel(part.public),
            child_input: child_input(part.entry).into(),
            map: part.entry.map,
            child_range,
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
    fn accepts_float_rounding_at_child_range_bound() {
        let mut group = descriptor();
        let travel = &mut group.metadata.as_mut().unwrap().inputs[0];
        travel.min = 0.0;
        travel.max = 1.0;
        travel.default = Some(0.0);
        let map = AnalogMap {
            from: [0.0, 91.0],
            to: [0.0, 9100.0],
        };
        assert!(translate_axis(Some(map), travel.max) > 100.0);
        group.behavior.parts.as_mut().unwrap()[0].map = Some(map);
        let mut manifest = manifest("test-group", "{travel_adc: 0}");
        manifest.parts.push(PartPack::Inline(Box::new(group)));
        let mut bus = SystemBus::from_config(&chip(), &manifest).unwrap();
        bus.set_input(Some("wired-group"), "travel", 1.0).unwrap();
        assert_eq!(bus.analog_inputs[0].source.output_mv(), 3300);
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
        let mut manifest = manifest("test-group", "{travel_adc: 0, rail_mv: 5000}");
        manifest.parts = vec![
            PartPack::Inline(Box::new(group)),
            PartPack::Inline(Box::new(child)),
        ];
        let chip = chip();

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
