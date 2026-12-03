//! Compile-time plugin interface for out-of-tree chip IP.
//!
//! The open core ships the common chip catalog. Special chips whose models
//! are proprietary live in the private `labwired-ip` repo and are linked in
//! through this trait by the `labwired-pro` binary.

use std::borrow::Cow;
use std::collections::BTreeMap;

use anyhow::{Context, Result};
use labwired_config::{DeviceDescriptor, FlexManifest, PartPack, PeripheralConfig, SystemManifest};

use crate::bus::bus_trace::BusTrace;
use crate::peripherals::chip_map::ChipMap;
use crate::Peripheral;

/// Version of the plugin interface. Bump on any breaking change to
/// `ChipPlugin` or the types it exposes; `labwired_cli::run_with_plugins`
/// refuses plugins whose `api_version()` does not match.
pub const PLUGIN_API_VERSION: u32 = 2;

/// One inline `labwired.part/v1` document supplied by a [`PartPackPlugin`].
#[derive(Debug, Clone)]
pub struct PartPackSource {
    /// The public part type this document defines.
    pub type_id: String,
    /// The `labwired.part/v1` document, parsed when the registry is created.
    pub yaml: Cow<'static, str>,
}

/// One named SPICE macro-model supplied by a [`PartPackPlugin`].
#[derive(Debug, Clone)]
pub struct MacroModelSource {
    /// Name used by `config.netlist: "macro:<name>"`.
    pub name: String,
    /// SPICE subcircuit text.
    pub netlist: String,
}

/// Runtime source of portable part packs and optional SPICE macro-models.
pub trait PartPackPlugin: Send + Sync {
    /// Stable source name used in diagnostics and shadow warnings.
    fn name(&self) -> &str;

    /// Inline `labwired.part/v1` documents this plugin provides.
    fn part_packs(&self) -> Vec<PartPackSource>;

    /// Named SPICE subcircuits available to analog model configurations.
    fn macro_models(&self) -> Vec<MacroModelSource> {
        vec![]
    }
}

/// Validated, owned snapshot of all part packs and macro-models from plugins.
///
/// Packs can be appended to a system or Flex manifest, then follow the normal
/// manifest resolution path ahead of built-ins. Macro-models are resolved by
/// the analog adapter's `macro:<name>` netlist spelling.
#[derive(Debug, Clone, Default)]
pub struct PartPackRegistry {
    packs: BTreeMap<String, DeviceDescriptor>,
    macro_models: BTreeMap<String, String>,
}

impl PartPackRegistry {
    /// Parse and collect all declarations from `plugins` in input order.
    pub fn from_plugins(plugins: &[&dyn PartPackPlugin]) -> Result<Self> {
        let mut registry = Self::default();
        for plugin in plugins {
            let plugin_name = plugin.name();
            if plugin_name.trim().is_empty() {
                anyhow::bail!("part-pack plugin name must not be empty");
            }
            for source in plugin.part_packs() {
                let mut pack = labwired_config::parse_part_pack(
                    source.yaml.as_ref(),
                    &format!("plugin {plugin_name}"),
                )?;
                if pack.r#type != source.type_id {
                    anyhow::bail!(
                        "part-pack plugin '{plugin_name}' declared type_id '{}' but its YAML defines '{}'",
                        source.type_id,
                        pack.r#type
                    );
                }
                pack.source = Some(plugin_name.to_owned());
                let type_id = source.type_id;
                if registry.packs.insert(type_id.clone(), pack).is_some() {
                    anyhow::bail!("multiple part-pack plugins define '{type_id}'");
                }
            }
            for model in plugin.macro_models() {
                if model.name.trim().is_empty() {
                    anyhow::bail!(
                        "part-pack plugin '{plugin_name}' declared an empty macro-model name"
                    );
                }
                if model.netlist.trim().is_empty() {
                    anyhow::bail!(
                        "part-pack plugin '{plugin_name}' macro-model '{}' has empty SPICE text",
                        model.name
                    );
                }
                let name = model.name;
                if registry
                    .macro_models
                    .insert(name.clone(), model.netlist)
                    .is_some()
                {
                    anyhow::bail!("multiple part-pack plugins define macro-model '{name}'");
                }
            }
        }
        Ok(registry)
    }

    /// An empty registry, useful for callers that do not load plugins.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Whether this registry has any part packs or macro-models to apply.
    pub fn is_empty(&self) -> bool {
        self.packs.is_empty() && self.macro_models.is_empty()
    }

    /// Look up a parsed plugin pack by its public type id.
    pub fn resolve_part(&self, type_id: &str) -> Option<&DeviceDescriptor> {
        self.packs.get(type_id)
    }

    /// Shadow notices for plugin packs that explicitly replace built-ins.
    /// Packs without the matching `overrides:` value are errors instead.
    pub fn shadow_warnings(&self) -> Vec<String> {
        self.packs
            .values()
            .filter(|pack| {
                crate::bus::part_pack::builtin_owns(&pack.r#type)
                    && pack.overrides.as_deref() == Some(pack.r#type.as_str())
            })
            .map(|pack| {
                format!(
                    "part pack '{}' (source: {}) shadows a built-in part",
                    pack.r#type,
                    pack.source.as_deref().unwrap_or("undeclared")
                )
            })
            .collect()
    }

    /// Resolve a registered SPICE subcircuit by name.
    pub fn resolve_macro_model(&self, name: &str) -> Result<&str> {
        self.macro_models
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| {
                let registered = self
                    .macro_models
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::anyhow!(
                    "unknown macro-model '{name}'{}",
                    if registered.is_empty() {
                        String::new()
                    } else {
                        format!(" (registered: {registered})")
                    }
                )
            })
    }

    /// Add plugin packs to a system manifest's ordinary `parts:` list.
    /// Existing manifest packs remain first; duplicate type ids are rejected.
    pub fn add_to_system_manifest(&self, manifest: &mut SystemManifest) -> Result<()> {
        self.validate_and_warn_shadows()?;
        manifest.parts.extend(self.part_pack_entries());
        manifest
            .validate_parts()
            .context("plugin part packs conflict with the system manifest")?;
        self.inline_macro_model_references(&mut manifest.cosim_models)?;
        Ok(())
    }

    /// Add plugin packs to a Flex manifest's ordinary `parts:` list and run
    /// the same Flex primitive and built-in shadow checks as inline packs.
    pub fn add_to_flex_manifest(&self, manifest: &mut FlexManifest) -> Result<()> {
        self.validate_and_warn_shadows()?;
        manifest.parts.extend(self.part_pack_entries());
        crate::flex_parts::validate(&manifest.parts)
            .map_err(|error| anyhow::anyhow!("plugin part packs: {error}"))?;
        self.inline_macro_model_references(&mut manifest.cosim_models)?;
        Ok(())
    }

    fn validate_and_warn_shadows(&self) -> Result<()> {
        for pack in self.packs.values() {
            crate::bus::part_pack::validate_shadowing(pack)?;
        }
        for warning in self.shadow_warnings() {
            tracing::warn!("{warning}");
        }
        Ok(())
    }

    fn inline_macro_model_references(
        &self,
        models: &mut [labwired_config::CosimModelConfig],
    ) -> Result<()> {
        for model in models {
            let Some(name) = model
                .config
                .get("netlist")
                .and_then(serde_yaml::Value::as_str)
                .and_then(|reference| reference.strip_prefix("macro:"))
            else {
                continue;
            };
            if model.config.contains_key("netlist_text") {
                anyhow::bail!(
                    "co-sim model '{}' sets both config.netlist: macro:{name} and config.netlist_text",
                    model.id
                );
            }
            let netlist = self
                .resolve_macro_model(name)
                .with_context(|| format!("co-sim model '{}' config.netlist", model.id))?;
            model.config.remove("netlist");
            model.config.insert(
                "netlist_text".into(),
                serde_yaml::Value::String(netlist.to_owned()),
            );
        }
        Ok(())
    }

    fn part_pack_entries(&self) -> Vec<PartPack> {
        self.packs
            .values()
            .cloned()
            .map(|pack| PartPack::Inline(Box::new(pack)))
            .collect()
    }
}

/// Inputs a plugin's peripheral factory receives — the union of what the
/// in-tree family factories get today.
pub struct PeripheralBuildCtx<'a> {
    pub canonical_type: &'a str,
    pub manifest: &'a SystemManifest,
    pub bus_trace: &'a BusTrace,
    pub chip_map: ChipMap<'a>,
}

/// A bundle of out-of-tree chips: behavioral peripheral models plus the
/// embedded YAMLs that let `chip: "<name>"` resolve without the filesystem.
pub trait ChipPlugin: Send + Sync {
    /// Must return [`PLUGIN_API_VERSION`] of the core the plugin was built against.
    fn api_version(&self) -> u32;

    /// Built-in-style chip names this plugin provides.
    fn chip_names(&self) -> &[&str] {
        &[]
    }

    /// Embedded chip descriptor YAML for a name from [`Self::chip_names`].
    fn chip_yaml(&self, name: &str) -> Option<&'static str> {
        let _ = name;
        None
    }

    /// Embedded peripheral descriptor (debug schema / declarative register
    /// map), keyed by the chip-relative path used in chip YAMLs, e.g.
    /// `"mkw41z4/rsim.yaml"`.
    fn embedded_descriptor(&self, key: &str) -> Option<&'static str> {
        let _ = key;
        None
    }

    /// Try to build a peripheral. The three-way return distinguishes:
    /// - `None`: "not my peripheral type" — fall through to the open
    ///   families, the generic factory, and the declarative loaders;
    /// - `Some(Err(_))`: "mine, but construction failed" — must propagate
    ///   as an error instead of falling through to a misleading
    ///   unknown-type error;
    /// - `Some(Ok(_))`: a successfully built device.
    fn try_build_peripheral(
        &self,
        ctx: &PeripheralBuildCtx<'_>,
        p_cfg: &PeripheralConfig,
    ) -> Option<anyhow::Result<Box<dyn Peripheral>>> {
        let _ = (ctx, p_cfg);
        None
    }
}

#[cfg(test)]
mod part_pack_plugin_tests {
    use super::*;
    use serde_yaml::Value;
    use std::collections::HashMap;

    struct SmokePlugin;

    impl PartPackPlugin for SmokePlugin {
        fn name(&self) -> &str {
            "smoke-plugin"
        }

        fn part_packs(&self) -> Vec<PartPackSource> {
            vec![
                PartPackSource {
                    type_id: "smoke:resistor-divider".into(),
                    yaml: Cow::Borrowed(
                        "schema: labwired.part/v1\ntype: smoke:resistor-divider\nbehavior:\n  primitive: analog_source\n  analog:\n    formula: \"input_voltage * ratio\"\n    encode: trunc\nmetadata:\n  inputs:\n    - { key: input_voltage, label: Input, unit: V, min: 0, max: 5, default: 5 }\n    - { key: ratio, label: Ratio, unit: ratio, min: 0, max: 1, default: 0.5 }\n",
                    ),
                },
                PartPackSource {
                    type_id: "tmp102".into(),
                    yaml: Cow::Borrowed(
                        "schema: labwired.part/v1\ntype: tmp102\noverrides: tmp102\nbehavior:\n  primitive: i2c_device\n  i2c:\n    default_address: 72\n    registers: []\n",
                    ),
                },
            ]
        }

        fn macro_models(&self) -> Vec<MacroModelSource> {
            vec![MacroModelSource {
                name: "rc-smoke".into(),
                netlist: ".subckt RC_SMOKE IN OUT\nR1 IN OUT 1k\nC1 OUT 0 1u\n.ends RC_SMOKE\n"
                    .into(),
            }]
        }
    }

    #[test]
    fn plugin_registry_resolves_packs_and_macro_models_and_rejects_builtin_shadowing() {
        let registry = PartPackRegistry::from_plugins(&[&SmokePlugin]).unwrap();
        let pack = registry
            .resolve_part("smoke:resistor-divider")
            .expect("plugin part resolves by type id");
        assert_eq!(pack.source.as_deref(), Some("smoke-plugin"));

        assert_eq!(
            registry.shadow_warnings(),
            ["part pack 'tmp102' (source: smoke-plugin) shadows a built-in part"]
        );
        let mut manifest = SystemManifest::default();
        registry.add_to_system_manifest(&mut manifest).unwrap();
        assert_eq!(
            manifest
                .resolve_part("tmp102")
                .and_then(|part| part.source.as_deref()),
            Some("smoke-plugin")
        );

        let config =
            HashMap::from([("netlist".to_owned(), Value::String("macro:rc-smoke".into()))]);
        let netlist = crate::analog::netlist_source_with_registry(
            &config,
            std::path::Path::new("."),
            &registry,
        )
        .unwrap();
        assert_eq!(netlist, registry.resolve_macro_model("rc-smoke").unwrap());

        let unknown =
            HashMap::from([("netlist".to_owned(), Value::String("macro:missing".into()))]);
        let error = crate::analog::netlist_source_with_registry(
            &unknown,
            std::path::Path::new("."),
            &registry,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "config.netlist: unknown macro-model 'missing' (registered: rc-smoke)"
        );
    }
}
