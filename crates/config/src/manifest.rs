// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

#![allow(dead_code)]
use crate::*;

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BoardIoKind {
    Led,
    Button,
    AdcInput,
    PwmOutput,
    I2cDevice,
    SpiDevice,
    UartDevice,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BoardIoSignal {
    #[default]
    Output,
    Input,
}

pub(crate) fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BoardIoBinding {
    pub id: String,
    pub kind: BoardIoKind,
    pub peripheral: String,
    pub pin: u8,
    #[serde(default)]
    pub signal: BoardIoSignal,
    #[serde(default = "default_true")]
    pub active_high: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub i2c_address: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    /// Stimulus channel this contact exposes, when it is something other than a
    /// plain `pressed` button.
    ///
    /// A PIR, IR-obstacle, hall or vibration sensor is electrically the same
    /// thing — a digital output asserting a level on one pin — but "pressed" is
    /// the wrong word for motion or a magnetic field. The canvas catalog already
    /// names each one (`obstacle`, `field`, `vibration`), so the compiler stamps
    /// that name here rather than the engine keeping a second copy of the
    /// vocabulary. Absent means `pressed`; a name the contact does not declare
    /// also falls back to `pressed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Visible light this output gives off while it is asserted. Any output
    /// binding may declare it (an indicator LED, a lamp, a module's status
    /// light); the colour comes from the part's catalog data. The engine
    /// reports the emitted colour with the binding's live state, see
    /// [`BoardIoBinding::emitted_rgb`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission: Option<BoardIoEmission>,
}

/// Declared light output of a board_io binding.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct BoardIoEmission {
    /// Emitted colour at full output.
    pub color: Rgb,
}

/// An sRGB colour written as `#rrggbb` (case-insensitive; stored lowercase).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub [u8; 3]);

impl Rgb {
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2])
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u32::from_str_radix(hex, 16).ok()?;
        Some(Rgb([(n >> 16) as u8, (n >> 8) as u8, n as u8]))
    }
}

impl Serialize for Rgb {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Rgb::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("colour '{text}' must be written as #rrggbb"))
        })
    }
}

impl BoardIoBinding {
    /// Colour this binding emits for an engine-computed output state: the
    /// declared colour while asserted, black while not. `None` when the
    /// binding declares no emission.
    pub fn emitted_rgb(&self, active: bool) -> Option<String> {
        self.emission.as_ref().map(|e| {
            if active {
                e.color.to_hex()
            } else {
                Rgb([0, 0, 0]).to_hex()
            }
        })
    }

    /// The live-state record every engine front end reports for this binding:
    /// `{ id, active }` plus `emission` (`#rrggbb`) when one is declared.
    pub fn state_json(&self, active: bool) -> serde_json::Value {
        let mut state = serde_json::json!({ "id": self.id, "active": active });
        if let Some(rgb) = self.emitted_rgb(active) {
            state["emission"] = serde_json::Value::String(rgb);
        }
        state
    }
}

pub(crate) fn default_wifi_ap_ssid() -> String {
    "labwired-ap".to_string()
}

pub(crate) fn default_wifi_ap_ip() -> String {
    "192.168.4.1".to_string()
}

pub(crate) fn default_wifi_ap_serves() -> String {
    "labwired-stats".to_string()
}

/// Manifest opt-in for the per-lab virtual WiFi Access Point. Emitted when a
/// diagram contains a `wifi-ap` component. Absent ⇒ no AP (WiFi MACs stay
/// unassociated — honest "no AP present"). Mirrors `debug_uart`'s optional
/// pattern.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct WifiApManifest {
    /// Broadcast SSID of the AP.
    #[serde(default = "default_wifi_ap_ssid")]
    pub ssid: String,
    /// AP's IPv4 address (dotted-quad); its /24 is the DHCP pool.
    #[serde(default = "default_wifi_ap_ip")]
    pub ip: String,
    /// What the AP's HTTP origin serves: "labwired-stats" (default) or "none".
    #[serde(default = "default_wifi_ap_serves")]
    pub serves: String,
    /// Optional network password (PSK). Empty / absent = open AP.
    /// Stored so labs can record credentials that match firmware
    /// `WiFi.begin(ssid, password)`; the frame-level virtual AP does not
    /// model a WPA handshake yet — association still behaves as open.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct SystemManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub name: String,
    pub chip: String, // Reference to chip name or file path
    /// Override for [`ChipDescriptor::cpu_hz`] — the clock THIS board runs the
    /// part at, in Hz. Absent ⇒ the chip's declared default.
    ///
    /// The key has been in the corpus for a long time; until now nothing in the
    /// engine read it. Ten system YAMLs declared a `cpu_hz:` that serde threw
    /// away, and `nucleo-l476rg.yaml` documented the discard in a comment —
    /// the firmware there never configures the PLL, so the core really runs at
    /// the 4 MHz MSI reset rate and every self-timed device on that board was
    /// nevertheless being told 80 MHz. Reading the key is the fix.
    #[serde(default, deserialize_with = "deserialize_opt_u64_lax")]
    pub cpu_hz: Option<u64>,
    /// Maximum peripheral tick interval in simulated CPU cycles.
    /// Larger host requests are clamped at the Machine::advance boundary,
    /// including custom runners. Omit to keep existing defaults. Zero is invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_peripheral_tick_interval: Option<std::num::NonZeroU32>,
    /// Board overrides of the chip's memory layout. The engine reads one key,
    /// `reset_vector_offset` (see [`crate::ChipDescriptor::reset_vector_offset`]),
    /// and ignores any other with a warning.
    #[serde(default)]
    pub memory_overrides: HashMap<String, String>,
    #[serde(default)]
    pub external_devices: Vec<ExternalDevice>,
    /// Part packs this system carries — the parts that are NOT built into the
    /// engine. An `external_devices` entry whose `type:` names a pack here is
    /// modelled from that pack, so a private/vendor/customer catalog connects
    /// with no code in this repository and nothing published. See
    /// `docs/part-packs.md` for the `labwired.part/v1` contract.
    ///
    /// Packs ride in the manifest so every transport that already carries a
    /// manifest carries them too: the CLI, the browser wasm build, and the
    /// hosted builder's `/run`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartPack>,
    #[serde(default)]
    pub cosim_models: Vec<CosimModelConfig>,
    #[serde(default)]
    pub motor_models: Vec<MotorModelConfig>,
    #[serde(default)]
    pub board_io: Vec<BoardIoBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_uart: Option<String>,
    /// Per-lab virtual WiFi AP config (present ⇒ a `wifi-ap` component is on the
    /// diagram). Absent ⇒ no AP. See [`WifiApManifest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_ap: Option<WifiApManifest>,
    #[serde(default)]
    pub peripherals: Vec<PeripheralConfig>,
    /// Per-cycle peripheral-walk deletion (only consulted in `event-scheduler`
    /// builds; no-op otherwise). Three states:
    ///
    /// - **absent (`None`)** — the core auto-derives walk-deletability at
    ///   `from_config` finalize time: the walk is deleted iff EVERY peripheral
    ///   on the bus is provably walk-independent for all firmware states
    ///   (scheduler-driven, or its `tick()` is a structural no-op — see the
    ///   core's `Peripheral::needs_legacy_walk` contract). Conservative: any
    ///   peripheral that could ever do walk work keeps the walk on.
    /// - **`Some(true)`** — force the walk deleted (hand opt-in / escape hatch
    ///   for configs the author verified byte-identical walk-free but that the
    ///   conservative auto-derivation cannot prove — e.g. a firmware that never
    ///   arms the timers/ADC/DMA the chip descriptor instantiates).
    /// - **`Some(false)`** — pin the walk ON, overriding any auto-derivation.
    ///
    /// Deserializes from the YAML `walk_deleted:` key; omit it for auto-derive.
    #[serde(default)]
    pub walk_deleted: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub id: String,
    pub system: String,   // Path to SystemManifest
    pub firmware: String, // Path to ELF
    #[serde(default)]
    pub config_overrides: HashMap<String, serde_yaml::Value>,
    /// Optional boot profile for this node, with the same meaning as a test
    /// script's `inputs.profile`. Omitted (the default) boots the node on its
    /// faithful path. [`NODE_PROFILE_ARDUINO_ESP32`] selects the classic-ESP32
    /// Arduino fast boot (the shared `install_arduino_esp32_profile` thunks),
    /// which an Arduino-ESP32 sketch ELF needs to reach `setup()`; it is
    /// refused on any other chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// The one boot profile a world node can name: the classic-ESP32 Arduino
/// fast boot. Same string as a test script's `inputs.profile`.
pub const NODE_PROFILE_ARDUINO_ESP32: &str = "arduino-esp32";

/// Optional shared RF medium for a multi-node world (path loss / RSSI floor).
/// Positions are planar metres; co-located (default 0,0) keeps lossless links
/// until nodes are placed. Radios that honor [`labwired_core::peripherals::rf_medium`]
/// attach separately; this block is the env-manifest source of truth for seed + layout.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentRfConfig {
    /// Run seed for seeded PER / medium draws (0 is valid).
    #[serde(default)]
    pub seed: u64,
    /// Node id → planar position in metres.
    #[serde(default)]
    pub nodes: HashMap<String, EnvironmentRfNode>,
    /// Minimum RSSI (dBm) for decode; below → drop. Omit for medium default.
    #[serde(default)]
    pub rssi_floor_dbm: Option<f64>,
    /// Path-loss exponent (free space ≈ 2). Omit for medium default.
    #[serde(default)]
    pub path_loss_exponent: Option<f64>,
    /// Reference loss at 1 m (dB). Omit for medium default.
    #[serde(default)]
    pub ref_loss_db: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentRfNode {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub name: String,
    pub nodes: Vec<NodeConfig>,
    #[serde(default)]
    pub interconnects: Vec<InterconnectConfig>,
    /// One world-owned analog circuit. Hardware routes are instance-qualified.
    #[serde(default)]
    pub cosim_models: Vec<CosimModelConfig>,
    /// Shared RF medium parameters (optional).
    #[serde(default)]
    pub rf: Option<EnvironmentRfConfig>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct InterconnectConfig {
    pub r#type: String,     // "uart_cross_link", "virtual_switch", etc.
    pub nodes: Vec<String>, // List of node IDs
    #[serde(default)]
    pub config: HashMap<String, serde_yaml::Value>,
}

/// Which way a `uart_cross_link` carries bytes. A link drawn with one wire is
/// simplex: the side with no TX wire has nothing to drive, so whatever its
/// firmware transmits must never reach the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UartLinkDirection {
    #[default]
    Both,
    AToB,
    BToA,
}

impl UartLinkDirection {
    /// The link's `direction` config key; absent means full duplex.
    pub fn from_interconnect_config(config: &HashMap<String, serde_yaml::Value>) -> Result<Self> {
        match config.get("direction").map(|v| v.as_str()) {
            None => Ok(Self::Both),
            Some(Some("both")) => Ok(Self::Both),
            Some(Some("a_to_b")) => Ok(Self::AToB),
            Some(Some("b_to_a")) => Ok(Self::BToA),
            Some(_) => anyhow::bail!("direction must be one of both, a_to_b, b_to_a"),
        }
    }

    /// Whether the endpoint on `side` (0 = node a, 1 = node b) drives the line.
    pub fn transmits(self, side: u8) -> bool {
        match self {
            Self::Both => true,
            Self::AToB => side == 0,
            Self::BToA => side == 1,
        }
    }
}

impl EnvironmentManifest {
    /// Test/helper constructor with no RF block.
    pub fn bare(
        name: impl Into<String>,
        nodes: Vec<NodeConfig>,
        interconnects: Vec<InterconnectConfig>,
    ) -> Self {
        Self {
            schema_version: "1.0".into(),
            name: name.into(),
            nodes,
            interconnects,
            cosim_models: Vec::new(),
            rf: None,
        }
    }

    /// The first world circuit contract is deliberately bounded: one in-core,
    /// inline analog deck, with every hardware endpoint naming its node.
    fn validate_world_cosim(&self, node_ids: &HashSet<&String>) -> Result<()> {
        if self.cosim_models.is_empty() {
            return Ok(());
        }
        if self.cosim_models.len() != 1 {
            anyhow::bail!("world cosim_models supports exactly one shared analog model");
        }
        let model = &self.cosim_models[0];
        if model.adapter != CosimAdapter::Analog {
            anyhow::bail!("world cosim_models supports only adapter: analog");
        }
        if model.id.trim().is_empty() || model.step_ns == 0 || model.step_ns > u64::MAX / 1_000 {
            anyhow::bail!(
                "world analog model requires an id and a positive, representable step_ns"
            );
        }
        if model.config.contains_key("netlist")
            || model
                .config
                .get("netlist_text")
                .and_then(|v| v.as_str())
                .is_none_or(|v| v.trim().is_empty())
        {
            anyhow::bail!("world analog model requires inline config.netlist_text; file-backed decks are unsupported");
        }
        if !model.config.contains_key("probes") {
            anyhow::bail!("world analog model requires config.probes");
        }
        for node in &self.nodes {
            if node.id.len() > 32
                || !node
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                anyhow::bail!("world analog node id '{}' must use 1-32 ASCII letters, digits, underscores or hyphens", node.id);
            }
        }
        let mut sinks = HashSet::new();
        for (output, routes) in [(false, &model.inputs), (true, &model.outputs)] {
            for route in routes.values() {
                if !output && route.strip_prefix("ui.").is_some_and(|v| !v.is_empty()) {
                    continue;
                }
                let Some((node, local)) =
                    route.strip_prefix("node.").and_then(|s| s.split_once('.'))
                else {
                    anyhow::bail!(
                        "world analog route '{route}' must name node.<id>.<board-or-adc-route>"
                    );
                };
                if !node_ids.iter().any(|id| id.as_str() == node) {
                    anyhow::bail!("world analog route '{route}' names unknown node '{node}'");
                }
                if !(local.starts_with("board.") || local.starts_with("adc.")) {
                    anyhow::bail!("world analog route '{route}' must name a board or ADC endpoint");
                }
                if output && !sinks.insert(route) {
                    anyhow::bail!("world analog route '{route}' has multiple output writers");
                }
            }
        }
        Ok(())
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let source = std::fs::read_to_string(path)?;
        // `NodeConfig` deliberately keeps a plain HashMap for source
        // compatibility with callers that build worlds in Rust. A YAML key with
        // an empty mapping would otherwise deserialize identically to an absent
        // key, so inspect the wire shape before that normalization happens.
        let wire: serde_yaml::Value =
            serde_yaml::from_str(&source).context("Failed to parse Environment Manifest")?;
        reject_explicit_node_config_overrides(&wire)?;
        let manifest: Self =
            serde_yaml::from_str(&source).context("Failed to parse Environment Manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate the structural contract shared by all environment runners.
    ///
    /// Topology-specific checks stay with `World::from_manifest`, where the
    /// named peripherals and machines are available. This layer rejects input
    /// that cannot describe an unambiguous world at all.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != "1.0" {
            anyhow::bail!(
                "Unsupported environment schema_version '{}'. Supported version: '1.0'",
                self.schema_version
            );
        }
        if self.name.trim().is_empty() {
            anyhow::bail!("Environment manifest requires a non-empty name");
        }
        if self.nodes.is_empty() {
            anyhow::bail!("Environment manifest requires at least one node");
        }

        let mut node_ids = HashSet::with_capacity(self.nodes.len());
        for (index, node) in self.nodes.iter().enumerate() {
            if node.id.trim().is_empty() {
                anyhow::bail!("Environment manifest nodes[{index}].id must be non-empty");
            }
            if !node_ids.insert(&node.id) {
                anyhow::bail!("Environment manifest has duplicate node id '{}'", node.id);
            }
            if node.system.trim().is_empty() {
                anyhow::bail!("Environment manifest nodes[{index}].system must be non-empty");
            }
            if node.firmware.trim().is_empty() {
                anyhow::bail!("Environment manifest nodes[{index}].firmware must be non-empty");
            }
            if !node.config_overrides.is_empty() {
                anyhow::bail!(
                    "Environment manifest nodes[{index}].config_overrides is unsupported in environment schema 1.0"
                );
            }
            if let Some(profile) = &node.profile {
                if profile != NODE_PROFILE_ARDUINO_ESP32 {
                    anyhow::bail!(
                        "Environment manifest nodes[{index}].profile '{profile}' is unknown; \
                         the only node profile is '{NODE_PROFILE_ARDUINO_ESP32}'"
                    );
                }
            }
        }

        if let Some(air) = self
            .interconnects
            .iter()
            .find(|i| i.r#type == "ieee802154_air")
        {
            if self.interconnects.len() != 1 || !self.cosim_models.is_empty() || self.rf.is_some() {
                anyhow::bail!(
                    "ieee802154_air currently requires an isolated idealized radio world"
                );
            }
            let members: HashSet<_> = air.nodes.iter().collect();
            if members != node_ids || members.len() != air.nodes.len() {
                anyhow::bail!("ieee802154_air must name every firmware node exactly once");
            }
        }
        self.validate_world_cosim(&node_ids)?;

        for (index, interconnect) in self.interconnects.iter().enumerate() {
            validate_environment_interconnect_config(index, interconnect)?;
        }

        if let Some(rf) = &self.rf {
            for node_id in rf.nodes.keys() {
                if !node_ids.contains(node_id) {
                    anyhow::bail!(
                        "Environment manifest rf.nodes contains unknown node id '{node_id}'"
                    );
                }
            }
            if let Some(exp) = rf.path_loss_exponent {
                if !exp.is_finite() || exp <= 0.0 {
                    anyhow::bail!(
                        "Environment manifest rf.path_loss_exponent must be a positive finite number"
                    );
                }
            }
            if let Some(r) = rf.ref_loss_db {
                if !r.is_finite() {
                    anyhow::bail!("Environment manifest rf.ref_loss_db must be finite");
                }
            }
            if let Some(floor) = rf.rssi_floor_dbm {
                if !floor.is_finite() {
                    anyhow::bail!("Environment manifest rf.rssi_floor_dbm must be finite");
                }
            }
        }

        Ok(())
    }
}

/// Why a Flex manifest is refused where a system manifest is expected. Without
/// it the user sees only serde's "missing field `chip`".
const FLEX_MANIFEST_HINT: &str = "this is a Flex manifest (CPU-free portable firmware), not a system manifest with a `chip:`; run it with `labwired test --script <script>` whose `inputs.flex` names this file, or with `labwired flex-host`";

/// A YAML mapping with the required Flex `ports:` and `cosim_models:` keys
/// and no `chip:` is a Flex manifest.
fn is_flex_manifest(yaml: &str) -> bool {
    let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(yaml)
    else {
        return false;
    };
    map.contains_key("ports") && map.contains_key("cosim_models") && !map.contains_key("chip")
}

impl SystemManifest {
    /// Parse a System Manifest from a YAML string. Unlike [`Self::from_file`]
    /// this does no filesystem-relative `can-player` `path:` inlining (there is
    /// no base directory), so it is wasm-safe and handy for tests/embedding.
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        serde_yaml::from_str(yaml)
            .map_err(|error| {
                if is_flex_manifest(yaml) {
                    anyhow::anyhow!(FLEX_MANIFEST_HINT)
                } else {
                    anyhow::Error::new(error)
                }
            })
            .context("Failed to parse System Manifest")
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let yaml = std::fs::read_to_string(path)?;
        let mut manifest = Self::from_yaml(&yaml)?;
        // can-player accepts `path:` as a CLI convenience; core itself only
        // ever sees `data:` (keeps std::fs out of the sim core → wasm-safe).
        let base = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for ext in &mut manifest.external_devices {
            if ext.r#type == "can-player" {
                if ext.config.contains_key("path") && ext.config.contains_key("data") {
                    return Err(anyhow::anyhow!(
                        "can-player '{}': both 'path' and 'data' are set in config; set only one \
                         ('path' is a CLI convenience that inlines the log into 'data')",
                        ext.id
                    ));
                }
                if let Some(p) = ext.config.remove("path") {
                    let p = p
                        .as_str()
                        .ok_or_else(|| {
                            anyhow::anyhow!("can-player '{}': path must be a string", ext.id)
                        })?
                        .to_string();
                    let full = base.join(&p);
                    let text = std::fs::read_to_string(&full).map_err(|e| {
                        anyhow::anyhow!("can-player '{}': cannot read log {:?}: {e}", ext.id, full)
                    })?;
                    ext.config
                        .insert("data".into(), serde_yaml::Value::String(text));
                }
            }
        }
        // A `microsd` card's `image:` names a disk image on the host; it is
        // read here and handed to the core inline as `image_base64:`, for the
        // same reason as `can-player`'s `path:`.
        for ext in &mut manifest.external_devices {
            if ext.r#type != "microsd" || !ext.config.contains_key("image") {
                continue;
            }
            if ext.config.contains_key("image_base64") {
                return Err(anyhow::anyhow!(
                    "microsd '{}': both 'image' and 'image_base64' are set in config; set only one",
                    ext.id
                ));
            }
            let rel = ext
                .config
                .remove("image")
                .and_then(|v| v.as_str().map(str::to_string))
                .ok_or_else(|| {
                    anyhow::anyhow!("microsd '{}': image must be a path string", ext.id)
                })?;
            let full = base.join(&rel);
            let bytes = std::fs::read(&full).map_err(|e| {
                anyhow::anyhow!("microsd '{}': cannot read image {:?}: {e}", ext.id, full)
            })?;
            ext.config.insert(
                "image_base64".into(),
                serde_yaml::Value::String(crate::base64::encode(&bytes)),
            );
        }
        // `parts: [- path: ./acme.yaml]` is the same CLI convenience: read it
        // here so the core only ever sees an inline pack (wasm has no fs).
        for entry in &mut manifest.parts {
            let rel = match entry {
                PartPack::Path(p) => p.path.clone(),
                PartPack::Inline(_) => continue,
            };
            let full = base.join(&rel);
            let text = std::fs::read_to_string(&full)
                .map_err(|e| anyhow::anyhow!("part pack {:?}: cannot read {e}", full))?;
            let origin = full.display().to_string();
            *entry = PartPack::Inline(Box::new(parse_part_pack(&text, &origin)?));
        }
        manifest.validate_parts()?;
        Ok(manifest)
    }

    /// The ONE lookup for a manifest-carried part. Returns the pack whose
    /// `type:` matches, or `None` when this system carries no such part (the
    /// caller then falls through to the built-in registries).
    ///
    /// Call [`Self::validate_parts`] before relying on this — it is what
    /// guarantees the match is unambiguous.
    pub fn resolve_part(&self, device_type: &str) -> Option<&DeviceDescriptor> {
        self.parts
            .iter()
            .filter_map(PartPack::descriptor)
            .find(|d| d.r#type == device_type)
    }

    /// Enforce the contract across the whole `parts:` list: every entry is a
    /// resolved, well-formed pack, and no two packs claim the same `type`.
    ///
    /// Two packs for one type is the failure this exists to prevent. Picking a
    /// winner would mean a customer's firmware silently runs against whichever
    /// catalog happened to load last — so it is an error, named, with both
    /// sources in the message.
    pub fn validate_parts(&self) -> Result<()> {
        validate_part_packs(&self.parts)
    }

    pub fn validate_cosim_models(&self) -> Vec<String> {
        let mut issues = Vec::new();

        for (index, model) in self.cosim_models.iter().enumerate() {
            let location = format!("cosim_models[{index}]");
            if model.id.trim().is_empty() {
                issues.push(format!("{location}.id must be a non-empty identifier"));
            }
            if model.step_ns == 0 {
                issues.push(format!("{location}.step_ns must be greater than zero"));
            }
            if matches!(
                model.adapter,
                CosimAdapter::ExternalProcess | CosimAdapter::Fmi | CosimAdapter::Ngspice
            ) && model
                .model
                .as_deref()
                .is_none_or(|path| path.trim().is_empty())
            {
                issues.push(format!(
                    "{location}.model is required for {:?} adapters",
                    model.adapter
                ));
            }
            if model.adapter == CosimAdapter::Analog {
                // The netlist itself is parsed by the core crate, which knows
                // the element subset; see
                // `labwired_core::cosim::validate_analog_models`. What is
                // checkable here is that the manifest declares a circuit and
                // says what to read out of it.
                let has_netlist = model
                    .config
                    .get("netlist")
                    .or_else(|| model.config.get("netlist_text"))
                    .is_some();
                if !has_netlist {
                    issues.push(format!(
                        "{location}.config requires `netlist` (a path) or `netlist_text` \
                         (inline) for the analog adapter"
                    ));
                }
                if !model.config.contains_key("probes") {
                    issues.push(format!(
                        "{location}.config.probes is required for the analog adapter: a \
                         model with no probe produces no outputs"
                    ));
                }
            }
        }

        issues
    }

    /// Resolves both explicitly typed plants and canonical external-device
    /// entries through one typed validation boundary.
    pub fn resolved_motor_models(&self) -> Result<Vec<MotorModelConfig>> {
        let mut models = Vec::new();
        let mut locations = HashMap::<String, String>::new();
        for (index, model) in self.motor_models.iter().enumerate() {
            let location = format!("motor_models[{index}].id");
            if let Some(previous) = locations.insert(model.id().to_owned(), location.clone()) {
                return Err(anyhow::anyhow!(
                    "{location} duplicates motor id declared at {previous}"
                ));
            }
            models.push(model.clone());
        }
        for (index, device) in self.external_devices.iter().enumerate() {
            if let Some(model) = MotorModelConfig::from_external_device(device)? {
                let location = format!("external_devices[{index}].id");
                if let Some(previous) = locations.insert(model.id().to_owned(), location.clone()) {
                    return Err(anyhow::anyhow!(
                        "{location} duplicates motor id declared at {previous}"
                    ));
                }
                models.push(model);
            }
        }
        let issues: Vec<_> = models.iter().flat_map(MotorModelConfig::validate).collect();
        if issues.is_empty() {
            Ok(models)
        } else {
            Err(anyhow::anyhow!(issues.join("; ")))
        }
    }
}

/// The `parts:` contract of [`SystemManifest::validate_parts`], for every
/// manifest that carries part packs: a system manifest and a Flex manifest.
pub fn validate_part_packs(parts: &[PartPack]) -> Result<()> {
    let mut seen: HashMap<&str, Option<&str>> = HashMap::new();
    for entry in parts {
        let pack = match entry {
            PartPack::Inline(d) => d.as_ref(),
            PartPack::Path(p) => anyhow::bail!(
                "part pack '{}' was never loaded. `path:` is a CLI convenience that \
                 SystemManifest::from_file inlines; a manifest handed to the engine \
                 directly (browser, hosted runner) must carry the pack inline.",
                p.path
            ),
        };
        let origin = pack
            .source
            .as_deref()
            .map(|s| format!("source: {s}"))
            .unwrap_or_else(|| "no declared source".to_string());
        validate_part_pack(pack, &origin)?;
        if let Some(prev) = seen.insert(pack.r#type.as_str(), pack.source.as_deref()) {
            anyhow::bail!(
                "two part packs both define '{}' (sources: {} and {}). \
                 One part is one document — rename one, or namespace them \
                 `vendor:part`.",
                pack.r#type,
                prev.unwrap_or("undeclared"),
                pack.source.as_deref().unwrap_or("undeclared"),
            );
        }
    }
    Ok(())
}

/// Resolve `device_type` against a `parts:` list, the lookup a system manifest
/// and a Flex manifest share. Run [`validate_part_packs`] first.
pub fn resolve_part_pack<'p>(
    parts: &'p [PartPack],
    device_type: &str,
) -> Option<&'p DeviceDescriptor> {
    parts
        .iter()
        .filter_map(PartPack::descriptor)
        .find(|d| d.r#type == device_type)
}

#[cfg(test)]
#[path = "lib_can_player_path_inline_tests.rs"]
mod can_player_path_inline_tests;

#[cfg(test)]
mod flex_manifest_hint_tests {
    use super::*;

    #[test]
    fn a_flex_manifest_is_named_where_a_system_manifest_is_expected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("system.yaml");
        std::fs::write(
            &path,
            "schema_version: 1\nname: blink\nports: []\ncosim_models: []\n",
        )
        .unwrap();
        let error = format!("{:#}", SystemManifest::from_file(&path).unwrap_err());
        assert!(error.contains("this is a Flex manifest"), "{error}");
        assert!(error.contains("inputs.flex"), "{error}");
    }

    #[test]
    fn other_parse_errors_keep_the_serde_message() {
        let error = format!(
            "{:#}",
            SystemManifest::from_yaml("name: t\nports: []\n").unwrap_err()
        );
        assert!(error.contains("missing field `chip`"), "{error}");
        assert!(!error.contains("Flex manifest"), "{error}");
    }
}
