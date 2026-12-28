// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Attach path for **manifest-carried part packs** — parts that are not built
//! into this engine.
//!
//! A system manifest may carry `parts:`, each a `labwired.part/v1` document (see
//! `docs/part-packs.md`). An `external_devices` entry whose `type:` names one is
//! modelled from that pack, so a private, vendor, or customer catalog connects
//! with no code in this repository and nothing published.
//!
//! The pack body is the same schema as the in-tree `configs/devices/*.yaml`
//! descriptors, which is the point: built-in parts and private parts are the
//! same kind of object, interpreted by the same primitives, so the private path
//! is the one we exercise every day rather than a side door that rots.
//!
//! What is NOT here is any new modelling. A pack names one of the irreducible
//! primitives (`i2c_device`, `spi_device`, `analog_source`, `analog_resistance`,
//! `gpio_device`, `onewire_device`, `logic_gate`, `led_matrix`, `segment_display`,
//! `analog_mux`, `led_strip`, `part_group`, ...) and this module routes it to the same
//! construction the built-in parts use. A part with a genuinely new wire protocol needs a new primitive,
//! which is a change to this crate — that boundary is real and worth being
//! straight about.
//!
//! ## Which door each primitive uses
//!
//! Built-in parts reach the bus by two different routes, and packs follow the
//! same ones rather than inventing a third:
//!
//! - **I²C** — [`i2c_device`] is called from `build_i2c_tree`, the single place
//!   every controller family (generic, ESP32-C3, the Xtensa glue, nRF52/nRF54L
//!   TWIM) turns a `type:` into a model. One hook there means a private sensor
//!   works on every MCU, not just the one we happened to try it on.
//! - **SPI** — SPI devices only ever attach through the `PeripheralKit`
//!   registry, so [`kit_for`] builds an owned kit and `from_config`
//!   attaches it exactly as it attaches a built-in.
//! - **Analog source** — a source owns both its ADC connection and simulator
//!   input channel, so it also attaches through its `PeripheralKit`.
//! - **GPIO / pin-timing** (including `onewire_device`, `logic_gate`,
//!   `led_matrix`, `segment_display` and `analog_mux`) — no factory at all; `from_config` hands the
//!   descriptor to `attach_declarative_device`, the same call the embedded
//!   `configs/devices/*.yaml` descriptors take.

use anyhow::{Context, Result};
use labwired_config::{DeviceDescriptor, PartPack, SystemManifest};

use crate::peripherals::components::declarative_analog::DeclarativeAnalogKit;
use crate::peripherals::components::declarative_part_group::{self, DeclarativePartGroupKit};
use crate::peripherals::components::declarative_pwm_servo::DeclarativePwmServoKit;
use crate::peripherals::components::{DeclarativeI2cKit, DeclarativeSpiKit};
use crate::peripherals::kit::PeripheralKit;
use crate::sim_input::SimInput;

/// Built-in `type:` strings a pack would shadow. Both built-in registries are
/// consulted, because "already built in" must mean the same thing to a pack
/// author regardless of which of our two internal paths happens to own the part.
pub(crate) fn builtin_owns(device_type: &str) -> bool {
    crate::peripherals::kit::registry::lookup(device_type).is_some()
        || labwired_config::embedded_device_yaml(device_type).is_some()
}

/// Reject an implicit replacement of an engine-owned device type.
///
/// This belongs to manifest preflight as well as lookup: a manifest carries a
/// complete portable catalog, so an unused collision is already invalid rather
/// than a deferred surprise when a later canvas places that part.
pub(crate) fn validate_shadowing(pack: &DeviceDescriptor) -> Result<()> {
    if builtin_owns(&pack.r#type) && pack.overrides.as_deref() != Some(pack.r#type.as_str()) {
        anyhow::bail!(
            "part pack '{}' ({}) shadows a built-in part. \
             Set `overrides: {}` to replace it deliberately, or rename the pack. \
             Which model ran is not something a bug report should have to guess at.",
            pack.r#type,
            pack.source
                .as_deref()
                .map(|s| format!("source: {s}"))
                .unwrap_or_else(|| "no declared source".to_string()),
            pack.r#type,
        );
    }
    Ok(())
}

/// Resolve `device_type` against the manifest's `parts:`, enforcing the
/// shadowing rule.
///
/// Returns `Ok(None)` when this system carries no such pack — the caller then
/// falls through to the built-in registries, which is the ordinary case.
pub(crate) fn lookup<'m>(
    manifest: &'m SystemManifest,
    device_type: &str,
) -> Result<Option<&'m DeviceDescriptor>> {
    let Some(pack) = manifest.resolve_part(device_type) else {
        return Ok(None);
    };
    validate_shadowing(pack)?;
    Ok(Some(pack))
}

/// Validate every part pack a manifest carries before any simulator path
/// starts attaching devices.
///
/// `SystemManifest::validate_parts` owns the portable envelope (schema,
/// duplicate names, and path entries). This adds the engine-owned semantic
/// check for each supported primitive, including packs that are not referenced
/// by the current canvas. A saved manifest is a complete portable catalog: a
/// malformed leaf must not wait for a later diagram to happen to use it.
pub(crate) fn validate_manifest(manifest: &SystemManifest) -> Result<()> {
    manifest.validate_parts()?;
    for entry in &manifest.parts {
        let pack = entry.descriptor().ok_or_else(|| {
            anyhow::anyhow!(
                "part pack path entry reached runtime validation after manifest validation"
            )
        })?;
        validate_shadowing(pack)?;
        validate_runtime_descriptor_with_packs(pack, &manifest.parts)?;
    }
    Ok(())
}

/// Validate one pack against the primitive that will eventually interpret it,
/// without constructing a runtime kit.
#[cfg(test)]
pub(crate) fn validate_runtime_descriptor(pack: &DeviceDescriptor) -> Result<()> {
    validate_runtime_descriptor_with_packs(pack, &[])
}

fn validate_runtime_descriptor_with_packs(
    pack: &DeviceDescriptor,
    parts: &[PartPack],
) -> Result<()> {
    let result = match pack.behavior.primitive.as_str() {
        "i2c_device" => crate::peripherals::components::declarative_i2c::validate_descriptor(pack),
        "spi_device" => crate::peripherals::components::declarative_spi::validate_descriptor(pack),
        "analog_source" => {
            crate::peripherals::components::declarative_analog::validate_descriptor(pack)
        }
        "part_group" => declarative_part_group::validate_descriptor_with_packs(pack, parts),
        "stepper" => crate::peripherals::components::declarative_stepper::DeclarativeStepperKit::from_descriptor(pack.clone()).map(|_| ()),
        "pwm_servo" => DeclarativePwmServoKit::from_descriptor(pack.clone()).map(|_| ()),
        "analog_resistance" => {
            crate::peripherals::components::declarative_resistance::validate_descriptor(pack)
        }
        "display" => crate::peripherals::components::declarative_display::validate_descriptor(pack),
        "h_bridge" => {
            crate::peripherals::components::declarative_h_bridge::validate_descriptor(pack)
        }
        "gpio_device" | "onewire_device" | "logic_gate" | "led_matrix" | "segment_display"
        | "analog_mux" => super::declarative_device::validate_descriptor(pack),
        "led_strip" => {
            crate::peripherals::components::declarative_led_strip::validate_descriptor(pack)
        }
        "uart_device" => {
            crate::peripherals::components::declarative_uart::validate_descriptor(pack)
        }
        "uart_transceiver" => {
            crate::peripherals::components::declarative_transceiver::validate_descriptor(pack)
        }
        "i2s_device" => {
            crate::peripherals::components::declarative_i2s::validate_descriptor(pack).map(|_| ())
        }
        primitive => anyhow::bail!(
            "part pack '{}' names unsupported primitive '{}'. Supported primitives are \
             i2c_device, i2s_device, spi_device, analog_source, analog_resistance, display, \
             gpio_device, onewire_device, logic_gate, led_matrix, segment_display, analog_mux, \
             led_strip, uart_device, uart_transceiver, part_group, stepper, h_bridge, pwm_servo",
            pack.r#type,
            primitive
        ),
    };
    result.with_context(|| {
        format!(
            "part pack '{}' is not a valid {}",
            pack.r#type, pack.behavior.primitive
        )
    })
}

/// Build an owned `PeripheralKit` for bus-resident (I²C / SPI / analog)
/// primitives. Returns `Ok(None)` for a primitive that is not bus-resident —
/// the GPIO / pin-timing family, which attaches through
/// [`super::declarative_device`] instead.
pub(crate) fn kit_for(pack: &DeviceDescriptor) -> Result<Option<Box<dyn PeripheralKit>>> {
    let transport = match pack.behavior.primitive.as_str() {
        "i2c_device" => Transport::I2c,
        "i2s_device" => {
            return Ok(Some(Box::new(
                crate::peripherals::components::declarative_i2s::DeclarativeI2sKit::from_descriptor(
                    pack.clone(),
                )?,
            )))
        }
        "spi_device" => Transport::Spi,
        "analog_source" => Transport::Analog,
        "part_group" => {
            return Ok(Some(Box::new(DeclarativePartGroupKit::from_descriptor(
                pack.clone(),
            ))))
        }
        "stepper" => return Ok(Some(Box::new(crate::peripherals::components::declarative_stepper::DeclarativeStepperKit::from_descriptor(pack.clone())?))),
        "pwm_servo" => {
            return Ok(Some(Box::new(DeclarativePwmServoKit::from_descriptor(
                pack.clone(),
            )?)))
        }
        "analog_resistance" => Transport::AnalogResistance,
        // A display is bus-resident too, but which bus it hangs off is decided
        // by its FRAMING (a D/C pad means SPI, a control byte means I²C), not by
        // the primitive name — so the one kit covers both.
        "display" => Transport::Display,
        // A byte-stream peer is not a bus resident either, but it already has
        // a kit that attaches it to the hosting UART, so a pack and a shipped
        // descriptor take the same route.
        "uart_device" => Transport::Uart,
        // A transceiver gates the hosting UART from two pads; it attaches to
        // the UART the same way a stream peer does.
        "uart_transceiver" => Transport::Transceiver,
        // A strip owns its wire (SPI frames or an NRZ data pad) and already
        // ships as a kit, so a pack takes the built-in strip's route.
        "led_strip" => {
            return Ok(Some(Box::new(
                crate::peripherals::components::DeclarativeLedStripKit::from_yaml(
                    &serde_yaml::to_string(pack).with_context(|| {
                        format!("part pack '{}' could not be canonicalised", pack.r#type)
                    })?,
                )
                .with_context(|| format!("part pack '{}' is not a valid led_strip", pack.r#type))?,
            )))
        }
        _ => return Ok(None),
    };

    let key = serde_yaml::to_string(pack)
        .with_context(|| format!("part pack '{}' could not be canonicalised", pack.r#type))?;

    let kit: Box<dyn PeripheralKit> =
        match transport {
            Transport::I2c => Box::new(DeclarativeI2cKit::from_yaml(&key).with_context(|| {
                format!("part pack '{}' is not a valid i2c_device", pack.r#type)
            })?),
            Transport::Spi => Box::new(DeclarativeSpiKit::from_yaml(&key).with_context(|| {
                format!("part pack '{}' is not a valid spi_device", pack.r#type)
            })?),
            Transport::Analog => {
                Box::new(DeclarativeAnalogKit::from_yaml(&key).with_context(|| {
                    format!("part pack '{}' is not a valid analog_source", pack.r#type)
                })?)
            }
            Transport::AnalogResistance => Box::new(crate::peripherals::components::declarative_resistance::DeclarativeResistanceKit::from_yaml(&key)?),
            Transport::Uart => Box::new(
                crate::peripherals::components::declarative_uart::DeclarativeUartKit::from_yaml(
                    &key,
                )
                .with_context(|| {
                    format!("part pack '{}' is not a valid uart_device", pack.r#type)
                })?,
            ),
            Transport::Transceiver => Box::new(
                crate::peripherals::components::declarative_transceiver::DeclarativeTransceiverKit::from_yaml(&key)
                    .with_context(|| {
                        format!("part pack '{}' is not a valid uart_transceiver", pack.r#type)
                    })?,
            ),
            Transport::Display => Box::new(
                crate::peripherals::components::DeclarativeDisplayKit::from_yaml(&key)
                    .with_context(|| {
                        format!("part pack '{}' is not a valid display", pack.r#type)
                    })?,
            ),
        };
    Ok(Some(kit))
}

enum Transport {
    I2c,
    Spi,
    Analog,
    AnalogResistance,
    Display,
    Uart,
    Transceiver,
}

/// Build the I²C model for `ext` from a manifest-carried pack, if one claims
/// its `type:`.
///
/// This is called from [`build_i2c_tree`](crate::peripherals::components::build_i2c_tree)
/// — the one place every I²C attach path (generic `from_config`, ESP32-C3, the
/// Xtensa glue, nRF52/nRF54L TWIM) turns a `type:` into a model. Resolving here
/// rather than in each caller is what makes "my private sensor works" mean the
/// same thing on every MCU instead of on whichever one we happened to test.
pub(crate) fn i2c_device(
    manifest: &SystemManifest,
    ext: &labwired_config::ExternalDevice,
) -> Result<Option<Box<dyn crate::peripherals::i2c::I2cDevice>>> {
    let Some(pack) = lookup(manifest, &ext.r#type)? else {
        return Ok(None);
    };
    if pack.behavior.primitive != "i2c_device" {
        return Ok(None);
    }
    let yaml = serde_yaml::to_string(pack)
        .with_context(|| format!("part pack '{}' could not be canonicalised", pack.r#type))?;
    // 0 tells GenericI2cDevice to use the pack's `default_address`.
    let address = ext
        .config
        .get("i2c_address")
        .and_then(|v| v.as_u64())
        .map(|a| a as u8)
        .unwrap_or(0);
    let mut device = crate::peripherals::components::GenericI2cDevice::from_yaml(&yaml, address)
        .with_context(|| {
            format!(
                "part pack '{}' ({}) is not a valid i2c_device",
                pack.r#type,
                pack.source.as_deref().unwrap_or("no declared source")
            )
        })?;
    // A mux child and a directly attached pack must start from the same
    // placement inputs, not the descriptor defaults on just one path.
    device.seed_from_config(|key| ext.config.get(key).and_then(|value| value.as_f64()));
    // Same identity stamping the built-in factory does, so a pack's stimulus
    // channels are addressable by the id the manifest author wrote.
    device.set_component_id(ext.id.clone());
    Ok(Some(Box::new(device)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::trait_def::Bus;

    fn pack(body: &str) -> DeviceDescriptor {
        DeviceDescriptor::from_yaml(&format!("schema: labwired.part/v1\n{body}")).unwrap()
    }

    const AND_GATE: &str = r#"type: "acme:and2"
behavior:
  primitive: logic_gate
  logic:
    inputs: [A, B]
    outputs: [Y]
    table: { Y: "A & B" }
    tprop_ns: 8
"#;

    /// One valid and one malformed pack per GPIO-family primitive that the
    /// pack path now admits, plus the error each malformed pack must name.
    fn cases() -> [(&'static str, String, String, &'static str); 5] {
        [
            (
                "logic_gate",
                AND_GATE.to_string(),
                AND_GATE.replace("A & B", "A & C"),
                "C",
            ),
            (
                "led_matrix",
                "type: \"acme:matrix\"\nbehavior:\n  primitive: led_matrix\n  params:\n    persistence_us: { key: persistence_us, default: 20000 }\n".into(),
                "type: \"acme:matrix\"\nbehavior:\n  primitive: led_matrix\n".into(),
                "persistence_us",
            ),
            (
                "segment_display",
                "type: \"acme:seg\"\nbehavior:\n  primitive: segment_display\n  params:\n    persistence_us: { key: persistence_us, default: 20000 }\n    threshold_pct: { key: threshold_pct, default: 50 }\n    min_duty_pct: { key: min_duty_pct, default: 1 }\n".into(),
                "type: \"acme:seg\"\nbehavior:\n  primitive: segment_display\n".into(),
                "persistence_us",
            ),
            (
                "analog_mux",
                "type: \"acme:mux\"\nbehavior:\n  primitive: analog_mux\n  analog_mux: { select: [S0, S1], channels: 4 }\n".into(),
                "type: \"acme:mux\"\nbehavior:\n  primitive: analog_mux\n  analog_mux: { select: [S0], channels: 4 }\n".into(),
                "4",
            ),
            (
                "led_strip",
                "type: \"acme:strip\"\nbehavior:\n  primitive: led_strip\n  led_strip: { wire: nrz_gpio, artifact_format: ws2812_grb, artifact_meta: [pixels_decoded, lit_pixels, data_pin], default_pixels: 3, timing: { high_threshold_ns: 500, reset_threshold_ns: 40000, bits_per_pixel: 24 } }\n".into(),
                "type: \"acme:strip\"\nbehavior:\n  primitive: led_strip\n  led_strip: { wire: nrz_gpio, artifact_format: ws2812_grb, artifact_meta: [pixels_decoded, lit_pixels, data_pin], default_pixels: 0, timing: { high_threshold_ns: 500, reset_threshold_ns: 40000, bits_per_pixel: 24 } }\n".into(),
                "default_pixels",
            ),
        ]
    }

    #[test]
    fn part_pack_admits_every_gpio_family_primitive() {
        for (primitive, good, _, _) in cases() {
            validate_runtime_descriptor(&pack(&good))
                .unwrap_or_else(|e| panic!("valid {primitive} pack rejected: {e:#}"));
        }
    }

    #[test]
    fn part_pack_rejects_malformed_gpio_family_packs_with_the_primitive_error() {
        for (primitive, _, bad, needle) in cases() {
            let msg = format!(
                "{:#}",
                validate_runtime_descriptor(&pack(&bad)).unwrap_err()
            );
            assert!(
                msg.contains(&format!("is not a valid {primitive}")) && msg.contains(needle),
                "{primitive}: error must name the primitive and '{needle}', got: {msg}"
            );
        }
    }

    #[test]
    fn part_pack_led_strip_builds_a_kit_and_gpio_primitives_do_not() {
        let [gate, .., (_, strip, _, _)] = cases();
        assert!(kit_for(&pack(&strip)).unwrap().is_some());
        assert!(kit_for(&pack(&gate.1)).unwrap().is_none());
    }

    #[test]
    fn part_pack_logic_gate_attaches_from_manifest_and_follows_its_truth_table() {
        use crate::peripherals::components::declarative_logic::DeclarativeLogicDevice;
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let chip = labwired_config::ChipDescriptor::from_file(
            root.join("../../configs/chips/stm32f103.yaml"),
        )
        .unwrap();
        let gate: serde_yaml::Value =
            serde_yaml::from_str(&format!("schema: labwired.part/v1\n{AND_GATE}")).unwrap();
        let mut manifest = SystemManifest::from_yaml(
            "name: pack-gate\nchip: stm32f103\nexternal_devices:\n  - id: u1\n    \
             type: \"acme:and2\"\n    connection: gpio\n    \
             config: { a_pin: PA0, b_pin: PA1, y_pin: PA2 }\n",
        )
        .unwrap();
        manifest.parts = vec![serde_yaml::from_value(gate).unwrap()];
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.gpio_devices_of::<DeclarativeLogicDevice>().count(), 1);

        bus.write_u32(0x4002_1018, 1 << 2).unwrap(); // Enable GPIOA.
        bus.write_u32(0x4001_0800, 0x4444_4422).unwrap(); // PA0/PA1 outputs.
        let mut now = 0;
        for (odr, want) in [(0b00, 0), (0b01, 0), (0b10, 0), (0b11, 1), (0b01, 0)] {
            bus.write_u32(0x4001_080c, odr).unwrap();
            for _ in 0..64 {
                now += 1;
                bus.set_current_cycle(now);
                bus.service_gpio_devices();
            }
            let y = (bus.read_u32(0x4001_0808).unwrap() >> 2) & 1;
            assert_eq!(y, want, "AND(PA0, PA1) with ODR {odr:#04b}");
        }
    }

    #[test]
    fn part_pack_analog_mux_rejects_self_and_cycle_and_respects_override() {
        use crate::peripherals::components::validate_i2c_mux_topology;

        let mux_pack: serde_yaml::Value = serde_yaml::from_str(
            "schema: labwired.part/v1\ntype: \"acme:mux4\"\nbehavior:\n  primitive: analog_mux\n  analog_mux: { select: [S0, S1], channels: 4 }\n",
        )
        .unwrap();

        // P1a: self-connected packed analog mux must be rejected.
        let mut self_loop = SystemManifest::from_yaml(
            "name: self-mux\nchip: stm32f103\nexternal_devices:\n  - id: m0\n    type: \"acme:mux4\"\n    connection: m0\n",
        )
        .unwrap();
        self_loop.parts = vec![serde_yaml::from_value(mux_pack.clone()).unwrap()];
        let err = validate_i2c_mux_topology(&self_loop)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("own connection"),
            "expected self-connection error, got: {err}"
        );

        // P1b: 2-node cycle between packed analog muxes must be rejected.
        let mut cycle = SystemManifest::from_yaml(
            "name: cycle-mux\nchip: stm32f103\nexternal_devices:\n  - id: m0\n    type: \"acme:mux4\"\n    connection: m1\n  - id: m1\n    type: \"acme:mux4\"\n    connection: m0\n",
        )
        .unwrap();
        cycle.parts = vec![serde_yaml::from_value(mux_pack).unwrap()];
        let err = validate_i2c_mux_topology(&cycle).unwrap_err().to_string();
        assert!(
            err.contains("connection cycle"),
            "expected cycle error, got: {err}"
        );

        // P2: overriding a built-in analog_mux type with logic_gate must NOT classify it as analog_mux.
        let override_pack: serde_yaml::Value = serde_yaml::from_str(
            "schema: labwired.part/v1\ntype: cd74hc4051\noverrides: cd74hc4051\nbehavior:\n  primitive: logic_gate\n  logic:\n    inputs: [A]\n    outputs: [Y]\n    table: { Y: \"A\" }\n",
        )
        .unwrap();
        let mut overridden = SystemManifest::from_yaml(
            "name: override-mux\nchip: stm32f103\nexternal_devices:\n  - id: u1\n    type: cd74hc4051\n    connection: gpio\n  - id: child\n    type: bme280\n    connection: u1\n",
        )
        .unwrap();
        overridden.parts = vec![serde_yaml::from_value(override_pack).unwrap()];
        let err = validate_i2c_mux_topology(&overridden)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("only an I²C bus switch"),
            "overridden non-mux pack should fail downstream check, got: {err}"
        );
    }
}
