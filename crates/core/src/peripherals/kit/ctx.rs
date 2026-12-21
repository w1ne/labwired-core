// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Bus-attachment context handed to each kit's `attach` method.
//!
//! Centralises the find-connection / downcast / config-parse boilerplate
//! that every hand-written `bus/mod.rs` arm used to repeat. A kit calls
//! `ctx.uart()?` / `ctx.spi()?` / `ctx.i2c()?` to acquire the typed
//! peripheral handle, and `ctx.config_str("apn")` etc. to read its YAML
//! config — same `serde_yaml::Value` accessors the legacy arms used.

use anyhow::{anyhow, Result};
use labwired_config::ExternalDevice;

use crate::bus::SystemBus;
use crate::peripherals::adc::Adc;
use crate::peripherals::i2c::{I2c, I2cDevice};
use crate::peripherals::spi::{Spi, SpiDevice};
use crate::peripherals::uart::Uart;

pub struct AttachCtx<'a> {
    pub bus: &'a mut SystemBus,
    pub ext: &'a ExternalDevice,
    pub(crate) part_packs: &'a [labwired_config::PartPack],
}

impl<'a> AttachCtx<'a> {
    pub fn new(bus: &'a mut SystemBus, ext: &'a ExternalDevice) -> Self {
        Self {
            bus,
            ext,
            part_packs: &[],
        }
    }

    pub(crate) fn with_part_packs(mut self, parts: &'a [labwired_config::PartPack]) -> Self {
        self.part_packs = parts;
        self
    }

    pub fn device_type(&self) -> &str {
        self.ext.r#type.as_str()
    }
    pub fn device_id(&self) -> &str {
        self.ext.id.as_str()
    }
    pub fn connection(&self) -> &str {
        self.ext.connection.as_str()
    }

    pub fn config_str(&self, key: &str) -> Option<&str> {
        self.ext.config.get(key).and_then(|v| v.as_str())
    }
    pub fn config_bool(&self, key: &str) -> Option<bool> {
        self.ext.config.get(key).and_then(|v| v.as_bool())
    }
    pub fn config_i64(&self, key: &str) -> Option<i64> {
        self.ext.config.get(key).and_then(|v| v.as_i64())
    }
    pub fn config_f64(&self, key: &str) -> Option<f64> {
        self.ext.config.get(key).and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_i64().map(|i| i as f64))
                .or_else(|| v.as_u64().map(|u| u as f64))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
    }

    pub fn uart(&mut self) -> Result<&mut Uart> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        let any = self.bus.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| downcast_err(ext))?;
        any.downcast_mut::<Uart>()
            .ok_or_else(|| wrong_transport_err(ext, "UART"))
    }

    /// Any UART model that can host a stream peer (the generic `Uart`, the
    /// i.MX RT LPUART, the Espressif UARTs), not only the generic `Uart`.
    pub fn uart_stream_host(
        &mut self,
    ) -> Result<&mut dyn crate::peripherals::device::UartStreamHost> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        self.bus.peripherals[idx]
            .dev
            .as_uart_stream_host()
            .ok_or_else(|| wrong_transport_err(ext, "UART"))
    }

    pub fn spi(&mut self) -> Result<&mut Spi> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        let any = self.bus.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| downcast_err(ext))?;
        any.downcast_mut::<Spi>()
            .ok_or_else(|| wrong_transport_err(ext, "SPI"))
    }

    pub fn i2c(&mut self) -> Result<&mut I2c> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        let any = self.bus.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| downcast_err(ext))?;
        any.downcast_mut::<I2c>()
            .ok_or_else(|| wrong_transport_err(ext, "I2C"))
    }

    /// Attach an [`I2cDevice`] slave to whichever I²C controller the
    /// `connection:` field resolves to — the STM32 `I2c` enum *or* the
    /// ESP32-C3 `Esp32c3I2c` command-list controller. The two controllers
    /// expose different attach methods (`attach` vs `attach_slave`), so a kit
    /// that called `ctx.i2c()?.attach(...)` directly would only work on STM32
    /// buses. Going through this method lets one kit serve a sensor on either
    /// family without caring which bus the system.yaml wired it to.
    /// **Tier 2**: resolve a declarative part's `outputs:` roles to pads and
    /// record them on the bus, so the per-tick drain knows where to put what
    /// the part's rules queued.
    ///
    /// The binding is the same shape a `pins:` role uses — role → `config:` key
    /// → pad label — with `behavior.output_pins` supplying the key when it is
    /// not simply the role name. An `outputs:` role whose config key the
    /// placement does not set is SKIPPED, not an error: a board that leaves an
    /// interrupt line unconnected is an ordinary board, and the part must still
    /// work over the bus. An unresolvable pad label IS an error — that is a
    /// wiring mistake, not a choice.
    pub fn bind_output_pins(&mut self, desc: &labwired_config::DeviceDescriptor) -> Result<()> {
        self.bind_output_roles(&desc.behavior.outputs, &desc.behavior.output_pins)
    }

    /// Bind output roles from a hand-written kit through the same pad port
    /// as declarative devices. Models queue role names, never MCU pad labels.
    pub fn bind_output_roles(
        &mut self,
        outputs: &[String],
        output_pins: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        // The placement must name each output role explicitly; the name also
        // declares a pull-up. No implicit electrical mode is inferred.
        let open_drain_roles = match self.ext.config.get("open_drain_pullups") {
            None => Vec::new(),
            Some(value) => {
                let roles = value.as_sequence().ok_or_else(|| {
                    anyhow!(
                        "device '{}' open_drain_pullups must be a list of output roles",
                        self.ext.id
                    )
                })?;
                let mut result = Vec::new();
                for value in roles {
                    let role = value.as_str().ok_or_else(|| {
                        anyhow!(
                            "device '{}' open_drain_pullups contains a non-string role",
                            self.ext.id
                        )
                    })?;
                    if !outputs.iter().any(|known| known == role) || result.contains(&role) {
                        return Err(anyhow!(
                            "device '{}' has an unknown or duplicate open-drain role '{}'",
                            self.ext.id,
                            role
                        ));
                    }
                    result.push(role);
                }
                result
            }
        };
        // A listed role feeds an inverting open-collector stage on this
        // board. It must also be a declared pulled-up open-drain binding.
        let inverted_roles = match self.ext.config.get("inverting_collectors") {
            None => Vec::new(),
            Some(value) => {
                let roles = value.as_sequence().ok_or_else(|| {
                    anyhow!(
                        "device '{}' inverting_collectors must be a list of output roles",
                        self.ext.id
                    )
                })?;
                let mut result = Vec::new();
                for value in roles {
                    let role = value.as_str().ok_or_else(|| {
                        anyhow!(
                            "device '{}' inverting_collectors contains a non-string role",
                            self.ext.id
                        )
                    })?;
                    if !open_drain_roles.contains(&role) || result.contains(&role) {
                        return Err(anyhow!(
                            "device '{}' inverting collector role '{}' must be unique and declared in open_drain_pullups", self.ext.id, role
                        ));
                    }
                    result.push(role);
                }
                result
            }
        };
        for role in outputs {
            let key = output_pins
                .get(role)
                .cloned()
                .unwrap_or_else(|| role.clone());
            let configured = self.ext.config.get(&key);
            let label = configured.and_then(|v| {
                v.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            });
            if configured.is_some() && label.is_none() && open_drain_roles.contains(&role.as_str())
            {
                return Err(anyhow!(
                    "device '{}' open-drain output role '{}' has invalid pad value for '{}'",
                    self.ext.id,
                    role,
                    key
                ));
            }
            let Some(label) = label else {
                continue;
            };
            let (addr, bit) =
                SystemBus::resolve_pin_idr_pub(self.bus, &label).ok_or_else(|| {
                    anyhow!(
                    "device '{}' output pin '{}' ('{}' = {}) could not be resolved to a GPIO input",
                    self.ext.id,
                    role,
                    key,
                    label
                )
                })?;
            let pad = (addr, bit);
            if self
                .bus
                .device_pin_pads
                .iter()
                .any(|p| p.device_id == self.ext.id && p.role == *role && (p.addr, p.bit) == pad)
            {
                return Err(anyhow!(
                    "device '{}' output role '{}' is already bound to this pad",
                    self.ext.id,
                    role
                ));
            }
            if open_drain_roles.contains(&role.as_str()) {
                let has_legacy = self
                    .bus
                    .device_pin_pads
                    .iter()
                    .any(|p| (p.addr, p.bit) == pad)
                    && !self.bus.device_open_drain_nets.contains_pad(pad);
                let driver = crate::bus::open_drain::OpenDrainDriver {
                    device_id: self.ext.id.clone(),
                    role: role.clone(),
                };
                let result = if inverted_roles.contains(&role.as_str()) {
                    self.bus
                        .device_open_drain_nets
                        .register_inverted(pad, driver, has_legacy)
                } else {
                    self.bus
                        .device_open_drain_nets
                        .register(pad, driver, has_legacy)
                };
                result.map_err(|err| {
                    anyhow!("device '{}' output role '{}': {}", self.ext.id, role, err)
                })?;
                let level = self
                    .bus
                    .device_open_drain_nets
                    .level(pad)
                    .expect("registered pad");
                let _ = crate::bus::DevicePins::drive_input_bit(self.bus, addr, bit, level);
                crate::bus::DevicePins::drive_idr_bit(self.bus, addr, bit, level);
            } else if self.bus.device_open_drain_nets.contains_pad(pad) {
                return Err(anyhow!(
                    "device '{}' output role '{}' mixes a legacy driver with an open-drain pad",
                    self.ext.id,
                    role
                ));
            }
            self.bus.device_pin_pads.push(crate::bus::DevicePinPad {
                device_id: self.ext.id.clone(),
                role: role.clone(),
                addr,
                bit,
            });
        }
        Ok(())
    }

    /// Output roles with a delivery destination for this placement. A role
    /// may feed several pads; the rule machine filters membership only, and
    /// the bus still delivers each edge to every matching pad.
    ///
    /// When direct device-output observers are added, their source roles must
    /// also be included here before applying the filter. Pad bindings are the
    /// only destinations supported by the current bus.
    /// Roles of this device that something consumes: an MCU pad bound to it,
    /// or another declared device that names it as `device-output://`. The
    /// sink may attach after this device, so the declarations are the record.
    pub(crate) fn bound_output_roles(&self) -> impl Iterator<Item = String> + '_ {
        let id = self.ext.id.as_str();
        let pads = self
            .bus
            .device_pin_pads
            .iter()
            .filter(move |pad| pad.device_id == id)
            .map(|pad| pad.role.clone());
        let links = self
            .bus
            .external_device_decls
            .iter()
            .flat_map(|decl| decl.device_output_links.iter())
            .filter(move |(source, _)| source == id)
            .map(|(_, role)| role.clone());
        pads.chain(links)
    }

    pub fn attach_i2c_device(&mut self, mut device: Box<dyn I2cDevice>) -> Result<()> {
        // Input devices get their system.yaml id stamped here (the ONE kit
        // attach path), so discovery and the stimulus resolver address them
        // by the name the author wrote (see crate::sim_input).
        if let Some(si) = device.as_sim_input_mut() {
            si.set_component_id(self.ext.id.clone());
        }
        // ⚠️ SUPPLY GATE — the ONE home for "this I²C part has no power".
        //
        // A diagram can wire a sensor's or a panel's SDA/SCL and nothing else,
        // and the twin used to run it and report readings and painted pixels
        // for a chip that on a bench is dead. The compiler now says so
        // (`powered: false`, emitted only when the part's declared `power_in`
        // pins are on no net); this is where the engine acts on it.
        //
        // It sits HERE, not in each of the 34 I²C models, because the honest
        // behaviour is identical for all of them and is a bus fact: an
        // unpowered slave does not pull SDA low, so its address NACKs and a
        // scan finds nothing. Every I²C kit — including the declarative ones
        // built from `configs/devices/*.yaml`, which have no per-device Rust to
        // patch — reaches the bus through this method, so no kit can be
        // forgotten and no future kit has to remember.
        //
        // ⚠️ ABSENT MEANS POWERED. See `components::supply` for why that
        // asymmetry is load-bearing: the curated labs declare no rails at all.
        let gate = crate::peripherals::components::supply_domain::SupplyGate::from_config(self)?;
        device = Box::new(
            crate::peripherals::components::supply_domain::GatedI2cDevice::new(device, gate),
        );
        // Funnel through the single bus choke point, which wraps the device in
        // the shared bus trace before handing it to whichever I²C controller the
        // `connection:` resolves to. There is no untraced attach path.
        let connection = self.ext.connection.clone();
        self.bus
            .attach_i2c_slave_with_route(&connection, device, Some(&self.ext.route))
            .map_err(|err| anyhow::anyhow!("{}: {err:#}", wrong_transport_err(self.ext, "I2C")))
    }

    /// Attach an [`SpiDevice`] to whichever SPI controller the `connection:`
    /// field resolves to: the generic STM32-style [`Spi`] or the ESP32-C3 GP-SPI
    /// model. This mirrors [`Self::attach_i2c_device`] for mixed-controller
    /// systems.
    pub fn attach_spi_device(&mut self, mut device: Box<dyn SpiDevice>) -> Result<()> {
        // Same identity stamp as `attach_i2c_device`.
        if let Some(si) = device.as_sim_input_mut() {
            si.set_component_id(self.ext.id.clone());
        }
        let routed = self.ext.config.contains_key("supply_rails")
            || self.ext.config.contains_key("supply_domain");
        // `connection: spi_gpio`: no controller; a decoder on the pads the
        // config names feeds the device (see `peripherals::spi_gpio`).
        if self.ext.connection == crate::peripherals::spi_gpio::CONNECTION {
            anyhow::ensure!(
                !routed,
                "device '{}': routed supply is not supported on spi_gpio",
                self.ext.id
            );
            return crate::peripherals::spi_gpio::attach(self, device);
        }
        anyhow::ensure!(
            !routed || device.supports_power_control(),
            "device '{}' does not support routed SPI power transitions",
            self.ext.id
        );
        if routed {
            let index = self
                .bus
                .find_peripheral_index_by_name(&self.ext.connection)
                .ok_or_else(|| missing_connection_err(self.ext))?;
            anyhow::ensure!(
                self.bus.peripherals[index]
                    .dev
                    .spi_attached_devices_mut()
                    .is_some(),
                "connection '{}' cannot publish routed SPI power transitions",
                self.ext.connection
            );
        }
        let gate = crate::peripherals::components::supply_domain::SupplyGate::from_config(self)?;
        if gate.is_routed() {
            device = Box::new(
                crate::peripherals::components::supply_domain::GatedSpiDevice::new(device, gate)?,
            );
        }
        // Funnel through the single bus choke point (see `attach_i2c_device`).
        let connection = self.ext.connection.clone();
        self.bus
            .attach_spi_device(&connection, device)
            .map_err(|_| wrong_transport_err(self.ext, "SPI"))
    }

    /// Attach a serial-audio device to the USART/I2S block the `connection:`
    /// field names.
    ///
    /// Separate from `attach_spi_device` because the unit differs: an I2S
    /// device answers in 32-bit channel slots, not bytes. On EFR32 the same
    /// physical block does both, which is exactly why the two doors must stay
    /// distinct -- a mic attached through the SPI door would be asked for
    /// bytes and would have no way to say which channel they came from.
    pub fn attach_i2s_device(
        &mut self,
        device: Box<dyn crate::peripherals::device::I2sDevice>,
    ) -> Result<()> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        let any = self.bus.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| downcast_err(ext))?;
        let spi = any
            .downcast_mut::<crate::peripherals::spi::Spi>()
            .ok_or_else(|| wrong_transport_err(ext, "I2S"))?;
        spi.i2s_device = Some(device);
        Ok(())
    }

    /// Acquire the ADC peripheral declared in the system.yaml `connection:`
    /// field. Used by analog peripherals (e.g. NTC thermistor) that "seed"
    /// a channel rather than attach a stream/device.
    pub fn adc(&mut self) -> Result<&mut Adc> {
        let ext = self.ext;
        let idx = self
            .bus
            .find_peripheral_index_by_name(&ext.connection)
            .ok_or_else(|| missing_connection_err(ext))?;
        let any = self.bus.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| downcast_err(ext))?;
        any.downcast_mut::<Adc>()
            .ok_or_else(|| wrong_transport_err(ext, "ADC"))
    }

    /// Attach an analog stimulus source (potentiometer wiper, thermistor
    /// divider) to `channel` of whichever ADC the `connection:` field names.
    ///
    /// The model is *retained* on the bus rather than being used once to
    /// compute a boot level and dropped — that retention is what makes the
    /// part drivable at runtime through `set_input`. The current level is
    /// seeded immediately so the firmware sees a correct value before any
    /// stimulus arrives.
    pub fn attach_analog_source(
        &mut self,
        channel: u8,
        mut source: Box<dyn crate::bus::sim_inputs::AnalogSource>,
    ) -> Result<()> {
        // Same identity stamp as `attach_i2c_device`.
        source.set_component_id(self.ext.id.clone());
        let connection = self.ext.connection.clone();
        let adc_gain = if self.ext.config.contains_key("adc_gain") {
            self.config_f64("adc_gain")
                .filter(|&gain| gain > 0.0 && gain <= 1.0)
                .ok_or_else(|| anyhow!("'{}': adc_gain must be in (0, 1]", self.ext.id))?
        } else {
            1.0
        };
        let input = crate::bus::sim_inputs::AnalogInputSource {
            connection,
            channel,
            source,
            adc_gain,
        };
        let connection = &input.connection;
        if !self
            .bus
            .seed_adc_channel(connection, channel, input.adc_mv())
        {
            if let Some(mux) = self.bus.analog_mux(connection) {
                return Err(anyhow!(
                    "'{}': channel {channel} is not an input of analog mux '{}' (0..={})",
                    self.ext.id,
                    mux.id,
                    mux.channels() - 1
                ));
            }
            if self
                .bus
                .external_device_decls
                .iter()
                .any(|d| &d.id == connection)
            {
                return Err(anyhow!(
                    "'{}': connection '{connection}' is an external device that is not attached \
                     yet; declare it before the parts that name it",
                    self.ext.id
                ));
            }
            return Err(wrong_transport_err(self.ext, "ADC"));
        }
        self.bus.analog_inputs.push(input);
        Ok(())
    }

    /// Resolve an STM32 pin label (e.g. `"PC7"`) to its `(ODR address, bit)`
    /// so a SPI display can sample the host's D/C line directly from the
    /// driving GPIO's output register. Returns None for unknown ports or
    /// pin labels.
    pub fn resolve_pin_odr(&self, pin: &str) -> Option<(u64, u8)> {
        SystemBus::resolve_pin_odr_pub(self.bus, pin)
    }

    /// Parse a GPIO pad label into a pin number for bit-bang devices
    /// (`Transport::GpioGroup`). Accepts ESP32/S3 spellings (`GPIO15`, `IO4`,
    /// bare `15`) used by the ESP GPIO edge-observer path, STM32 port pads, and
    /// port-style pads the board declares (SAMD `PA15`, AVR `PD6`).
    pub fn parse_gpio_pin(&self, label: &str) -> Option<u8> {
        // Parse port-qualified STM32 pads *before* the ESP parser: the latter
        // strips all leading letters and would misread PB0 as ESP GPIO0.
        let label = label.trim();
        let mut port_style = false;
        if let Some(rest) = label.strip_prefix('P') {
            let mut letters = rest.chars();
            if let Some(port @ 'A'..='P') = letters.next() {
                port_style = true;
                let Ok(pin) = letters.as_str().parse::<u8>() else {
                    return None;
                };
                if pin > 15 {
                    // Not an STM32-width pad; a wider port family (SAMD) may
                    // still declare it in the chip pin map.
                    return self.port_pad(label);
                }
                let name = format!("gpio{}", port.to_ascii_lowercase());
                if let Some(idx) = self.bus.find_peripheral_index_by_name(&name) {
                    if self.bus.peripherals[idx].dev.is_stm32_gpio_port() {
                        return Some((port as u8 - b'A') * 16 + pin);
                    }
                }
            }
        }
        // Port-style pads of other families (SAMD `PA15`, AVR `PD6`) resolve
        // through the board's own pin resolution, the same authority
        // `resolve_pin_odr` uses.
        if let Some(pad) = self.port_pad(label) {
            return Some(pad);
        }
        if port_style {
            // A port-qualified pad the chip does not declare: never fall
            // through to the ESP parser, which would misread PC0 as GPIO0.
            return None;
        }
        SystemBus::parse_esp32s3_gpio_pin(label).or_else(|| SystemBus::parse_esp32_gpio_pin(label))
    }

    /// Pad number for a port-qualified label (`PA15`, `PD6`) on a family that
    /// is not STM32: `port letter * 32 + bit`, valid only when the board
    /// resolves the label to a real output latch (chip pin map, AVR/SAM port
    /// blocks, ...). None when the board does not declare the pin.
    fn port_pad(&self, label: &str) -> Option<u8> {
        let port = label.strip_prefix('P')?.chars().next()?;
        if !port.is_ascii_uppercase() {
            return None;
        }
        let (_, bit) = self.resolve_pin_odr(label)?;
        u8::try_from(usize::from(port as u8 - b'A') * 32 + usize::from(bit)).ok()
    }

    /// Read a GPIO pin config key (or alternate key / default label) as a pad
    /// number. Shared by every `GpioGroup` kit so pin parsing is not re-copied
    /// per device.
    pub fn config_gpio_pin(&self, key: &str, alt_key: &str, default: &str) -> Result<u8> {
        let label = self.config_gpio_label(key, alt_key).unwrap_or(default);
        self.parse_gpio_pin(label).ok_or_else(|| {
            anyhow!(
                "{} '{}': pin '{}' (config {}/{}) is not a parseable GPIO pad label",
                self.device_type(),
                self.device_id(),
                label,
                key,
                alt_key
            )
        })
    }

    /// Select a label with the same canonical-key precedence as `config_gpio_pin`.
    pub(crate) fn config_gpio_label(&self, key: &str, alt_key: &str) -> Option<&str> {
        self.ext
            .config
            .get(key)
            .or_else(|| self.ext.config.get(alt_key))
            .and_then(|v| v.as_str())
    }

    /// Subscribe `observer` to GPIO edge notifications on the bus GPIO block
    /// (classic ESP32 + ESP32-S3 today). Kits use this instead of a hand arm
    /// in `from_config` so bit-bang devices share one attach path. Returns
    /// whether the bus has a GPIO block that reports edges this way.
    pub fn install_gpio_observer<T>(&mut self, observer: std::sync::Arc<T>) -> bool
    where
        T: crate::peripherals::device::GpioObserver + 'static,
    {
        SystemBus::install_gpio_observer(self.bus, observer)
    }

    /// Bind one named output role of another external device directly to an
    /// observer input. The source label is emitted by the compiler as
    /// `device-output://<device-id>/<role>`; no MCU GPIO is allocated or
    /// touched. This is the proper path for an I/O expander driving an H-bridge,
    /// latch, or other off-chip control input.
    pub fn bind_device_output_observer<T>(
        &mut self,
        source_device_id: impl Into<String>,
        source_role: impl Into<String>,
        observer: std::sync::Arc<T>,
        observer_pin: u8,
    ) where
        T: crate::peripherals::device::GpioObserver + 'static,
    {
        let observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver> = observer;
        self.bus
            .device_output_observers
            .push(crate::bus::DeviceOutputObserverBinding {
                source_device_id: source_device_id.into(),
                source_role: source_role.into(),
                observer,
                observer_pin,
                previous_level: false,
            });
    }

    /// Hold an MCU input pin at `level` — for device status lines the host
    /// polls but nothing else drives (an e-paper BUSY, a sensor DRDY).
    ///
    /// Resolution goes through `resolve_pin_idr`, which understands the chip
    /// pin-map, STM32/Nordic pad labels and ESP `GPIO`n alike, so a kit gets
    /// this on every supported MCU without knowing which one it is wired to.
    ///
    /// This must go through the GPIO peripheral rather than an MMIO write:
    /// input registers ignore stores (that is what makes them inputs), so a
    /// bus write would be silently dropped.
    ///
    /// A line left undriven reads whatever the input register happens to hold,
    /// and a driver that waits on it then blocks until its timeout — which at
    /// simulated speed is effectively forever. That is not a hang to debug; it
    /// is a peripheral nobody modelled.
    pub fn drive_pin_input(&mut self, pin: &str, level: bool) -> Result<()> {
        let (device_type, device_id) =
            (self.device_type().to_string(), self.device_id().to_string());
        if !SystemBus::drive_pin_input(self.bus, pin, level) {
            anyhow::bail!(
                "{device_type} '{device_id}': pin '{pin}' could not be driven as a \
                 GPIO input (unresolvable pin, or the GPIO block refused it)"
            );
        }
        Ok(())
    }

    /// Read the optional `i2c_address` config key, returning `default` when
    /// absent. Rejects non-integer values and any address outside the 7-bit
    /// range — same validation every legacy hand-written I2C bus arm did,
    /// hoisted here so every I2C kit gets it for free.
    pub fn i2c_address_or(&self, default: u8) -> Result<u8> {
        let Some(value) = self.ext.config.get("i2c_address") else {
            return Ok(default);
        };
        let Some(address) = value.as_u64() else {
            return Err(anyhow!(
                "External device '{}' type '{}' on connection '{}' has invalid i2c_address '{}'",
                self.ext.id,
                self.ext.r#type,
                self.ext.connection,
                serde_yaml::to_string(value)
                    .unwrap_or_else(|_| "<unprintable>".to_string())
                    .trim()
            ));
        };
        if address > 0x7f {
            return Err(anyhow!(
                "External device '{}' type '{}' on connection '{}' has out-of-range 7-bit i2c_address 0x{:x}",
                self.ext.id,
                self.ext.r#type,
                self.ext.connection,
                address
            ));
        }
        Ok(address as u8)
    }
}

fn missing_connection_err(ext: &ExternalDevice) -> anyhow::Error {
    anyhow!(
        "External device '{}' type '{}' references missing connection '{}'",
        ext.id,
        ext.r#type,
        ext.connection
    )
}
fn downcast_err(ext: &ExternalDevice) -> anyhow::Error {
    anyhow!(
        "External device '{}' type '{}' connection '{}' cannot be downcast",
        ext.id,
        ext.r#type,
        ext.connection
    )
}
fn wrong_transport_err(ext: &ExternalDevice, expected: &str) -> anyhow::Error {
    anyhow!(
        "External device '{}' type '{}' connection '{}' is not a {} peripheral",
        ext.id,
        ext.r#type,
        ext.connection,
        expected
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use labwired_config::ExternalDevice;
    use std::collections::{BTreeMap, HashMap};

    fn ext_with_moisture(value: serde_yaml::Value) -> ExternalDevice {
        let mut config = HashMap::new();
        config.insert("moisture".into(), value);
        ExternalDevice {
            id: "soil".into(),
            r#type: "soil-moisture".into(),
            connection: "adc1".into(),
            channel: None,
            route: BTreeMap::new(),
            config,
        }
    }

    #[test]
    fn config_f64_parses_string_moisture_25() {
        // Scene compilers sometimes emit channel seeds as YAML strings ("25")
        // rather than bare numbers. config_f64 must accept both.
        let mut bus = SystemBus::new();
        let ext = ext_with_moisture(serde_yaml::Value::String("25".into()));
        let ctx = AttachCtx::new(&mut bus, &ext);
        assert_eq!(ctx.config_f64("moisture"), Some(25.0));

        let ext = ext_with_moisture(serde_yaml::Value::from(25));
        let ctx = AttachCtx::new(&mut bus, &ext);
        assert_eq!(ctx.config_f64("moisture"), Some(25.0));
    }

    fn output_delivery_fixture(primitive: &str) -> String {
        let transport = match primitive {
            "i2c_device" => "  i2c:\n    default_address: 0x29\n",
            "spi_device" => {
                "  spi:\n    framing: { command_bytes: 1, rw_bit: 7, rw_read_high: true, addr_mask: 0x7f }\n"
            }
            _ => unreachable!("test uses I2C and SPI"),
        };
        format!(
            r#"type: output_delivery_probe
behavior:
  primitive: {primitive}
{transport}    registers:
      - {{ name: PORT, addr: 0, width: 1, endian: be, access: rw, reset: 0 }}
  outputs: [LIVE, UNWIRED]
  output_pins: {{ LIVE: live_pin }}
  rules:
    - on: {{ write: PORT }}
      do:
        - {{ pin: LIVE, level: "written & 1" }}
        - {{ pin: UNWIRED, level: "written & 1" }}
"#
        )
    }

    fn write_i2c_output(device: &mut dyn I2cDevice, value: u8) {
        device.start();
        device.write(0);
        device.write(value);
        device.stop();
    }

    fn write_spi_output(device: &mut dyn SpiDevice, value: u8) {
        device.cs_select();
        device.transfer(0);
        device.transfer(value);
        device.cs_release();
    }

    #[test]
    fn standalone_i2c_and_spi_keep_all_output_edges() {
        use crate::peripherals::components::declarative_i2c::GenericI2cDevice;
        use crate::peripherals::components::declarative_spi::GenericSpiDevice;

        for primitive in ["i2c_device", "spi_device"] {
            let yaml = output_delivery_fixture(primitive);
            let drives = if primitive == "i2c_device" {
                let mut device = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
                for value in [0, 1, 0] {
                    write_i2c_output(&mut device, value);
                }
                device.take_pin_drives()
            } else {
                let mut device = GenericSpiDevice::from_yaml(&yaml, "PA4").unwrap();
                for value in [0, 1, 0] {
                    write_spi_output(&mut device, value);
                }
                device.take_pin_drives()
            };
            assert_eq!(
                drives,
                vec![
                    ("LIVE".to_owned(), false),
                    ("UNWIRED".to_owned(), false),
                    ("LIVE".to_owned(), true),
                    ("UNWIRED".to_owned(), true),
                    ("LIVE".to_owned(), false),
                    ("UNWIRED".to_owned(), false),
                ],
                "{primitive}: standalone capture must preserve every role and edge"
            );
        }
    }

    #[test]
    fn attached_i2c_and_spi_queue_only_this_placements_bound_output_roles() {
        use crate::peripherals::components::declarative_i2c::DeclarativeI2cKit;
        use crate::peripherals::components::declarative_spi::DeclarativeSpiKit;
        use crate::peripherals::kit::PeripheralKit;

        for primitive in ["i2c_device", "spi_device"] {
            for wired in [false, true] {
                let yaml = output_delivery_fixture(primitive);
                let mut bus = SystemBus::new();
                let mut ext = ext_with_moisture(serde_yaml::Value::Null);
                ext.id = "probe".into();
                ext.r#type = "output_delivery_probe".into();
                ext.connection = "probe_controller".into();
                ext.config.clear();
                if wired {
                    ext.config.insert("live_pin".into(), "PA0".into());
                }
                // Another placement's role must not authorize delivery here.
                bus.device_pin_pads.push(crate::bus::DevicePinPad {
                    device_id: "other".into(),
                    role: "UNWIRED".into(),
                    addr: 0x4001_0808,
                    bit: 1,
                });
                let drives = if primitive == "i2c_device" {
                    bus.add_peripheral(
                        "probe_controller",
                        0x4000_5400,
                        0x400,
                        None,
                        Box::new(I2c::new()),
                    );
                    let mut ctx = AttachCtx::new(&mut bus, &ext);
                    DeclarativeI2cKit::from_yaml(&yaml)
                        .unwrap()
                        .attach(&mut ctx)
                        .unwrap();
                    let controller = ctx.i2c().unwrap();
                    let mut device = controller.attached_devices()[0].borrow_mut();
                    for i in 0..4096 {
                        write_i2c_output(&mut **device, (i % 2) as u8);
                    }
                    device.take_pin_drives()
                } else {
                    bus.add_peripheral(
                        "probe_controller",
                        0x4001_3000,
                        0x400,
                        None,
                        Box::new(Spi::new()),
                    );
                    let mut ctx = AttachCtx::new(&mut bus, &ext);
                    DeclarativeSpiKit::from_yaml(&yaml)
                        .unwrap()
                        .attach(&mut ctx)
                        .unwrap();
                    let device = &mut ctx.spi().unwrap().attached_devices[0];
                    for i in 0..4096 {
                        write_spi_output(&mut **device, (i % 2) as u8);
                    }
                    device.take_pin_drives()
                };
                let expected = if wired {
                    (0..4096)
                        .map(|i| ("LIVE".to_owned(), i % 2 != 0))
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                assert_eq!(
                    drives, expected,
                    "{primitive}, wired {wired}: keep ordered bound edges without unwired growth"
                );
            }
        }
    }

    #[test]
    fn opted_in_output_rejects_invalid_present_pad_but_preserves_unwired_and_legacy() {
        let descriptor = labwired_config::DeviceDescriptor::from_yaml(
            "type: output_probe\nbehavior:\n  primitive: i2c_device\n  outputs: [INT]\n  output_pins: { INT: int_pin }\n",
        )
        .unwrap();
        for yaml in ["true", "null", "1.5", "[P0.25]", "{ pin: P0.25 }"] {
            let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
            let mut ext = ext_with_moisture(value.clone());
            ext.config.insert("int_pin".into(), value);
            ext.config.insert(
                "open_drain_pullups".into(),
                serde_yaml::from_str("[INT]").unwrap(),
            );
            let mut bus = SystemBus::new();
            let error = AttachCtx::new(&mut bus, &ext)
                .bind_output_pins(&descriptor)
                .unwrap_err();
            assert!(error.to_string().contains("invalid pad value"), "{error}");

            ext.config.remove("open_drain_pullups");
            let mut bus = SystemBus::new();
            AttachCtx::new(&mut bus, &ext)
                .bind_output_pins(&descriptor)
                .expect("legacy malformed value keeps its existing unbound behavior");
        }
        let mut ext = ext_with_moisture(serde_yaml::Value::Null);
        ext.config.insert(
            "open_drain_pullups".into(),
            serde_yaml::from_str("[INT]").unwrap(),
        );
        let mut bus = SystemBus::new();
        AttachCtx::new(&mut bus, &ext)
            .bind_output_pins(&descriptor)
            .expect("an absent pad binding remains valid and unconnected");
    }
}
