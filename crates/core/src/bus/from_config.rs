// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! `SystemBus::from_config`: build a bus + its peripherals from a chip
//! descriptor + system manifest. Split out of `bus/mod.rs`.

use super::*;
use crate::memory::LinearMemory;
use crate::peripherals::gpio::GpioRegisterLayout;
use crate::Peripheral;
use anyhow::Context;
use labwired_config::{ChipDescriptor, SystemManifest};
use std::cell::Cell;
use std::path::{Path, PathBuf};

/// Immutable calibration or identity bytes supplied by the caller.
/// Keep device-specific contents out of debug output.
struct FactoryImage(Vec<u8>);

impl std::fmt::Debug for FactoryImage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("FactoryImage")
            .field("size", &self.0.len())
            .finish()
    }
}

impl Peripheral for FactoryImage {
    fn read(&self, offset: u64) -> crate::SimResult<u8> {
        self.peek(offset)
            .ok_or(crate::SimulationError::MemoryViolation(offset))
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.0.get(usize::try_from(offset).ok()?).copied()
    }

    fn write(&mut self, offset: u64, _: u8) -> crate::SimResult<()> {
        Err(crate::SimulationError::MemoryViolation(offset))
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
}

/// Mask ROMs compiled into the binary. Used when `image_env` is unset so a
/// process with no repo checkout (the browser, a lab worker whose cwd is not
/// the workspace) still maps the window. An explicit env path still wins;
/// an explicit empty env still opts out.
fn embedded_region_image(env: &str) -> Option<&'static [u8]> {
    match env {
        // Minimal B0-compatible RP2040 bootrom. Pico `rom_func_lookup` reads
        // the table-lookup pointer as a halfword at 0x18. If this window is
        // absent, that read hits the stage-2 bootloader through the Cortex-M
        // flash alias — the halfword there is a boot2 opcode (`movs r1, #0`
        // = 0x2100 on the W25Q080 stage 2) — and the lookup branches into
        // flash and BusFaults (PC just past that entry, e.g. 0x2106).
        "LABWIRED_RP2040_BOOTROM" => Some(include_bytes!("../../roms/rp2040/bootrom.bin")),
        // Clean-room RP2350 boot-ROM API window (roms/rp2350/rp2350_bootrom.S).
        // pico-sdk reads `rom_table_lookup` as the halfword at 0x16 (datasheet
        // 5.4.1, Table 453). Without this window the flash alias serves the
        // image's vector table there: 0x1000, the upper half of a 0x1000_xxxx
        // vector, and the lookup branches into flash offset 0x1000.
        "LABWIRED_RP2350_BOOTROM" => Some(include_bytes!("../../roms/rp2350/rp2350_bootrom.bin")),
        // Clean-room CC2538 ROM (roms/cc2538/cc2538_rom.S): the SWRU333A
        // start-up sequence (CCA -> VTOR/SP/PC) and the utility API table at
        // 0x48 that Contiki-NG's startup calls to copy .data and zero .bss.
        "LABWIRED_CC2538_ROM" => Some(include_bytes!("../../roms/cc2538/cc2538_rom.bin")),
        // CC2538 flash information page head: a fixed primary IEEE address
        // at +0x28 (roms/cc2538/build.sh), read by Contiki-NG ieee-addr.c.
        // Clean-room i.MX RT500 boot-ROM API window (roms/rt500/rt500_rom.S):
        // the three OTP entry points the SDK's FRO trim read calls.
        "LABWIRED_RT500_ROM" => Some(include_bytes!("../../roms/rt500/rt500_rom.bin")),
        "LABWIRED_CC2538_INFO_PAGE" => {
            Some(include_bytes!("../../roms/cc2538/cc2538_info_page.bin"))
        }
        // Clean-room Apollo4 Plus boot-ROM helper table
        // (roms/apollo4/apollo4_bootrom.S): the AmbiqSuite HAL's
        // am_hal_delay_us / am_hal_load_ui32 / am_hal_store_ui32 call into it.
        "LABWIRED_APOLLO4_BOOTROM" => {
            Some(include_bytes!("../../roms/apollo4/apollo4_bootrom.bin"))
        }
        _ => None,
    }
}

/// Default on-disk dumps when `image_env` is unset and the image is not
/// compiled in. Keeps copyrighted ROMs out of the repo path contract (env
/// still wins) while letting matrix/CLI find the in-tree
/// `crates/core/roms/esp32c3/*` copies used by e2e gates.
fn default_region_image_path(env: &str) -> Option<PathBuf> {
    let rel = match env {
        "LABWIRED_ESP32C3_ROM" => "roms/esp32c3/esp32c3_rom.bin",
        "LABWIRED_ESP32C3_ROM_DATA" => "roms/esp32c3/esp32c3_drom.bin",
        // Flattened esp32c6_rev0_rom.elf (roms/esp32c6/README.md). Stock
        // Arduino-ESP32 3.x calls ROM routines from its first instructions
        // (`esp_rom_get_reset_reason` at step 21), so a zero window wedges.
        "LABWIRED_ESP32C6_ROM" => "roms/esp32c6/esp32c6_rom.bin",
        // Flattened esp32c2_rev200_rom.elf (roms/esp32c2/README.md). esp-hal
        // links memcpy and the regi2c clock helpers to ROM addresses.
        "LABWIRED_ESP32C2_ROM" => "roms/esp32c2/esp32c2_rom.bin",
        "LABWIRED_ESP32S2_ROM" => "roms/esp32s2/esp32s2_rom.bin",
        "LABWIRED_ESP32S2_DROM" => "roms/esp32s2/esp32s2_drom.bin",
        "LABWIRED_ESP32S2_ROM_DATA" => "roms/esp32s2/esp32s2_rom_data.bin",
        // Same image as `embedded_region_image`; kept so an operator can
        // still point the env var at a replacement file. Bare-metal ELFs
        // that need the Cortex-M flash boot alias at 0 (PIO onboarding) set
        // LABWIRED_RP2040_BOOTROM= (empty) to skip the image.
        "LABWIRED_RP2040_BOOTROM" => "roms/rp2040/bootrom.bin",
        _ => return None,
    };
    // Walk: CWD, CWD/crates/core, crate-relative from this source tree layout.
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(rel));
        candidates.push(cwd.join("crates/core").join(rel));
    }
    // `CARGO_MANIFEST_DIR` for labwired-core when tests run from the crate.
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        candidates.push(Path::new(&manifest).join(rel));
        // crates/cli → ../../crates/core/roms/...
        candidates.push(Path::new(&manifest).join("../core").join(rel));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Return the chip peripherals after applying system manifest additions and
/// overrides, using the same merge rules as bus construction.
pub fn merged_peripheral_configs(
    chip: &ChipDescriptor,
    manifest: &SystemManifest,
) -> Vec<labwired_config::PeripheralConfig> {
    let mut merged = chip.peripherals.clone();
    for manifest_cfg in &manifest.peripherals {
        if let Some(existing) = merged.iter_mut().find(|p| p.id == manifest_cfg.id) {
            // A different `type` replaces the model: the board decides which
            // role a multi-role block plays (a SERCOM is the USART, the SPI
            // or the I2C controller the firmware makes it). The chip's
            // `config` and `irq` belong to the model it named (models differ
            // in the lines they take), so neither carries over; the window
            // (base, size) does unless given.
            if manifest_cfg.r#type != existing.r#type {
                existing.r#type = manifest_cfg.r#type.clone();
                existing.config.clear();
                existing.irq = None;
            }
            for (key, value) in &manifest_cfg.config {
                existing.config.insert(key.clone(), value.clone());
            }
            if manifest_cfg.base_address != 0 {
                existing.base_address = manifest_cfg.base_address;
            }
            if manifest_cfg.irq.is_some() {
                existing.irq = manifest_cfg.irq;
            }
            if manifest_cfg.size.is_some() {
                existing.size = manifest_cfg.size.clone();
            }
        } else {
            merged.push(manifest_cfg.clone());
        }
    }
    merged
}

/// A resident bootloader can shift the application's vector table.
/// ESP32-S3 memory sizes are handled separately by Esp32s3Opts.
fn manifest_reset_vector_offset(manifest: &SystemManifest) -> anyhow::Result<Option<u64>> {
    let mut offset = None;
    for (key, value) in &manifest.memory_overrides {
        if matches!(key.as_str(), "flash_size" | "psram_size") {
            continue;
        }
        if key != "reset_vector_offset" {
            tracing::warn!(
                "memory_overrides: key `{key}` is not read by the engine (known: reset_vector_offset, flash_size, psram_size)"
            );
            continue;
        }
        let text = value.trim().replace('_', "");
        let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(hex, 16),
            None => text.parse(),
        };
        offset =
            Some(parsed.map_err(|e| {
                anyhow::anyhow!("memory_overrides.reset_vector_offset `{value}`: {e}")
            })?);
    }
    Ok(offset)
}

impl SystemBus {
    /// Collect debugger-only register schemas from each peripheral's optional
    /// `config.debug_schema` path.
    ///
    /// This is for NATIVE peripherals — those modeled in hand-written Rust,
    /// which advertise no `describe_registers()` and therefore inspect as
    /// `registers: []`. The schema names what the model already holds; it never
    /// changes what the bus does. See [`SystemBus::debug_schemas`].
    ///
    /// A `debug_schema` on a `declarative` peripheral is redundant (it already
    /// describes itself from its own descriptor) and simply loses to
    /// `describe_registers()` at inspect time.
    ///
    /// Resolution mirrors the declarative descriptor path exactly: embedded
    /// first (wasm32 has no `std::fs`), filesystem second. A path that resolves
    /// to neither is skipped with a warning rather than failing the build —
    /// a missing debugger convenience must never stop a simulation from running.
    fn load_debug_schemas(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
    ) -> std::collections::BTreeMap<String, Vec<crate::inspect::RegisterSchema>> {
        let mut out = std::collections::BTreeMap::new();

        for p_cfg in &chip.peripherals {
            let Some(path) = p_cfg.config.get("debug_schema").and_then(|v| v.as_str()) else {
                continue;
            };

            let descriptor = if let Some(embedded) = super::embedded_descriptors::lookup(path) {
                labwired_config::PeripheralDescriptor::from_yaml(embedded).ok()
            } else {
                let resolved = Self::resolve_peripheral_path(manifest, path);
                labwired_config::PeripheralDescriptor::from_file(&resolved).ok()
            };

            match descriptor {
                Some(descriptor) => {
                    out.insert(
                        p_cfg.id.clone(),
                        crate::inspect::schema_from_descriptor(&descriptor),
                    );
                }
                None => {
                    tracing::warn!(
                        "debug_schema '{}' for peripheral '{}' could not be loaded; \
                         its registers will inspect unnamed",
                        path,
                        p_cfg.id
                    );
                }
            }
        }

        out
    }

    /// Attach a chip's debugger-only register schemas to a bus that was built
    /// programmatically instead of through [`Self::from_config`].
    ///
    /// The ESP32-classic and ESP32-S3 wiring (`configure_xtensa_esp32`,
    /// `configure_xtensa_esp32s3`) starts from [`SystemBus::new`] and registers
    /// its peripheral bank in Rust, deliberately bypassing the chip YAML's
    /// peripheral list. That also bypassed `load_debug_schemas`, so every
    /// `debug_schema:` an Xtensa chip declared was silently inert and its
    /// peripherals inspected as `registers: []` no matter what the YAML said.
    /// Runners on that path call this after wiring the bus.
    ///
    /// Schemas are keyed by the chip YAML's peripheral `id` and matched against
    /// the bus peripheral's `name`, so an id that no bus peripheral answers to
    /// is simply never consulted. Like `from_config`, this only names registers
    /// the model already holds — it never changes what the bus does.
    pub fn attach_debug_schemas(&mut self, chip: &ChipDescriptor, manifest: &SystemManifest) {
        self.debug_schemas = Self::load_debug_schemas(chip, manifest);
    }

    /// Copy the GPIO supply and input thresholds from the resolved chip.
    /// Programmatic peripheral banks call this because they bypass from_config.
    /// Missing values stay absent so voltage routes fail instead of guessing.
    pub fn attach_chip_io_levels(&mut self, chip: &ChipDescriptor) {
        self.io_voltage_v = chip.io_voltage_v;
        self.gpio_input_thresholds = chip.gpio_input_thresholds;
        self.reset_input = crate::reset_input::ResetInputState::new(chip.reset_input.clone());
    }

    /// Load the descriptor's pad -> ADC channel table (`analog_pins:` plus
    /// `adc` pin functions), the map `board.analog.<pad>_volts` routes
    /// resolve through. `from_config` calls it; a builder that registers its
    /// peripheral bank programmatically (the ESP32 and ESP32-S3 Xtensa paths)
    /// must call it too, or every analog pad route on that machine fails with
    /// `NoAdcChannel` even though the descriptor publishes the pad.
    pub fn attach_chip_analog_pins(&mut self, chip: &ChipDescriptor) {
        for (label, adc) in &chip.analog_pin_table() {
            self.analog_pin_map.insert(
                label.to_ascii_uppercase(),
                (adc.peripheral.clone(), adc.channel),
            );
        }
    }

    pub fn from_config(chip: &ChipDescriptor, manifest: &SystemManifest) -> anyhow::Result<Self> {
        Self::from_config_with_plugins(chip, manifest, &[])
    }

    /// [`Self::from_config`] with out-of-tree chip plugins. Each peripheral
    /// type is offered to `plugins` first (in order): the first `Some(Ok)`
    /// wins, `Some(Err)` aborts the build with that error, and `None` from
    /// every plugin falls through to the in-tree factories below.
    pub fn from_config_with_plugins(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        plugins: &[&dyn crate::plugin::ChipPlugin],
    ) -> anyhow::Result<Self> {
        Self::from_config_with_region_images(chip, manifest, plugins, &Default::default())
    }

    /// Attach peripherals claimed by out-of-tree plugins to an already
    /// configured bus. Specialized builders such as the ESP32 banks register
    /// their hardwired devices first, then call this to add or replace only
    /// descriptor entries a plugin claims.
    pub fn attach_plugin_peripherals(
        &mut self,
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        plugins: &[&dyn crate::plugin::ChipPlugin],
    ) -> anyhow::Result<()> {
        if plugins.is_empty() {
            return Ok(());
        }

        let merged = merged_peripheral_configs(chip, manifest);
        let mut attached = Vec::new();
        for p_cfg in &merged {
            let canonical_type = Self::canonical_peripheral_type(&p_cfg.r#type);
            let plugin_dev = plugins
                .iter()
                .find_map(|plugin| {
                    plugin.try_build_peripheral(
                        &crate::plugin::PeripheralBuildCtx {
                            canonical_type: &canonical_type,
                            manifest,
                            bus_trace: &self.bus_trace,
                            chip_map: crate::peripherals::chip_map::ChipMap::new(&merged),
                        },
                        p_cfg,
                    )
                })
                .transpose()
                .with_context(|| {
                    format!(
                        "chip plugin failed to build peripheral '{}' (type '{}')",
                        p_cfg.id, p_cfg.r#type
                    )
                })?;

            let Some(dev) = plugin_dev else {
                continue;
            };
            let size = match &p_cfg.size {
                Some(size) => parse_size(size).with_context(|| {
                    format!("invalid size for plugin peripheral '{}'", p_cfg.id)
                })?,
                None => 0x1000,
            };
            self.replace_or_add_peripheral_at(&p_cfg.id, p_cfg.base_address, size, p_cfg.irq, dev);
            attached.push(p_cfg.clone());
        }

        self.resolve_clock_gates(&attached)?;
        self.resolve_clock_selects(&attached)?;
        self.refresh_peripheral_index();
        Ok(())
    }

    /// [`Self::from_config_with_plugins`] with caller-supplied images for the
    /// chip's `image_env` memory regions, keyed by region `name` (the RP2040's
    /// mask ROM is `bootrom`). A supplied image wins over the env var and the
    /// in-tree default path.
    ///
    /// This is how a runtime with no filesystem fills a ROM window. The RP2040
    /// mask ROM is also embedded, so an unset `LABWIRED_RP2040_BOOTROM` still
    /// maps it when the caller passes no `bootrom` bytes; a supplied image
    /// wins over that default. A `factory_image` peripheral accepts an exact-size
    /// image keyed by peripheral ID. Without one its window stays unmapped.
    /// No other windows accept caller images.
    pub fn from_config_with_region_images(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        plugins: &[&dyn crate::plugin::ChipPlugin],
        region_images: &std::collections::HashMap<String, Vec<u8>>,
    ) -> anyhow::Result<Self> {
        // Part-pack contract, enforced HERE rather than in the manifest loader:
        // `from_file` is the CLI's path, and the browser and hosted runners
        // parse with `from_yaml`. Validating at load time only would mean two
        // of our three runtimes silently accept documents the third rejects.
        super::part_pack::validate_manifest(manifest)?;
        // AVR is Harvard: the CPU keeps the program in its own flash (sized by
        // `AvrModel`), and the bus-side flash window is only nominal. Data-space
        // I/O is mirrored on the bus at 0x1_0000 (`AVR_IO_MIRROR_BASE`), so a
        // part with more than 64 KB of flash (ATmega2560: 256 KB) must not map
        // its whole flash there, or the window would shadow the port, USART and
        // ADC mirrors (reads of 0x1_00C7 came back as erased 0xFF).
        let flash_size = if chip.arch == labwired_config::Arch::Avr {
            chip.flash.size.min(crate::cpu::avr::AVR_IO_MIRROR_BASE)
        } else {
            chip.flash.size
        };
        let ram_size = chip.ram.size;

        let mut s31_data = None;
        let mut extra_mem = Vec::with_capacity(chip.memory_regions.len());
        let mut mem_aliases = Vec::new();
        for region in &chip.memory_regions {
            let size = region.size;
            // A mirror holds no bytes; the accessors translate into its target.
            // See NamedMemoryRange::alias_of.
            if let Some(target) = region.alias_of {
                mem_aliases.push(super::MemAlias {
                    start: region.base,
                    end: region.base.saturating_add(size),
                    target,
                });
                continue;
            }
            // `erased` fills with 0xFF: a flash window's blank state is ones,
            // not zeros. See NamedMemoryRange::erased.
            let mut mem = if region.erased {
                LinearMemory::new_erased(size as usize, region.base)
            } else {
                LinearMemory::new(size as usize, region.base)
            };
            // Optionally preload a raw binary image (e.g. a dumped mask ROM)
            // from a path given by an env var. Copyrighted vendor blobs are not
            // committed, so a missing image just leaves the region zero-filled.
            let mut loaded_image = false;
            let supplied = region
                .image_env
                .as_ref()
                .and_then(|_| region_images.get(&region.name));
            if region.image_env.as_deref() == Some("LABWIRED_ESP32S31_ROM") {
                use crate::boot::esp32s31_rom;
                let file = if supplied.is_none() {
                    esp32s31_rom::resolve().map(std::fs::read).transpose()?
                } else {
                    None
                };
                if let Some(bytes) = supplied.or(file.as_ref()) {
                    let (rom, data) = esp32s31_rom::flatten(bytes)?;
                    anyhow::ensure!(rom.len() == mem.data.len(), "invalid S31 ROM window");
                    mem.data = rom;
                    s31_data = Some(data);
                    loaded_image = true;
                }
            } else if let Some(bytes) = supplied {
                let n = bytes.len().min(mem.data.len());
                mem.data[..n].copy_from_slice(&bytes[..n]);
                loaded_image = n > 0;
            } else if let Some(env) = &region.image_env {
                // Env pin first; else the image compiled into this binary; else
                // a well-known on-disk dump (ESP32-C3 ROMs are not embedded).
                // Explicit empty env → skip image (opt-out of the in-tree
                // default, so the Cortex-M flash alias at 0 stays available).
                match std::env::var(env) {
                    Ok(p) if p.is_empty() => {}
                    Ok(path) => match std::fs::read(&path) {
                        Ok(bytes) => {
                            let n = bytes.len().min(mem.data.len());
                            mem.data[..n].copy_from_slice(&bytes[..n]);
                            loaded_image = n > 0;
                            tracing::info!(
                                "loaded {n} bytes into '{}' region @ {:#010x} from {path}",
                                region.name,
                                region.base
                            );
                        }
                        Err(e) => tracing::warn!(
                            "region '{}' image {path} (${env}) unreadable: {e}",
                            region.name
                        ),
                    },
                    Err(_) => {
                        if let Some(bytes) = embedded_region_image(env) {
                            let n = bytes.len().min(mem.data.len());
                            mem.data[..n].copy_from_slice(&bytes[..n]);
                            loaded_image = n > 0;
                        } else if let Some(path) = default_region_image_path(env) {
                            match std::fs::read(&path) {
                                Ok(bytes) => {
                                    let n = bytes.len().min(mem.data.len());
                                    mem.data[..n].copy_from_slice(&bytes[..n]);
                                    loaded_image = n > 0;
                                    tracing::info!(
                                        "loaded {n} bytes into '{}' region @ {:#010x} from {}",
                                        region.name,
                                        region.base,
                                        path.display()
                                    );
                                }
                                Err(e) => tracing::warn!(
                                    "region '{}' image {} (${env}) unreadable: {e}",
                                    region.name,
                                    path.display()
                                ),
                            }
                        }
                    }
                }
            }
            // Skip an empty image_env region *only* when it's based at address
            // 0: a zero-filled window there would shadow the Cortex-M flash boot
            // alias (breaks RP2040 bare-metal onboarding ELFs that rely on
            // VTOR=0 → flash). Nonzero-based ROM windows (e.g. the C3 IROM @
            // 0x40000000 / DROM @ 0x3FF00000) must stay installed as zeros even
            // with no on-disk image: on the wasm/browser path there is no
            // filesystem to preload from, and the ROM arrives later as blobs
            // that `inject_rom_regions` copies into these slots. Dropping them
            // here left no slot to fill, which is what surfaced to users as
            // "C3 flash fast-start: chip YAML declares no IROM region at
            // 0x40000000". Regions without image_env (plain RAM holes) are
            // always installed as zeros.
            if region.image_env.is_some() && !loaded_image && region.base == 0 {
                tracing::debug!(
                    "skipping empty image_env region '{}' @ {:#010x}",
                    region.name,
                    region.base
                );
                continue;
            }
            extra_mem.push(mem);
        }

        let mut bus = Self {
            native_code_identity: crate::bus::construct::next_native_code_identity(),
            flash_thunks: std::collections::HashMap::new(),
            flash: LinearMemory::new_erased(flash_size as usize, chip.flash.base),
            memory_policy: crate::bus::memory_policy::MemoryPolicyState::for_chip(chip),
            memory_policy_bypass: false,
            debug_watches: Vec::new(),
            debug_watch_hit: Cell::new(None),
            debug_watch_host_bypass: std::cell::Cell::new(false),
            ram: LinearMemory::new(ram_size as usize, chip.ram.base),
            extra_mem,
            peripherals: Vec::new(),
            lab_nrf_air: None,
            debug_schemas: Self::load_debug_schemas(chip, manifest),
            // Filled by `record_external_devices` below — the one home for it.
            external_device_decls: Vec::new(),
            semihost: SemihostState::new(),
            nvic: None,
            observers: Vec::new(),
            config: crate::SimulationConfig::default(),
            // The board's clock beats the chip's rated one: the NUCLEO-L476RG
            // never configures the PLL, so it really does run its 80 MHz part
            // at the 4 MHz MSI reset rate and says so in its manifest.
            cpu_hz: manifest.cpu_hz.unwrap_or(chip.cpu_hz),
            riscv_profile: crate::cpu::RiscVCoreProfile::for_chip(chip),
            riscv_clint: crate::cpu::riscv::Rv32Clint::for_chip(chip),
            riscv_plic: crate::cpu::riscv::Rv32Clint::plic_for_chip(chip),
            riscv_pfic: crate::cpu::qingke_pfic::QingKePfic::for_chip(chip),
            bit_band_enabled: Self::chip_has_bit_band(chip),
            armv6m: Self::chip_is_armv6m(chip),
            armv8m_baseline: Self::chip_is_armv8m_baseline(chip),
            reset_vector_offset: manifest_reset_vector_offset(manifest)?
                .unwrap_or(chip.reset_vector_offset),
            c6_flash_size: crate::boot::esp32c6_rom::flash_size_override(chip, manifest)?,
            flash_boot_alias: chip.flash_boot_alias,
            atomic_register_aliases: chip.atomic_register_aliases,
            rp2350_dcp: chip
                .coprocessors
                .contains(&labwired_config::CortexMCoprocessor::Rp2350Dcp)
                .then(Box::default),
            rp2350_gpioc: chip
                .coprocessors
                .contains(&labwired_config::CortexMCoprocessor::Rp2350Gpioc),
            // The bus adds offsets with wrapping_add, including negative NS translations.
            ns_alias_offset: chip.ns_alias_offset.map(|offset| offset as u64),
            mem_aliases,
            pending_cpu_irqs: [0; 2],
            dport_idx: None,
            esp32c3_io_mux_idx: None,
            esp32c3_gpio_idx: None,
            rp2040_io_bank0_idx: None,
            rp2040_sio_idx: None,
            pad_control_links: Vec::new(),
            rtc_io_link: None,
            pad_claim_links: Default::default(),
            pin_port_ids: Vec::new(),
            shared_pads: Default::default(),
            rcc_idx: None,
            clock_gating_bypass: false,
            fault_unclocked: std::collections::HashMap::new(),
            peripheral_ranges: Vec::new(),
            legacy_tick_indices: Vec::new(),
            bus_tick_indices: Vec::new(),
            scheduler_driver_indices: Vec::new(),
            irq_input_receiver_indices: Vec::new(),
            exti_line_driver_indices: Vec::new(),
            matrix_source_scratch: Vec::new(),
            peripheral_hint: Cell::new(None),
            last_route: Cell::new(None),
            prev_route: Cell::new(None),
            last_gap: Cell::new(None),
            extra_mem_gap: Cell::new(None),
            last_gpio_in: None,
            gpio_port_idx: None,
            current_cycle: 0,
            cycle_clock: crate::CycleClock::default(),
            pending_schedule: Vec::new(),
            parked_level_events: Vec::new(),
            freerunning_timer_poll_mmio: Cell::new(0),
            timer_poll_carry: Cell::new(0),
            timer_poll_sites: Cell::new([None; 8]),
            side_effecting_mmio: Cell::new(0),
            batch_stop: Default::default(),
            memory_reads: Cell::new(0),
            memory_writes: Cell::new(0),
            peripheral_accesses: Cell::new(0),
            poll_streak: Cell::new((u32::MAX, 0, 0, 0)),
            legacy_walk_disabled: false,
            legacy_walk_pinned_on: false,
            max_peripheral_tick_interval: manifest.max_peripheral_tick_interval,
            legacy_tick_candidate_mask: Vec::new(),
            legacy_tick_peer_write_indices: Vec::new(),
            resident_tick_interval_override: None,
            gpio_devices: Vec::new(),
            gpio_devices_borrowed: false,
            physical_pad_watchers_dirty: false,
            device_pin_pads: Vec::new(),
            device_output_observers: Vec::new(),
            device_open_drain_nets: Default::default(),
            observed: Vec::new(),
            motors: Vec::new(),
            live_numeric: None,
            ina219_senses: Vec::new(),
            motor_cycle_anchor: 0,
            servo_sample_due: u64::MAX,
            external_mechanical_frontier: None,
            external_mechanical_inputs: Vec::new(),
            analog_inputs: Vec::new(),
            analog_muxes: Vec::new(),
            spi_cs_watches: Vec::new(),
            can_diagnostic_testers: Vec::new(),
            can_uds_testers: Vec::new(),
            can_log_players: Vec::new(),
            can_bridges: Vec::new(),
            irq_fabric: InterruptFabric::default(),
            esp32s3_irq_audit: None,
            esp32c3_sensitive_idx: None,
            esp32c3_pms: None,
            pms_write_bypass: false,
            esp32c3_pms_armed: false,
            flash_models_ops: false,
            gpio_edge_observers: false,
            timer_capture_wired: false,
            wire_inputs_live: false,
            pad_watch_live: false,
            resident_scheduling_disabled: false,
            flash_error_flags_idx: None,
            u5_program_gate_idx: None,
            nrf52_nvmc_idx: None,
            flash_store_owner_idx: None,
            samd51_nvmctrl_idx: None,
            bus_trace: bus_trace::new_log(),
            logic_tap: crate::logic_capture::LogicTap::new(),
            pin_map: std::collections::HashMap::new(),
            analog_pin_map: std::collections::HashMap::new(),
            io_voltage_v: None,
            gpio_input_thresholds: None,
            reset_input: crate::reset_input::ResetInputState::default(),
            supply: crate::power::SupplySupervisor::default(),
            supply_domains: Default::default(),
        };
        bus.record_external_devices(manifest);

        // Authoritative pin map (silicon truth) — resolution prefers this over the
        // label-letter parse; see routing::resolve_pin_odr.
        for (label, loc) in &chip.pins {
            bus.pin_map
                .insert(label.to_ascii_uppercase(), (loc.gpio.clone(), loc.bit));
        }
        bus.attach_chip_analog_pins(chip);
        bus.attach_chip_io_levels(chip);
        bus.supply = crate::power::SupplySupervisor::new(chip.supply_monitor.clone());

        let merged_peripherals = merged_peripheral_configs(chip, manifest);

        // External-device ids already attached by a chip-specific I²C path
        // (the `i2c` / Espressif I²C arms below). The generic external-device
        // loop must NOT re-process these — otherwise a device that the bus
        // loader correctly attached as an I²C slave would also fall through to
        // the generic `_ =>` arm and emit a spurious "Unsupported external
        // device" WARN (it is supported — just by a path that ran first).
        let mut attached_i2c_ext_ids: std::collections::HashSet<&str> =
            std::collections::HashSet::new();

        // I²C bus-switch topology. `external_devices[].connection` may name
        // another external device's id instead of a controller — that is how a
        // slave is placed behind a TCA9548A, the only way several devices with
        // the same fixed address can share one bus. Validate the whole shape up
        // front (this runs for EVERY family, since every peripheral factory is
        // invoked from this loop) so a mis-wired switch is a loud error rather
        // than a device that quietly answers nothing.
        //
        // Every device behind a switch is marked attached here: it is wired as
        // part of its parent by `build_i2c_tree`, and letting it also reach the
        // generic attach loop below would put a second copy straight on the
        // controller — on the wrong bus segment, ahead of the switch.
        let mux_children = crate::peripherals::components::validate_i2c_mux_topology(manifest)?;
        attached_i2c_ext_ids.extend(mux_children.iter().copied());

        // SRAMCAN is shared by the controllers on this chip only.
        let mut can_ram =
            std::collections::HashMap::<String, crate::peripherals::fdcan::h7::MessageRam>::new();
        for p_cfg in &merged_peripherals {
            let canonical_type = Self::canonical_peripheral_type(&p_cfg.r#type);
            if canonical_type != p_cfg.r#type.to_ascii_lowercase() {
                tracing::debug!(
                    "Canonicalized peripheral type '{}' -> '{}' for id '{}'",
                    p_cfg.r#type,
                    canonical_type,
                    p_cfg.id
                );
            }

            // Out-of-tree chip plugins get first claim on every peripheral
            // type: `None` from all of them falls through to the in-tree
            // factories, `Some(Err)` aborts the build (a plugin that recognises
            // its own type but fails to build it must not be masked by the
            // unknown-type stub fallback below).
            let plugin_dev: Option<Box<dyn Peripheral>> = plugins
                .iter()
                .find_map(|plugin| {
                    plugin.try_build_peripheral(
                        &crate::plugin::PeripheralBuildCtx {
                            canonical_type: &canonical_type,
                            manifest,
                            bus_trace: &bus.bus_trace,
                            chip_map: crate::peripherals::chip_map::ChipMap::new(
                                &merged_peripherals,
                            ),
                        },
                        p_cfg,
                    )
                })
                .transpose()
                .with_context(|| {
                    format!(
                        "chip plugin failed to build peripheral '{}' (type '{}')",
                        p_cfg.id, p_cfg.r#type
                    )
                })?;

            // Per-family factories own their peripheral arms in their own modules,
            // so this central match stops growing (and shrinks as families migrate
            // out). Try them first; unmigrated families fall through to the match.
            let family_dev = plugin_dev
                .or_else(|| crate::peripherals::esp32s3::factory::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32c2::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32c3::factory::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32c6::factory::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32s31::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32c5::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32c61::try_build(&canonical_type, p_cfg))
                // C5/C61 have richer board GPIO adapters for the I2C matrix
                // routes used by their sensor profiles. Keep the shared
                // data/enable/input-only heads as a later fallback.
                .or_else(|| crate::peripherals::esp32_gpio_head::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32h2::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp32p4::try_build(&canonical_type, p_cfg))
                // ESP32-classic was missing from this chain. Its factory has
                // always existed with all 14 `esp32_*` types, but only the
                // Xtensa builder called it, so a plain `from_config` bus --
                // the path a system manifest takes -- could not construct an
                // ESP32 peripheral at all. Declaring `uart1` in esp32.yaml
                // therefore failed the build outright with "no register
                // layout modelled yet", when the model was sitting right
                // there. That guard was doing its job: refusing to map an
                // ESP32 UART onto an STM32 layout is exactly right, and the
                // fix it asks for ("add a dedicated model") was to call the
                // model that already existed.
                .or_else(|| crate::peripherals::esp32::factory::try_build(&canonical_type, p_cfg))
                .or_else(|| crate::peripherals::esp8266::try_build(&canonical_type, p_cfg))
                .or_else(|| {
                    crate::peripherals::nrf52::factory::try_build(
                        &canonical_type,
                        p_cfg,
                        manifest,
                        &bus.bus_trace,
                        crate::peripherals::chip_map::ChipMap::new(&merged_peripherals),
                    )
                })
                .or_else(|| {
                    crate::peripherals::nrf54l::factory::try_build(
                        &canonical_type,
                        p_cfg,
                        manifest,
                        &bus.bus_trace,
                    )
                });
            if let Some(dev) = family_dev {
                // The nRF52 serial-instance mux (SPIM0/TWIM0) attaches all
                // external devices connected to the shared MMIO window itself,
                // so mark them here so the kit registry pass below does not
                // try to attach them a second time (which would fail because
                // Nrf52SerialInstance is not an I2c/Esp32c3I2c).
                //
                // The standalone TWIM model does the same thing in its own
                // factory arm and needs the same bookkeeping. Without it a
                // device on a TWIM bus is attached twice when its type is in
                // the kit registry (mpu6050), and emits a bogus "Unsupported
                // external device" WARN when it is not (max30102, cap1188,
                // drv2605) — despite having been attached correctly. Found
                // while bringing up the nRF54L15 smart-ring system.
                if canonical_type == "nrf52_serial_instance"
                    || canonical_type == "nrf52840_twim"
                    || canonical_type == "nrf52_twim"
                    || canonical_type == "nrf54l_twim"
                {
                    for ext in &manifest.external_devices {
                        if ext.connection != p_cfg.id {
                            continue;
                        }
                        // Kits are attached by the universal pass after the
                        // controller is on the bus (nRF factories skip kit
                        // types in their own loop). Only mark factory-only
                        // residue as already attached.
                        if crate::peripherals::kit::registry::lookup(&ext.r#type).is_some() {
                            continue;
                        }
                        // Only suppress the kit pass when the family factory
                        // actually can build this type. Kit-only devices were
                        // previously marked attached even when the factory
                        // warned "unknown device type" and skipped them —
                        // leaving the bus empty (matrix L3 nRF ANACK on INA219).
                        let factory_handles =
                            crate::peripherals::components::build_external_i2c_device(
                                &ext.r#type,
                                &ext.id,
                                &ext.config,
                            )
                            .is_some();
                        if factory_handles {
                            attached_i2c_ext_ids.insert(ext.id.as_str());
                        }
                    }
                }
                bus.push_peripheral(p_cfg, dev)?;
                continue;
            }
            // Cross-vendor / generic peripherals (fallible: size + profile parsing).
            if canonical_type == "fdcan_ram" {
                let ram = can_ram.entry(p_cfg.id.clone()).or_default().clone();
                bus.push_peripheral(p_cfg, Box::new(ram))?;
                continue;
            }
            if canonical_type == "fdcan" {
                if let Some(id) = p_cfg.config.get("message_ram").and_then(|v| v.as_str()) {
                    anyhow::ensure!(
                        merged_peripherals
                            .iter()
                            .any(|other| other.id == id && other.r#type == "fdcan_ram"),
                        "missing FDCAN message RAM {id}"
                    );
                    let ram = can_ram.entry(id.to_owned()).or_default().clone();
                    let it1 = p_cfg
                        .config
                        .get("irq_line1")
                        .and_then(|v| v.as_u64())
                        .context("missing FDCAN line 1 IRQ")?;
                    bus.push_peripheral(
                        p_cfg,
                        Box::new(crate::peripherals::fdcan::Fdcan::new_h7(
                            ram,
                            u32::try_from(it1)?,
                        )),
                    )?;
                    continue;
                }
            }
            if let Some(dev) = crate::peripherals::generic_factory::try_build(
                &canonical_type,
                p_cfg,
                manifest,
                &bus.bus_trace,
            )? {
                bus.push_peripheral(p_cfg, dev)?;
                continue;
            }

            // I²C controllers that carry external slaves. Build the controller,
            // REGISTER it, then attach every wired slave through the single bus
            // choke point `attach_i2c_slave`, which wraps each device into the
            // shared bus trace. There is no per-controller `set_bus_trace` and no
            // inline wrapping — a family that reaches the bus this way cannot be
            // silently untraced (the ESP32-C3 blind-bus bug that motivated this).
            if matches!(
                canonical_type.as_str(),
                "i2c"
                    | "stm32f1_i2c"
                    | "stm32f2_i2c"
                    | "stm32f4_i2c"
                    | "stm32f7_i2c"
                    | "efm32ggi2ccontroller"
                    | "esp32c3_i2c"
                    | "esp32c5_i2c"
                    | "esp32c61_i2c"
                    | "imxrt_lpi2c"
            ) {
                let controller: Box<dyn Peripheral> = if canonical_type == "imxrt_lpi2c" {
                    // i.MX RT LPI2C master; `clock_hz` is its functional clock.
                    let clk = p_cfg
                        .config
                        .get("clock_hz")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(crate::peripherals::imxrt::lpi2c::DEFAULT_LPI2C_CLK_HZ);
                    Box::new(crate::peripherals::imxrt::lpi2c::ImxrtLpi2c::new(clk))
                } else if canonical_type == "esp32c5_i2c" {
                    let src = p_cfg
                        .irq
                        .unwrap_or(crate::peripherals::esp32c3::i2c::C5_I2C0_INTR_SOURCE_ID);
                    Box::new(
                        crate::peripherals::esp32c3::i2c::Esp32c3I2c::with_cpu_clock_and_intr(
                            240_000_000,
                            src,
                        ),
                    )
                } else if canonical_type == "esp32c61_i2c" {
                    // C61's I2C command-list register head matches the C3/C5
                    // engine; the source and HP-core pacing are C61-specific.
                    let src = p_cfg.irq.unwrap_or(45);
                    Box::new(
                        crate::peripherals::esp32c3::i2c::Esp32c3I2c::with_cpu_clock_and_intr(
                            160_000_000,
                            src,
                        ),
                    )
                } else if canonical_type == "esp32c3_i2c" {
                    // ESP32-C3/C6 behavioral I²C0 controller (command-list
                    // engine); both RISC-V chips reach it through this config
                    // loader rather than a hand-wired system builder. The
                    // interrupt-matrix source differs per chip (C3 I2C_EXT0=29,
                    // C6 I2C_EXT0=50), so the descriptor's `irq:` wins and the
                    // C3's yaml (no `irq:` key) keeps its historical default.
                    let src = p_cfg
                        .irq
                        .unwrap_or(crate::peripherals::esp32c3::i2c::I2C0_INTR_SOURCE_ID);
                    Box::new(crate::peripherals::esp32c3::i2c::Esp32c3I2c::with_intr_source(src))
                } else {
                    let layout: crate::peripherals::i2c::I2cRegisterLayout =
                        Self::parse_profile_or_default(p_cfg, "I2C")?;
                    let mut ctl = crate::peripherals::i2c::I2c::new_with_layout(layout);
                    // Optional ERROR-line vector. STM32 splits I2C into two NVIC
                    // lines: EVENT (the peripheral's `irq:`) and ERROR. AF/BERR/
                    // ARLO/OVR raise ERROR, and an interrupt-mode HAL only learns
                    // an address was NACKed via that handler, so a chip that
                    // declares only the EVENT vector makes every NACK look like a
                    // 100 ms timeout to real firmware.
                    if let Some(err_irq) = p_cfg.config.get("irq_error").and_then(|v| v.as_u64()) {
                        ctl.set_error_irq(err_irq as u32);
                    }
                    // Which datasheet AF map routes SCL/SDA (`pad_map: stm32g0`).
                    if let Some(pad_map) = p_cfg.config.get("pad_map").and_then(|v| v.as_str()) {
                        ctl.set_pad_map(pad_map)?;
                    }
                    Box::new(ctl)
                };
                bus.push_peripheral(p_cfg, controller)?;
                for ext in &manifest.external_devices {
                    if ext.connection != p_cfg.id {
                        continue;
                    }
                    // Types the universal pass (parts → kit registry →
                    // declarative) claims attach THERE, not via the legacy
                    // factory — otherwise a type living in both (aht20,
                    // bme280, …) would resolve factory-first here and
                    // kit-first on the Xtensa path: same manifest, different
                    // model per chip family.
                    if crate::peripherals::kit::registry::lookup(&ext.r#type).is_some()
                        || super::declarative_device::lookup(&ext.r#type)?.is_some()
                        || super::part_pack::lookup(manifest, &ext.r#type)?.is_some()
                    {
                        continue;
                    }
                    // `build_i2c_tree`, not the bare factory: when `ext` is a
                    // bus switch this also builds every device wired behind it
                    // and buckets them onto its channels, so what reaches the
                    // attach choke point below is ONE assembled unit — the
                    // switch — exactly as on the board.
                    match crate::peripherals::components::build_i2c_tree(manifest, ext)? {
                        Some(device) => {
                            tracing::info!(
                                "i2c attach: '{}' (type={}) -> '{}'",
                                ext.id,
                                ext.r#type,
                                p_cfg.id
                            );
                            bus.attach_i2c_slave_with_route(&p_cfg.id, device, Some(&ext.route))?;
                            attached_i2c_ext_ids.insert(ext.id.as_str());
                        }
                        None => {
                            // Devices migrated to the PeripheralKit contract are
                            // attached by the kit pass below; their absence here
                            // is expected. Only warn for types no path handles.
                            if crate::peripherals::kit::registry::lookup(&ext.r#type).is_none() {
                                tracing::warn!(
                                    "i2c attach skipped: unknown device type '{}' for external id '{}' on bus '{}'",
                                    ext.r#type,
                                    ext.id,
                                    p_cfg.id
                                );
                            }
                        }
                    }
                }
                continue;
            }

            // Remaining: the YAML descriptor loaders (declarative / strict_ir) and
            // the unknown-type stub fallback.
            let dev: Box<dyn Peripheral> = match canonical_type.as_str() {
                "uart" | "stm32_uart" | "stm32f1_uart" | "stm32f2_uart" | "stm32f4_uart"
                | "stm32f7_usart" | "stm32h5_usart" | "efm32_uart" | "nxp_lpuart" | "ns16550"
                | "pl011" | "gaislerapbuart" => {
                    let layout = Self::uart_layout_for(p_cfg)?;
                    // CR3 writable mask is a per-part delta on the shared F1 map:
                    // F1 implements [10:0] (0x07FF), F4 adds bit 11 ONEBIT (0x0FFF).
                    // YAML: `config: { cr3_mask: 0xFFF }`; default F1.
                    let cr3_mask: u32 = p_cfg
                        .config
                        .get("cr3_mask")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32)
                        .unwrap_or(0x0000_07FF);
                    let full = p_cfg
                        .config
                        .get("full_featured")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let stm32_lpuart = p_cfg
                        .config
                        .get("stm32_lpuart")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let u5_features = p_cfg
                        .config
                        .get("u5_features")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mut uart =
                        crate::peripherals::uart::Uart::new_with_layout_cr3(layout, cr3_mask)
                            .set_full_featured(full)
                            .set_stm32_lpuart(stm32_lpuart)
                            .set_u5_features(u5_features);
                    // AVR: `cpu_console: false` marks a USART the CPU does not
                    // write to its console (the mega's USART1..3); its window
                    // then carries the host TX capture itself.
                    if matches!(layout, crate::peripherals::uart::UartRegisterLayout::Avr)
                        && p_cfg.config.get("cpu_console").and_then(|v| v.as_bool()) == Some(false)
                    {
                        uart = uart.with_avr_host_sink(true);
                    }
                    // Renesas SCI_B and classic SCI: `elc_event` is the
                    // channel's RXI event (TXI/TEI follow); the events reach
                    // the NVIC through the RA ICU. `clock_hz` is the rate the
                    // guest believes its cycles run at and `baud` the line
                    // rate, which time the TDRE/TEND edges. Without
                    // `elc_event` the SCI is polled.
                    // On a Renesas RX `rxi_vector` takes its place: the
                    // RXI ICU vector (TXI/TEI follow), latched by the core's
                    // ICU without an event link.
                    let get = |k: &str| p_cfg.config.get(k).and_then(|v| v.as_u64());
                    let sci_clock =
                        get("clock_hz").unwrap_or(manifest.cpu_hz.unwrap_or(chip.cpu_hz));
                    let sci_baud = get("baud").unwrap_or(115_200);
                    if let Some(event) = get("elc_event") {
                        uart = uart.set_sci_events(event as u32, sci_clock, sci_baud);
                    } else if let Some(vector) = get("rxi_vector") {
                        uart = uart.set_sci_vectors(vector as u32, sci_clock, sci_baud);
                    }
                    // Which datasheet pad table routes TX (`pad_map: wch_x035`).
                    if let Some(pad_map) = p_cfg.config.get("pad_map").and_then(|v| v.as_str()) {
                        uart = uart.set_pad_map(pad_map)?;
                    }
                    if matches!(layout, crate::peripherals::uart::UartRegisterLayout::Custom) {
                        // Vendor-neutral YAML map. `tx_offset` is required;
                        // status/rx/ready/enable keys are optional. The status
                        // window is opt-in: omit `status_offset` for TX-only
                        // maps (no default [0,4) window that would collide with
                        // `tx_offset: 0`).
                        // Custom maps do not model TX/TC IRQ enables — see
                        // `UartRegisterLayout::Custom` docs.
                        let peri_size = match &p_cfg.size {
                            Some(size) => parse_size(size).with_context(|| {
                                format!("invalid size for UART peripheral '{}'", p_cfg.id)
                            })?,
                            None => 0x1000,
                        };
                        let tx = p_cfg
                            .config
                            .get("tx_offset")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Peripheral '{}' with profile 'custom' requires config.tx_offset (TX data register offset)",
                                    p_cfg.id
                                )
                            })?;
                        let status_opt = p_cfg.config.get("status_offset").and_then(|v| v.as_u64());
                        let rx = p_cfg
                            .config
                            .get("rx_offset")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(tx);
                        let status_idle = p_cfg
                            .config
                            .get("status_idle")
                            .or_else(|| p_cfg.config.get("status_ready"))
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32)
                            .unwrap_or(0);
                        // status_width only applies when status_offset is set.
                        // With no status window, width is 0 so reads never hit it.
                        let status_width = if status_opt.is_some() {
                            let w = p_cfg
                                .config
                                .get("status_width")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(4);
                            if w == 0 || w > 4 {
                                anyhow::bail!(
                                    "Peripheral '{}': config.status_width must be 1..=4 bytes (got {})",
                                    p_cfg.id,
                                    w
                                );
                            }
                            w
                        } else {
                            0
                        };
                        let status = status_opt.unwrap_or(0);
                        let rx_present_set = p_cfg
                            .config
                            .get("rx_present_set")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32)
                            .unwrap_or(0);
                        let rx_present_clear = p_cfg
                            .config
                            .get("rx_present_clear")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32)
                            .unwrap_or(0);
                        let enable = p_cfg
                            .config
                            .get("enable_offset")
                            .and_then(|v| v.as_u64())
                            .map(|en_off| {
                                let en_mask = p_cfg
                                    .config
                                    .get("enable_mask")
                                    .and_then(|v| v.as_u64())
                                    .map(|n| n as u32)
                                    .unwrap_or(1);
                                (en_off, en_mask)
                            });

                        // Bounds: every accessed byte must lie in [0, peri_size).
                        let require_in_window = |name: &str,
                                                 off: u64,
                                                 width: u64|
                         -> anyhow::Result<()> {
                            let end = off.checked_add(width).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Peripheral '{}': {} offset {:#x} + width {:#x} overflows",
                                    p_cfg.id,
                                    name,
                                    off,
                                    width
                                )
                            })?;
                            if end > peri_size {
                                anyhow::bail!(
                                    "Peripheral '{}': {} range [{:#x}, {:#x}) exceeds peripheral size {:#x}",
                                    p_cfg.id,
                                    name,
                                    off,
                                    end,
                                    peri_size
                                );
                            }
                            Ok(())
                        };
                        if status_opt.is_some() {
                            require_in_window("status", status, status_width)?;
                        }
                        require_in_window("tx", tx, 1)?;
                        require_in_window("rx", rx, 1)?;
                        if let Some((en_off, _)) = enable {
                            require_in_window("enable", en_off, 4)?;
                        }

                        // Reject overlapping status / tx / rx / enable windows.
                        // Status is only in the set when status_offset was set.
                        let ranges: Vec<(&str, u64, u64)> = {
                            let mut v = Vec::new();
                            if status_opt.is_some() {
                                v.push(("status", status, status_width));
                            }
                            v.push(("tx", tx, 1));
                            v.push(("rx", rx, 1));
                            if let Some((en_off, _)) = enable {
                                v.push(("enable", en_off, 4));
                            }
                            v
                        };
                        for i in 0..ranges.len() {
                            for j in (i + 1)..ranges.len() {
                                let (na, a0, aw) = ranges[i];
                                let (nb, b0, bw) = ranges[j];
                                let a1 = a0 + aw;
                                let b1 = b0 + bw;
                                // tx and rx may share the same data register.
                                if (na == "tx" && nb == "rx" || na == "rx" && nb == "tx")
                                    && a0 == b0
                                    && aw == bw
                                {
                                    continue;
                                }
                                if a0 < b1 && b0 < a1 {
                                    anyhow::bail!(
                                        "Peripheral '{}': custom UART {} range [{:#x}, {:#x}) overlaps {} range [{:#x}, {:#x})",
                                        p_cfg.id,
                                        na,
                                        a0,
                                        a1,
                                        nb,
                                        b0,
                                        b1
                                    );
                                }
                            }
                        }

                        uart = uart.with_custom_map(crate::peripherals::uart::UartRegMap {
                            status,
                            tx,
                            rx,
                            cr3: u64::MAX,
                            cr1: None,
                            txeie_mask: 0,
                            tcie_mask: 0,
                            status_width,
                            status_idle,
                            rx_present_set,
                            rx_present_clear,
                        });
                        if let Some((en_off, en_mask)) = enable {
                            uart = uart.with_enable_gate(en_off, en_mask);
                        }
                    }
                    Box::new(uart)
                }
                "gpio" | "stm32_gpioport" | "stm32f4_gpio" | "efmgpioport" | "imxrt_gpio" => {
                    // Deterministic, type-driven layout resolution. The bare
                    // vendor-neutral `gpio` type MUST name a profile; it is never
                    // silently defaulted onto STM32F1 (which would move the ODR
                    // offset and blank a display's D/C line — the KW41Z LCD bug).
                    let layout: GpioRegisterLayout = Self::gpio_layout_for(p_cfg)?;
                    // Optional `reg_offset`: the window's offset inside the
                    // family register map (the SVD `addressBlock.offset`).
                    // nRF53/nRF54 GPIO ports declare 0x500, because Nordic
                    // bases those at OUT rather than at the block start and
                    // two ports are only 0x300 apart — see
                    // `GpioPort::window_offset`.
                    let window_offset: u64 = p_cfg
                        .config
                        .get("reg_offset")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    // Optional package-specific pin counts cap GPIO families whose
                    // registers are wider than the bonded pads. Writes to absent
                    // pins are discarded and pad access rejects them.
                    let port = if layout == GpioRegisterLayout::Efr32s2
                        && p_cfg.config.contains_key("num_pins")
                    {
                        let num_pins = p_cfg
                            .config
                            .get("num_pins")
                            .and_then(|v| v.as_u64())
                            .filter(|n| (1..=16).contains(n))
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "GPIO peripheral '{}': efr32s2 `num_pins` must be in 1..=16",
                                    p_cfg.id
                                )
                            })? as u8;
                        crate::peripherals::gpio::GpioPort::new_efr32s2(num_pins)
                            .with_window_offset(window_offset)
                    } else if layout == GpioRegisterLayout::Nrf52
                        || layout == GpioRegisterLayout::Nrf54l
                    {
                        // nRF52/54 ports use this for widths such as nRF52840 P1 = 16.
                        let num_pins: u32 = p_cfg
                            .config
                            .get("num_pins")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32)
                            .unwrap_or(32);
                        let port = if layout == GpioRegisterLayout::Nrf54l {
                            crate::peripherals::gpio::GpioPort::new_nrf54l(num_pins)
                        } else {
                            crate::peripherals::gpio::GpioPort::new_nrf52(num_pins)
                        };
                        port.with_window_offset(window_offset)
                    } else if layout == GpioRegisterLayout::Stm32V2
                        && p_cfg.config.contains_key("reset_moder")
                    {
                        // Per-port silicon reset values (MODER/OSPEEDR/PUPDR)
                        // supplied by the chip yaml; missing keys default to 0.
                        let cfg_u32 = |key: &str| -> u32 {
                            p_cfg
                                .config
                                .get(key)
                                .and_then(|v| v.as_u64())
                                .map(|n| n as u32)
                                .unwrap_or(0)
                        };
                        crate::peripherals::gpio::GpioPort::new_stm32v2_with_resets_and_seccfgr(
                            cfg_u32("reset_moder"),
                            cfg_u32("reset_ospeedr"),
                            cfg_u32("reset_pupdr"),
                            cfg_u32("reset_seccfgr"),
                        )
                        .with_window_offset(window_offset)
                    } else if layout == GpioRegisterLayout::Cmsdk
                        && p_cfg.config.contains_key("reset_altfunc")
                    {
                        // CMSDK ports whose pads reset to their peripheral
                        // function (ALTFUNC reset value from the chip yaml).
                        let reset = p_cfg
                            .config
                            .get("reset_altfunc")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "GPIO peripheral '{}': `reset_altfunc` must be an integer",
                                    p_cfg.id
                                )
                            })?;
                        crate::peripherals::gpio::GpioPort::new_cmsdk(reset as u32)
                            .with_window_offset(window_offset)
                    } else {
                        crate::peripherals::gpio::GpioPort::new_with_layout(layout)
                            .with_window_offset(window_offset)
                    };
                    let port = if p_cfg
                        .config
                        .get("reset_registers")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        anyhow::ensure!(
                            layout == GpioRegisterLayout::Stm32V2,
                            "GPIO '{}': reset_registers currently requires the common V2 subset",
                            p_cfg.id
                        );
                        port.with_v2_register_reset()
                    } else {
                        port
                    };
                    // RA4/RA6 PORT: 16-bit PCNTRn aliases with the halves
                    // swapped (FSP R7FA6M5BH.h; see `RaPortGpio`).
                    let port = if p_cfg
                        .config
                        .get("swapped_half_aliases")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        if layout != crate::peripherals::gpio::GpioRegisterLayout::RaPort {
                            anyhow::bail!(
                                "GPIO peripheral '{}': `swapped_half_aliases` applies to \
                                 ra_port only",
                                p_cfg.id
                            );
                        }
                        port.with_ra_swapped_half_aliases()
                    } else {
                        port
                    };
                    // Optional `pad_control`: the id of the block that keeps
                    // this port's pulls (Kinetis PORTx, RA PFS, i.MX RT
                    // IOMUXC). See `crate::pins::PadControl`.
                    match Self::gpio_pad_control_for(p_cfg, layout)? {
                        Some((block, control)) => Box::new(port.with_pad_control(block, control)),
                        None => Box::new(port),
                    }
                }
                // ESP32-C3 behavioral GP-SPI2 controller (CPU/W-buffer
                // transaction engine). Same Espressif GP-SPI IP family as the
                // S3; the C3 chip yaml selects this type for `spi2`. The
                // descriptor `irq` overrides the default intr-matrix source
                // (GP-SPI2 = 19 on the C3).
                "esp32c3_spi" => {
                    let src = p_cfg
                        .irq
                        .unwrap_or(crate::peripherals::esp32c3::spi::SPI2_INTR_SOURCE_ID);
                    Box::new(crate::peripherals::esp32c3::spi::Esp32c3Spi::new(src))
                }
                // ESP32-C3 behavioral SAR ADC controller (one-shot conversion
                // engine). Drives a channel-dependent result + DONE handshake
                // for the IDF `adc_oneshot` flow; the C3 chip yaml selects this
                // type for `apb_saradc`.
                "esp32c3_apb_saradc" => {
                    let src = p_cfg.irq.unwrap_or(
                        crate::peripherals::esp32c3::apb_saradc::APB_SARADC_INTR_SOURCE_ID,
                    );
                    let mut adc =
                        crate::peripherals::esp32c3::apb_saradc::Esp32c3ApbSarAdc::new(src);
                    if let Some(value) = p_cfg.config.get("adc_full_scale_mv") {
                        let full_scale_mv: [u16; 4] = serde_yaml::from_value(value.clone())
                            .ok()
                            .filter(|mv: &[u16; 4]| !mv.contains(&0))
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Peripheral '{}': 'adc_full_scale_mv' must be four non-zero \
                                     millivolt values (attenuation 0..3)",
                                    p_cfg.id
                                )
                            })?;
                        adc.set_full_scale_mv(full_scale_mv);
                    }
                    Box::new(adc)
                }
                // ESP32-C3 behavioral LEDC (LED PWM) controller. Drives the
                // four low-speed timers as live up-counters that advance with
                // elapsed cycles and latch LSTIMERx_OVF on wrap; the C3 chip
                // yaml selects this type for `ledc`. The descriptor `irq`
                // overrides the default intr-matrix source (LEDC = 23).
                "esp32c3_ledc" => {
                    let src = p_cfg
                        .irq
                        .unwrap_or(crate::peripherals::esp32c3::ledc::LEDC_INTR_SOURCE_ID);
                    Box::new(crate::peripherals::esp32c3::ledc::Esp32c3Ledc::new(src))
                }
                // Nordic peripherals — register-surface models cross-validated
                // by hw-oracle::nrf52_onboarding_diff. See peripherals/nrf52/.
                // TWIM (I²C master with EasyDMA) — nRF52840 PS §6.31.
                // `nrf52840_i2c` is the canonical chip-YAML type; `nrf52840_twim`
                // and `nrf52_twim` are also accepted so firmware configs that
                // name it more precisely still resolve here.
                // ESP32-family Timer Group (TIMG0/TIMG1) — the same IP block is
                // used by the classic ESP32, S3, and C3.  All share the register
                // layout: T0CONFIG=0x00, T0LO=0x04, T0HI=0x08, T0UPDATE=0x0C.
                // Wiring via this type string gives C3 (RISC-V, from_config path)
                // the same live counter that the Xtensa chips get via their
                // hard-wired system builders.
                "factory_image" => {
                    let Some(bytes) = region_images.get(&p_cfg.id) else {
                        continue;
                    };
                    let size = parse_size(
                        p_cfg
                            .size
                            .as_deref()
                            .context("factory_image requires size")?,
                    )?;
                    anyhow::ensure!(
                        size > 0 && bytes.len() as u64 == size,
                        "{} requires {size} factory bytes, got {}",
                        p_cfg.id,
                        bytes.len()
                    );
                    Box::new(FactoryImage(bytes.clone()))
                }
                "declarative" => {
                    let descriptor_path = p_cfg
                        .config
                        .get("path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Field 'path' is required in 'config' for declarative peripheral '{}'",
                                p_cfg.id
                            )
                        })?;

                    // Prefer the descriptor embedded in the binary (wasm32 has no
                    // std::fs); fall back to the filesystem for native builds and
                    // any path not embedded.
                    let desc = if let Some(embedded) =
                        super::embedded_descriptors::lookup(descriptor_path)
                    {
                        labwired_config::PeripheralDescriptor::from_yaml(embedded).with_context(
                            || {
                                format!(
                                    "Failed to parse embedded declarative descriptor for '{}' ('{}')",
                                    p_cfg.id, descriptor_path
                                )
                            },
                        )?
                    } else {
                        let resolved_path =
                            Self::resolve_peripheral_path(manifest, descriptor_path);
                        labwired_config::PeripheralDescriptor::from_file(&resolved_path).with_context(
                            || {
                                format!(
                                    "Failed to load declarative descriptor for '{}' from '{}' (resolved to '{}')",
                                    p_cfg.id,
                                    descriptor_path,
                                    resolved_path.display()
                                )
                            },
                        )?
                    };

                    let mut peripheral =
                        crate::peripherals::declarative::GenericPeripheral::new(desc);
                    // Optional `reset_overrides: { REG_ID: value }`. A generated
                    // SVD descriptor carries the SVD reset value; NVM-backed
                    // windows (e.g. nRF UICR) power up at their erased state
                    // instead. An unknown register id is a config error.
                    if let Some(overrides) = p_cfg.config.get("reset_overrides") {
                        let map = overrides.as_mapping().ok_or_else(|| {
                            anyhow::anyhow!(
                                "'reset_overrides' for declarative peripheral '{}' must be a mapping",
                                p_cfg.id
                            )
                        })?;
                        for (reg, value) in map {
                            let reg = reg.as_str().ok_or_else(|| {
                                anyhow::anyhow!(
                                    "'reset_overrides' key for '{}' must be a register id",
                                    p_cfg.id
                                )
                            })?;
                            let value = value
                                .as_u64()
                                .and_then(|v| u32::try_from(v).ok())
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "'reset_overrides.{}' for '{}' must be a 32-bit integer",
                                        reg,
                                        p_cfg.id
                                    )
                                })?;
                            if !peripheral.force_register_value(reg, value) {
                                anyhow::bail!(
                                    "'reset_overrides' for '{}' names unknown register '{}'",
                                    p_cfg.id,
                                    reg
                                );
                            }
                        }
                    }
                    Box::new(peripheral)
                }
                "strict_ir" => {
                    let descriptor_path = p_cfg
                        .config
                        .get("path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Field 'path' is required in 'config' for strict_ir peripheral '{}'",
                                p_cfg.id
                            )
                        })?;

                    let resolved_path = Self::resolve_peripheral_path(manifest, descriptor_path);
                    let content = std::fs::read_to_string(&resolved_path).with_context(|| {
                        format!(
                            "Failed to read IR file '{}' (resolved to '{}')",
                            descriptor_path,
                            resolved_path.display()
                        )
                    })?;
                    let ir_peripheral = match serde_json::from_str::<labwired_ir::IrPeripheral>(
                        &content,
                    ) {
                        Ok(peripheral) => peripheral,
                        Err(peripheral_err) => {
                            let device: labwired_ir::IrDevice = serde_json::from_str(&content)
                                .with_context(|| {
                                    format!(
                                        "Failed to parse Strict IR from {} as IrPeripheral ({}) or IrDevice",
                                        resolved_path.display(),
                                        peripheral_err
                                    )
                                })?;

                            if let Some(peripheral) = device.peripherals.get(&p_cfg.id) {
                                peripheral.clone()
                            } else if device.peripherals.len() == 1 {
                                device
                                    .peripherals
                                    .into_values()
                                    .next()
                                    .expect("len() checked above")
                            } else {
                                let available = device
                                    .peripherals
                                    .keys()
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                return Err(anyhow::anyhow!(
                                    "Strict IR '{}' contains multiple peripherals [{}]; no match for id '{}'",
                                    resolved_path.display(),
                                    available,
                                    p_cfg.id
                                ));
                            }
                        }
                    };

                    let desc: labwired_config::PeripheralDescriptor = ir_peripheral.into();

                    Box::new(crate::peripherals::declarative::GenericPeripheral::new(
                        desc,
                    ))
                }
                "strict_ir_internal" => {
                    let val = p_cfg.config.get("internal_ir_peripheral").ok_or_else(|| {
                        anyhow::anyhow!("Missing internal_ir_peripheral config for converted IR")
                    })?;
                    // Convert yaml Value (which was serde_yaml::to_value(p)) back to IrPeripheral
                    let ir_peripheral: labwired_ir::IrPeripheral =
                        serde_yaml::from_value(val.clone())?;
                    let desc: labwired_config::PeripheralDescriptor = ir_peripheral.into();

                    Box::new(crate::peripherals::declarative::GenericPeripheral::new(
                        desc,
                    ))
                }
                // No model, no descriptor, no plugin claimed it. This used to
                // install a zero-filled stub for ANY type, which is the one
                // outcome this product cannot ship: firmware talks to the
                // address, reads back zeros, and the run reports success while
                // having modelled nothing.
                //
                // So an unrecognised type now FAILS THE LOAD. The only
                // exceptions are the types measured as already reaching this
                // arm in the shipped configs, each with a written reason in
                // `known_stubs.rs` — see that file for the rules and the exit.
                other => {
                    // Census (measurement only; a no-op unless `silent-census`
                    // is compiled in) — recorded BEFORE the allowlist decides,
                    // so it keeps counting exactly what it counted when this
                    // arm stubbed unconditionally. The histogram is what makes
                    // the allowlist shrinkable: it says which entries are
                    // actually reached, not just which ones are declared.
                    crate::census::record_stub(&p_cfg.r#type);
                    match super::known_stubs::known_stub_reason(other) {
                        Some(reason) => {
                            tracing::debug!(
                                "peripheral '{}' (type '{}') resolves to a zero stub; \
                             allowlisted: {}",
                                p_cfg.id,
                                p_cfg.r#type,
                                reason
                            );
                            Box::new(crate::peripherals::stub::StubPeripheral::new(0x00))
                        }
                        None => {
                            return Err(anyhow::anyhow!(
                                "unknown peripheral type '{}' for peripheral '{}' in chip '{}' \
                             (chip file '{}'): this engine has no model for it, no plugin \
                             claimed it{}, and it is not on the known-stub allowlist. \
                             Refusing to answer it with a zero-filled stub — firmware would \
                             read zeros from silicon that was never modelled and the run \
                             would still report success. Fix it one of three ways: model the \
                             peripheral, describe it with `type: declarative` and a \
                             descriptor `path`, or — if answering zeros really is right — \
                             declare `type: stub` in the chip YAML (or add '{}' to \
                             KNOWN_STUBBED_PERIPHERAL_TYPES in \
                             crates/core/src/bus/known_stubs.rs with a written reason).",
                                p_cfg.r#type,
                                p_cfg.id,
                                chip.name,
                                manifest.chip,
                                if plugins.is_empty() {
                                    String::new()
                                } else {
                                    format!(" (of {} loaded plugin(s))", plugins.len())
                                },
                                other,
                            ));
                        }
                    }
                }
            };

            bus.push_peripheral(p_cfg, dev)?;
        }

        // Bus-trace wiring is no longer a per-peripheral property: the shared
        // trace is applied at the single attach choke point (`attach_i2c_slave`
        // / `attach_spi_device`), so there is nothing to wire here.
        for ext in &manifest.external_devices {
            // Already attached as an I²C slave by a chip-specific i2c path
            // (the `i2c` / `esp32c3_i2c` arms above). Don't let it fall through
            // to the generic arms — it is handled, so re-processing it here
            // would emit a spurious "Unsupported external device" WARN.
            if attached_i2c_ext_ids.contains(ext.id.as_str()) {
                continue;
            }
            // The canonical universal pass (parts → kit registry →
            // declarative descriptors) — one shared implementation, see
            // `bus::external_devices`. Anything it doesn't claim falls
            // through to the hand-written arms below.
            if matches!(
                super::external_devices::attach_external_device_universal(&mut bus, manifest, ext)?,
                super::external_devices::UniversalResolution::Attached
            ) {
                continue;
            }
            // Residual product attach arms are gone — kits / declarative / parts
            // claim every supported external above. History of migrations:
            // ili9341, sensors, neo6m, bg770a, iolink-master, SPI displays,
            // hc-sr04/dht22/rotary/keypad declarative, neopixel/servo/motors
            // kits, CAN testers (`CAN_*_KIT`). Nothing left here but fail-loud.
            // A green run with a silently missing device proves nothing.
            return Err(super::external_devices::unsupported_external_device_error(
                &format!("from_config (connection '{}')", ext.connection),
                ext,
            ));
        }

        bus.rebuild_peripheral_ranges();
        // Buttons/switches declared in `board_io` become bus-resident stimulus
        // devices. They are the one input family the canvas emits WITHOUT an
        // external_devices entry (a passive contact needs no device block), so
        // without this pass a button on the canvas is inert in a headless run:
        // it drives no pin and exposes no `pressed` channel, and every stimulus
        // naming it is rejected as an unknown channel. The contact is anchored
        // to the registered GPIO's base address.
        bus.attach_board_io_buttons(manifest)?;
        // ESP32-C3: share IO_MUX pad controls with GPIO so an Arduino
        // `INPUT_PULLUP` changes the floating input level. No-op for every
        // other chip.
        bus.wire_esp32c3_pad_controls();
        // Same for the ESP32-S3. (The S3's IO_MUX is registered by the coded
        // `configure_xtensa_esp32s3` path rather than the chip yaml, which
        // wires it there too; this keeps the declarative path honest if the
        // peripheral is ever declared.)
        bus.wire_esp32s3_pad_controls();
        bus.wire_esp32_pad_controls();
        bus.wire_shared_adc_banks();
        // ESP32-C3/C5: share the I²C0 bit engine's live SDA/SCL line levels
        // with the GPIO model so matrix-routed pads carry the real waveform.
        // No-op for every other chip.
        bus.wire_esp32c3_i2c_pads();
        // ESP32-P4 HP I2C0 uses GPIO-matrix selectors 68/69 on GPIO7/8.
        // Share those pad selections with the command-list engine so attached
        // devices only acknowledge the route configured by firmware.
        bus.wire_esp32p4_i2c_pads();
        // And GP-SPI2's SCK/MOSI/CS plus each UART's TX, so those buses are
        // measurable on the C3 too rather than reading as a flat line. MISO/RX
        // are deliberately unbound — nothing drives them.
        bus.wire_esp32c3_spi_pads();
        bus.wire_esp32c3_uart_pads();
        // …and the C3's six LEDC outputs (signals 45..50; 0..5 on the C6).
        bus.wire_esp32c3_ledc_pads();
        // Same for the S3's I²C0, whose pads reach GPIO through the S3 output
        // matrix rather than an AF nibble.
        bus.wire_esp32s3_i2c_pads();
        // …and the S3's GP-SPI2 / UART TX, whose matrix indices are 101/103/110
        // and 12/15/18 — neither the C3's nor the classic part's.
        bus.wire_esp32s3_spi_pads();
        bus.wire_esp32s3_uart_pads();
        // …and its eight LEDC outputs (signals 73..80).
        bus.wire_esp32s3_ledc_pads();
        // Same for classic ESP32 (LX6), whose matrix indices are 29/30 —
        // neither the C3's 53/54 nor the S3's 89/90.
        bus.wire_esp32_i2c_pads();
        // …and the classic part's VSPI (SPI3) and UART TX. VSPI's 63/65/68
        // happen to be the C3's FSPI numbers and are NOT SPI signals on the S3;
        // the UART indices 14/17/198 are the classic part's alone.
        bus.wire_esp32_spi_pads();
        bus.wire_esp32_uart_pads();
        // …and its LEDC outputs (signals 71..86).
        bus.wire_esp32_ledc_pads();
        // Matrix output wires published through capabilities (S2 RMT).
        bus.wire_matrix_output_lines();
        // RP2040: bind I²C wires to the pads IO_BANK0's FUNCSEL can route them to.
        bus.wire_rp2040_i2c_pads();
        // Same for the RP2040 UARTs' TX/RX, so serial output is a waveform on
        // the routed pad and not just console text. This pass also pairs the
        // SIO with IO_BANK0 for the GPIO interrupt.
        bus.wire_rp2040_uart_pads();
        // And the RP2040 SPI controllers' SCK/MOSI/CSn, so a probe on an SPI pad
        // measures the shifted bytes rather than the SIO output latch. MISO is
        // deliberately unrouted — nothing drives it.
        bus.wire_rp2040_spi_pads();
        // And the PWM slices' A/B outputs, so analogWrite reaches its pad.
        bus.wire_rp2040_pwm_pads();
        // And the PIO blocks' pin outputs (NeoPixel / ws2812 programs).
        bus.wire_rp2040_pio_pads();
        // STM32: share each classic/FIFO SPI bit engine's live SCK/MOSI/MISO
        // line levels with the STM32 GPIO ports so AF-routed pads carry the
        // real waveform. No-op for every other chip.
        bus.wire_stm32_spi_pads();
        // Same for each STM32 I²C controller's SCL/SDA, so that bus is
        // measurable too rather than reading as a flat line.
        bus.wire_stm32_i2c_pads();
        // And each USART's TX/RX, so serial output is a waveform on the routed
        // AF pad rather than the idle GPIO latch.
        bus.wire_stm32_uart_pads();
        // And the other direction: pads that feed a timer's input-capture
        // stage (TIMx_CHn), so an external edge latches CCRx at its cycle.
        bus.wire_stm32_timer_capture_pads();
        // And the timers' channel OUTPUTS (F1): a PWM / output-compare channel
        // drives its AF pad, so `analogWrite` is a waveform on the pin.
        bus.wire_stm32_timer_output_pads();
        // SAMD51 TC waveform outputs onto their PMUX-E pads (samd51_tc only).
        bus.wire_samd51_tc_output_pads();
        // SAMD21 TCC WO[x] onto their PMUX-E/F pads (samd21_tcc only).
        bus.wire_samd21_tcc_output_pads();
        // RA GPT GTIOCnA/B onto the pads the chip YAML names (PSEL 00011).
        bus.wire_ra_gpt_output_pads();
        // Board wires from an analog output (a DAC pin) to an ADC input.
        bus.wire_analog_links();
        // nRF52: bind every TWIM/SPIM/UARTE wire to every pad its PSEL can
        // name. Unlike the four above this is not a datasheet AF table — the
        // pad has no function register on this family, so the peripherals
        // publish which pin they claim and the port reads it. No-op for every
        // other chip.
        bus.wire_nrf52_pads();
        // EFR32 Series 2: same shape as the Nordic pass above and for the same
        // reason — the pad has no function register, so `GPIO_TIMERROUTE` names
        // the pin and the port reads that claim. This is what makes
        // `analogWrite` reach a pad. No-op for every other chip.
        bus.wire_efr32_timer_pads();
        // Resolve declared per-peripheral RCC clock-gates now that every
        // peripheral (incl. the RCC, needed to map reg-name → offset) is on the
        // bus. Peripherals without a `clock:` field stay ungated.
        bus.resolve_clock_gates(&merged_peripherals)?;
        bus.resolve_clock_selects(&merged_peripherals)?;
        bus.install_motor_models(manifest)?;
        // Walk-deletion decision (only consulted under the `event-scheduler`
        // feature; the legacy build always walks, so this is inert there).
        //
        //   Some(true)  → force deleted (hand opt-in / escape hatch)
        //   Some(false) → pin the walk ON, overriding auto-derivation
        //   None        → auto-derive: delete iff EVERY walk-capable peripheral
        //                 is currently inactive.
        //
        // The auto-derivation is deliberately conservative — see
        // `derive_walk_deletable`. It only fires when deleting the walk is
        // safe for the current state; dynamic models restore the walk when
        // later MMIO/GPIO activity makes them active. A hand
        // `walk_deleted: true` stays honored for configs whose byte-identity is
        // firmware-specific (the firmware never arms the timers/ADC/DMA the chip
        // descriptor instantiates) and thus not config-derivable.
        bus.legacy_walk_pinned_on = manifest.walk_deleted == Some(false);
        bus.legacy_walk_disabled = match manifest.walk_deleted {
            Some(explicit) => explicit,
            None => bus.derive_walk_deletable(),
        };

        // One bind API only: attach_lab_air. Single-board CLI mints a private
        // lab air here so MQTT/CSQ work without a browser. Multi-node World and
        // the playground rebind via attach_lab_air with a *shared* air (same
        // method — deliberate replace of the private fabric, not double-bind).
        if bus.has_cellular_modem() {
            let node = if manifest.name.is_empty() {
                "lab"
            } else {
                manifest.name.as_str()
            };
            bus.attach_private_lab_air(node);
        }

        // The backup domain is write-protected until the power controller's
        // DBP bit is set: the U5 RCC BDCR (PWR_DBPR.DBP) and the F1 BKP data
        // registers (PWR_CR.DBP). The bus is the only place that knows the
        // models, so one shared flag links them. PWR is bound last so the
        // flag starts at its DBP reset value.
        if let Some(pwr_i) = bus.find_peripheral_index_by_name("pwr") {
            let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            for name in ["rcc", "bkp"] {
                if let Some(i) = bus.find_peripheral_index_by_name(name) {
                    bus.peripherals[i]
                        .dev
                        .bind_backup_domain_write_enable(flag.clone());
                }
            }
            bus.peripherals[pwr_i]
                .dev
                .bind_backup_domain_write_enable(flag);
        }

        if let Some(data) = s31_data {
            let start = crate::boot::esp32s31_rom::STACK_TOP as u64;
            anyhow::ensure!(
                bus.ram.load_from_segment(&crate::memory::Segment {
                    start_addr: start,
                    data
                }),
                "invalid S31 RAM window"
            );
        }
        Ok(bus)
    }

    /// Materialise every `board_io` button/switch input as a declarative
    /// bus-resident contact.
    ///
    /// `board_io` is the canvas compiler's existing output for passive contacts
    /// — it already carries the owning GPIO peripheral, the pin index, and the
    /// `active_high` polarity derived from which rail the other terminal is
    /// wired to. Reading it here rather than inventing a second declaration
    /// keeps ONE source of truth for "there is a button on this pin".
    ///
    /// Only `signal: input` bindings attach: a `kind: button` emitted as an
    /// output is not a contact the firmware samples. A binding naming a
    /// peripheral that is not registered is skipped with a warning rather than
    /// failing the build — the rest of the system still runs, the button simply
    /// stays undrivable.
    ///
    /// The button is anchored to its GPIO by that peripheral's BASE address, not
    /// by an input-register address: the level is applied through the owning
    /// peripheral's `set_gpio_input`, which every GPIO model implements, so this
    /// works for a per-port register model (STM32, Nordic, Kinetis) and a single
    /// GPIO-matrix model (ESP32/C3/S3) alike.
    ///
    /// `pub(crate)` because the Xtensa families build their peripheral bank in
    /// Rust and never run `from_config`'s loop — `attach_esp32_external_devices`
    /// is their manifest seam and calls this pass itself, so a canvas button is
    /// attached by ONE implementation on every chip family.
    pub(crate) fn attach_board_io_buttons(
        &mut self,
        manifest: &SystemManifest,
    ) -> anyhow::Result<()> {
        use crate::peripherals::gpio::GpioMode;
        use labwired_config::{BoardIoKind, BoardIoSignal, DeviceDescriptor, ExternalDevice};

        let mut bindings = manifest
            .board_io
            .iter()
            .filter(|binding| {
                binding.kind == BoardIoKind::Button && binding.signal == BoardIoSignal::Input
            })
            .peekable();
        if bindings.peek().is_none() {
            return Ok(());
        }
        let desc = DeviceDescriptor::embedded("pushbutton")?
            .context("missing embedded pushbutton descriptor")?;
        super::declarative_device::validate_descriptor(&desc)?;
        for binding in bindings {
            let Some(idx) = self.find_peripheral_index_by_name(&binding.peripheral) else {
                tracing::warn!(
                    "board_io button '{}' names unregistered peripheral '{}'; \
                     the button will not be drivable",
                    binding.id,
                    binding.peripheral
                );
                continue;
            };
            let anchor = self.peripherals[idx].base;
            let placement = ExternalDevice {
                id: binding.id.clone(),
                r#type: desc.r#type.clone(),
                connection: "gpio".into(),
                channel: None,
                route: Default::default(),
                config: [
                    ("pin".into(), serde_yaml::Value::from(binding.pin)),
                    (
                        "active_high".into(),
                        serde_yaml::Value::from(binding.active_high),
                    ),
                ]
                .into(),
            };
            let mut device = self.build_gpio_device(&placement, &desc, |pin| {
                pin.parse().ok().map(|bit| (anchor, bit))
            })?;
            // A board_io contact answers exactly ONE stimulus channel, the one
            // the canvas stamped on the binding. The descriptor declares the
            // whole closed vocabulary (`pressed`, `obstacle`, `field`, ...) so a
            // single model serves every sensor-shaped contact, but exposing all
            // of them here would make a plain button drivable as an obstacle
            // sensor. Absent means `pressed`; an unknown name falls back to
            // `pressed` with a warning instead of failing the whole board.
            use crate::sim_input::SimInput;
            let wanted = binding.channel.as_deref().unwrap_or("pressed");
            let channel = if device
                .input_channels()
                .iter()
                .any(|declared| declared.key == wanted)
            {
                wanted
            } else {
                tracing::warn!(
                    "board_io button '{}' names channel '{wanted}', which the contact does not \
                     declare; falling back to 'pressed'",
                    binding.id
                );
                "pressed"
            };
            device = device.with_exposed_inputs(&[channel])?;

            // Settle the released level NOW, before the firmware's first sample:
            // an active-low button whose pin is left at the input register's
            // reset value of 0 reads as a press that is never released, so a
            // sketch waiting on the button fires immediately at boot.
            //
            // Then PROVE the GPIO model accepted the outside level. The generic
            // initializer delivers the descriptor's startup drive and fails when
            // the model refuses it, so its `Ok` is the acceptance proof; it never
            // names a pin role, and a descriptor that renames its output keeps
            // working. An analog reset pin correctly reads zero from IDR, so keep
            // the button attached when the model accepts its drive even though
            // firmware must first select digital input mode to observe it. A
            // model that cannot accept an external level still drops the button.
            let level = !binding.active_high;
            let now = self.current_cycle;
            let init_error = device.initialize(self, now).err();
            let accepted = init_error.is_none();
            let reads_back = self.peripherals[idx].dev.read_gpio_input(binding.pin) == Some(level);
            let waits_for_digital_mode = self.peripherals[idx]
                .dev
                .gpio_routing(binding.pin)
                .is_some_and(|route| route.mode == GpioMode::Analog);
            let landed = accepted && (reads_back || waits_for_digital_mode);
            if !landed {
                let cause = match &init_error {
                    Some(err) => format!(" The model rejected its startup drive: {err:#}"),
                    None => String::new(),
                };
                tracing::warn!(
                    "board_io button '{}' on '{}' pin {}: this GPIO model does not reflect an \
                     externally driven input level, so the button is not attached and cannot \
                     be driven by a stimulus.{cause}",
                    binding.id,
                    binding.peripheral,
                    binding.pin
                );
                continue;
            }
            self.gpio_devices.push(Box::new(device));
        }
        Ok(())
    }

    /// Install a GPIO edge observer on supported ESP32-family GPIO models.
    ///
    /// Public so kits (`Transport::GpioGroup`) and hand arms share one choke
    /// point — the same path `AttachCtx::install_gpio_observer` uses.
    /// Returns whether an observer-capable GPIO block took it.
    pub fn install_gpio_observer<T>(bus: &mut SystemBus, observer: std::sync::Arc<T>) -> bool
    where
        T: crate::peripherals::device::GpioObserver + 'static,
    {
        let observer: std::sync::Arc<dyn crate::peripherals::device::GpioObserver> = observer;
        if let Some(idx) = bus.find_peripheral_index_by_name("gpio") {
            if bus.peripherals[idx]
                .dev
                .register_esp_gpio_observer(observer.clone())
            {
                return true;
            }
        }
        // STM32 has one GPIO peripheral per port. STEP/DIR observers watch
        // the actual output latch transitions (including atomic BSRR writes).
        let mut installed = false;
        for port in b'A'..=b'P' {
            let name = format!("gpio{}", (port as char).to_ascii_lowercase());
            let Some(idx) = bus.find_peripheral_index_by_name(&name) else {
                continue;
            };
            let clock = bus.cycle_clock.clone();
            installed |= bus.peripherals[idx].dev.register_stm32_gpio_observer(
                port - b'A',
                observer.clone(),
                clock,
            );
        }
        installed
    }

    #[allow(dead_code)] // residual GPIO helpers kept for CAN/tester arms that may re-use them
    fn gpio_from_config(
        ext: &labwired_config::ExternalDevice,
        key: &str,
        alt_key: &str,
        default: &str,
    ) -> anyhow::Result<u8> {
        let label = ext
            .config
            .get(key)
            .or_else(|| ext.config.get(alt_key))
            .and_then(|v| v.as_str())
            .unwrap_or(default);
        Self::parse_esp32s3_gpio_pin(label)
            .or_else(|| Self::parse_esp32_gpio_pin(label))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{}: pin '{}' (config {}/{}) is not a parseable GPIO",
                    ext.id,
                    label,
                    key,
                    alt_key
                )
            })
    }

    #[allow(dead_code)]
    fn optional_gpio_from_config(
        ext: &labwired_config::ExternalDevice,
        key: &str,
        alt_key: &str,
    ) -> Option<u8> {
        let label = ext
            .config
            .get(key)
            .or_else(|| ext.config.get(alt_key))
            .and_then(|v| v.as_str())?;
        Self::parse_esp32s3_gpio_pin(label).or_else(|| Self::parse_esp32_gpio_pin(label))
    }
}

#[cfg(test)]
mod manifest_peripheral_merge_tests {
    use super::*;

    /// A manifest entry with the chip's `type` patches it; one with another
    /// `type` replaces the model and inherits neither `config` nor `irq`.
    #[test]
    fn a_different_type_replaces_the_model_and_drops_the_chip_config() {
        let chip: ChipDescriptor = serde_yaml::from_str(
            r#"
name: "test-merge"
arch: "arm"
flash: { base: 0x0, size: "1KB" }
ram: { base: 0x20000000, size: "1KB" }
peripherals:
  - { id: "sercom1", type: "sam_sercom_usart", base_address: 0x42000C00, size: "64B", irq: 10 }
  - id: "sercom4"
    type: "sam_sercom_spi"
    base_address: 0x42001800
    size: "64B"
    config: { sck_bit: 11, dopo: 1 }
"#,
        )
        .expect("parse chip");
        let manifest: SystemManifest = serde_yaml::from_str(
            r#"
name: "test-merge-system"
chip: "test-merge"
peripherals:
  - { id: "sercom1", type: "sam_sercom_spi", base_address: 0, config: { sck_bit: 17 } }
  - { id: "sercom4", type: "sam_sercom_spi", base_address: 0, config: { dopo: 0 } }
"#,
        )
        .expect("parse manifest");
        let merged = merged_peripheral_configs(&chip, &manifest);
        let by_id = |id: &str| merged.iter().find(|p| p.id == id).unwrap();

        let sercom1 = by_id("sercom1");
        assert_eq!(sercom1.r#type, "sam_sercom_spi");
        assert_eq!(sercom1.base_address, 0x42000C00, "window kept");
        assert_eq!(sercom1.irq, None, "the IRQ went with the old model");
        assert_eq!(sercom1.config.len(), 1);
        assert_eq!(sercom1.config["sck_bit"].as_u64(), Some(17));

        let sercom4 = by_id("sercom4");
        assert_eq!(
            sercom4.config["sck_bit"].as_u64(),
            Some(11),
            "same type merges"
        );
        assert_eq!(sercom4.config["dopo"].as_u64(), Some(0));
    }
}

#[cfg(test)]
mod manifest_memory_override_tests {
    use super::*;

    fn manifest(overrides: &str) -> SystemManifest {
        serde_yaml::from_str(&format!(
            "name: t\nchip: nrf52840\nmemory_overrides: {overrides}\n"
        ))
        .expect("parse manifest")
    }

    /// The board's vector-table offset replaces the chip's and must be a
    /// number. A key the engine does not read changes nothing.
    #[test]
    fn reset_vector_offset_is_the_one_key_read_and_must_parse() {
        let offset = |o: &str| manifest_reset_vector_offset(&manifest(o));
        assert_eq!(offset("{}").unwrap(), None);
        assert_eq!(
            offset("{ reset_vector_offset: \"0x10000\" }").unwrap(),
            Some(0x10000)
        );
        assert_eq!(
            offset("{ reset_vector_offset: \"8_192\" }").unwrap(),
            Some(8192)
        );
        assert_eq!(offset("{ flash: \"2MB\" }").unwrap(), None);
        assert_eq!(
            offset("{ flash: \"2MB\", reset_vector_offset: \"0x4000\" }").unwrap(),
            Some(0x4000)
        );
        assert!(offset("{ reset_vector_offset: \"top\" }").is_err());
    }
}

#[cfg(test)]
mod image_env_region_tests {
    use super::*;

    /// A nonzero-based `image_env` region with no loadable image must still be
    /// installed (zero-filled) so a later filler — `inject_rom_regions` on the
    /// wasm/browser fast-start path — has a slot to copy the ROM blobs into.
    /// Only a region based at address 0 (the RP2040 bootrom, which would shadow
    /// the Cortex-M flash boot alias) is dropped when empty.
    ///
    /// Regression for the browser "C3 flash fast-start: chip YAML declares no
    /// IROM region at 0x40000000" failure: with no filesystem to preload from,
    /// `from_config` used to drop the C3 IROM window entirely, leaving
    /// `inject_rom_regions` nothing to fill.
    #[test]
    fn empty_image_env_region_kept_unless_based_at_zero() {
        // `LABWIRED_TEST_MISSING_ROM` has no default image path and is never
        // set, so both regions below fail to load an image — exactly the
        // wasm/browser condition — without touching any real env var or file.
        let chip_yaml = r#"
name: "test-image-env"
arch: "riscv"
flash:
  base: 0x42000000
  size: "1KB"
ram:
  base: 0x3FC80000
  size: "1KB"
memory_regions:
  - name: "irom"
    base: 0x40000000
    size: "1KB"
    image_env: "LABWIRED_TEST_MISSING_ROM"
  - name: "bootrom_at_zero"
    base: 0x0
    size: "1KB"
    image_env: "LABWIRED_TEST_MISSING_ROM"
peripherals: []
"#;
        let manifest_yaml = r#"
name: "test-image-env-system"
chip: "test-image-env"
"#;
        let chip: ChipDescriptor = serde_yaml::from_str(chip_yaml).expect("parse chip");
        let manifest: SystemManifest = serde_yaml::from_str(manifest_yaml).expect("parse manifest");

        // Guard the hermeticity assumption: if some ambient env ever defines
        // this name, the test would silently stop exercising the empty path.
        assert!(
            std::env::var("LABWIRED_TEST_MISSING_ROM").is_err(),
            "test env var must be unset for this regression to be meaningful"
        );

        let bus = SystemBus::from_config(&chip, &manifest).expect("build bus");

        assert!(
            bus.extra_mem.iter().any(|m| m.base_addr == 0x4000_0000),
            "nonzero-based empty image_env region must be installed so \
             inject_rom_regions can fill it (was dropped → browser IROM error)"
        );
        assert!(
            !bus.extra_mem.iter().any(|m| m.base_addr == 0),
            "empty image_env region based at 0 must be dropped so it can't \
             shadow the flash boot alias"
        );
    }

    /// A supplied region image is how a runtime with no filesystem (the
    /// browser) fills a ROM window. The base-0 case is the one that matters:
    /// without an image the RP2040's `bootrom` region is DROPPED, so the pico-sdk
    /// `rom_func_lookup` read the flash alias instead of the ROM's tables.
    #[test]
    fn supplied_region_image_fills_an_image_env_region_even_at_zero() {
        let chip_yaml = r#"
name: "test-region-images"
arch: "arm"
flash:
  base: 0x10000000
  size: "1KB"
ram:
  base: 0x20000000
  size: "1KB"
memory_regions:
  - name: "bootrom"
    base: 0x0
    size: "1KB"
    image_env: "LABWIRED_TEST_MISSING_ROM"
  - name: "scratch"
    base: 0x30000000
    size: "1KB"
peripherals: []
"#;
        let manifest: SystemManifest =
            serde_yaml::from_str("name: \"t\"\nchip: \"test-region-images\"\n").expect("manifest");
        let chip: ChipDescriptor = serde_yaml::from_str(chip_yaml).expect("parse chip");
        assert!(std::env::var("LABWIRED_TEST_MISSING_ROM").is_err());

        let mut images = std::collections::HashMap::new();
        images.insert("bootrom".to_string(), vec![0xA5, 0x5A, 0x01, 0x02]);
        // Not an image_env region: a name match must NOT write into it.
        images.insert("scratch".to_string(), vec![0xFF; 4]);
        let bus = SystemBus::from_config_with_region_images(&chip, &manifest, &[], &images)
            .expect("build bus");

        let rom = bus
            .extra_mem
            .iter()
            .find(|m| m.base_addr == 0)
            .expect("a supplied image keeps the base-0 image_env region");
        assert_eq!(&rom.data[..4], &[0xA5, 0x5A, 0x01, 0x02]);
        let scratch = bus
            .extra_mem
            .iter()
            .find(|m| m.base_addr == 0x3000_0000)
            .expect("scratch");
        assert_eq!(
            &scratch.data[..4],
            &[0, 0, 0, 0],
            "only image_env regions take an image"
        );

        // And the plain entry point is unchanged: no image, region dropped.
        let bare = SystemBus::from_config(&chip, &manifest).expect("bare bus");
        assert!(!bare.extra_mem.iter().any(|m| m.base_addr == 0));
    }
}

#[cfg(test)]
mod custom_uart_map_tests {
    use super::*;

    fn chip_with_custom_uart(extra_config: &str, size: &str) -> (ChipDescriptor, SystemManifest) {
        let chip_yaml = format!(
            r#"
name: "test-custom-uart"
arch: "arm"
flash:
  base: 0x08000000
  size: "1KB"
ram:
  base: 0x20000000
  size: "1KB"
peripherals:
  - id: "uart0"
    type: "uart"
    base_address: 0x4000C000
    size: "{size}"
    config:
      profile: custom
{extra}
"#,
            size = size,
            extra = extra_config,
        );
        let chip: ChipDescriptor = serde_yaml::from_str(&chip_yaml).expect("parse chip");
        let manifest: SystemManifest =
            serde_yaml::from_str("name: \"t\"\nchip: \"test-custom-uart\"\n").expect("manifest");
        (chip, manifest)
    }

    #[test]
    fn custom_uart_rejects_status_width_over_four() {
        let (chip, manifest) = chip_with_custom_uart(
            "      tx_offset: 0x14\n      status_offset: 0x10\n      status_width: 8\n",
            "4KB",
        );
        let err = match SystemBus::from_config(&chip, &manifest) {
            Ok(_) => panic!("expected rejection"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("status_width") && err.contains("1..=4"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn custom_uart_rejects_offset_past_peripheral_size() {
        let (chip, manifest) =
            chip_with_custom_uart("      tx_offset: 0x200\n      status_offset: 0x10\n", "256");
        let err = match SystemBus::from_config(&chip, &manifest) {
            Ok(_) => panic!("expected rejection"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("exceeds peripheral size") || err.contains("tx range"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn custom_uart_rejects_overlapping_status_and_tx() {
        let (chip, manifest) = chip_with_custom_uart(
            "      tx_offset: 0x11\n      status_offset: 0x10\n      status_width: 4\n",
            "4KB",
        );
        let err = match SystemBus::from_config(&chip, &manifest) {
            Ok(_) => panic!("expected rejection"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("overlaps"), "unexpected error: {err}");
    }

    #[test]
    fn custom_uart_accepts_valid_map() {
        let (chip, manifest) = chip_with_custom_uart(
            "      tx_offset: 0x14\n      rx_offset: 0x18\n      status_offset: 0x10\n      status_width: 4\n      status_idle: 0x01\n",
            "4KB",
        );
        SystemBus::from_config(&chip, &manifest).expect("valid custom map must build");
    }

    #[test]
    fn custom_uart_accepts_tx_at_zero_without_status() {
        // Status window is opt-in. A TX-only map with tx_offset: 0 must not be
        // rejected by a default status window at [0, 4).
        let (chip, manifest) = chip_with_custom_uart("      tx_offset: 0\n", "4KB");
        SystemBus::from_config(&chip, &manifest)
            .expect("tx_offset 0 with no status_offset must build");
    }
}
