// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! One place that turns (chip, system, firmware) into a runnable machine.
//!
//! A [`crate::world::World`] node and a single-chip run are the same thing —
//! a chip, its system manifest, and an image to execute. Before this module the
//! two were built by different code, and only the Cortex-M half had a
//! multi-node path, so a world of ESP32 or RISC-V nodes was rejected outright
//! even though the engine can run every one of those chips on its own.
//!
//! Everything here is construction only: no stepping, no run loop, no policy.
//! That keeps it callable from the CLI, the hosted runner, and the browser
//! without dragging any of their orchestration along.

use crate::system::arch_policy::{elf_arch, machine_family, MachineFamily};
use crate::world::MachineTrait;
use crate::Machine;
use anyhow::Context;
use labwired_config::{ChipDescriptor, SystemManifest};

/// The image a node executes.
///
/// The distinction is not cosmetic: an ELF is loaded into memory and the CPU
/// starts at its entry point, whereas a flash image is placed *behind the flash
/// controller* so the chip's genuine mask ROM finds and loads it exactly as
/// silicon does. Modelling both keeps ESP32 nodes on the faithful boot path
/// instead of a fast-boot shortcut.
pub enum NodeFirmware {
    /// Raw ELF bytes. Parsed per-architecture — the Xtensa boot path needs the
    /// original bytes, not a pre-digested image.
    Elf(Vec<u8>),
    /// A flash image (`bootloader@0x0` + partition table + app) for ROM boot.
    FlashImage(Vec<u8>),
}

impl NodeFirmware {
    /// Classify bytes read from disk. ELF magic is the discriminator, so a
    /// node declares `firmware: <path>` and the right boot path follows from
    /// the file itself — no second manifest field to keep in sync.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        if bytes.starts_with(&[0x7f, b'E', b'L', b'F']) {
            NodeFirmware::Elf(bytes)
        } else {
            NodeFirmware::FlashImage(bytes)
        }
    }

    /// Read and classify a firmware file.
    pub fn from_file(path: &std::path::Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("read firmware {path:?}"))?;
        Ok(Self::from_bytes(bytes))
    }
}

/// Build one runnable machine from a chip descriptor, its system manifest, and
/// a firmware image.
///
/// `id` is used only to attribute errors to the node that caused them; a
/// single-chip caller can pass any label.
///
/// The returned machine has been reset and is ready to step. Wiring that
/// belongs to the *environment* rather than the chip — cross-links, capture
/// sinks, stdout prefixes — is deliberately left to the caller, so a node built
/// here behaves identically whether it runs alone or in a world.
pub fn build_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    build_node_with_plugins(id, chip, system, firmware, &[])
}

/// [`build_node`] with out-of-tree chip plugins: each peripheral type is
/// offered to `plugins` before the in-tree factories when the node's bus is
/// built.
pub fn build_node_with_plugins(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    build_node_in_fab(id, chip, system, firmware, plugins, None)
}

/// [`build_node_with_plugins`] whose dice take their factory identity (the
/// eFuse MAC, hence the BLE address) from `fab` instead of the process-wide
/// allocator. A world passes its own, so the same world built twice in one
/// process gives its nodes the same addresses — a BLE transcript then
/// replays byte for byte.
pub fn build_node_in_fab(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
    fab: Option<&crate::system::efuse::FactoryMacAllocator>,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    build_node_with_options(
        id,
        chip,
        system,
        firmware,
        &NodeBuildOptions {
            plugins,
            fab,
            ..NodeBuildOptions::default()
        },
    )
}

/// A node's boot profile: a named, opt-in departure from the faithful boot,
/// spelled the same as a test script's `inputs.profile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeProfile {
    /// The classic-ESP32 Arduino fast boot: the ELF's entry is entered
    /// directly and the shared `install_arduino_esp32_profile` seeds the boot
    /// state the skipped ROM would have left and installs its flash thunks —
    /// the path `labwired test` takes for `profile: arduino-esp32` and the
    /// debugger takes for an Arduino sketch. An Arduino-ESP32 sketch ELF does
    /// not reach `setup()` on a classic ESP32 without it.
    ArduinoEsp32,
}

impl NodeProfile {
    /// Parse a manifest's `profile:` string.
    pub fn parse(name: &str) -> anyhow::Result<Self> {
        if name == labwired_config::NODE_PROFILE_ARDUINO_ESP32 {
            Ok(Self::ArduinoEsp32)
        } else {
            anyhow::bail!(
                "unknown node profile '{name}'; the only node profile is '{}'",
                labwired_config::NODE_PROFILE_ARDUINO_ESP32
            )
        }
    }
}

/// Everything a node build takes beyond (chip, system, firmware).
#[derive(Default)]
pub struct NodeBuildOptions<'a> {
    /// Out-of-tree chip plugins, offered each peripheral type first.
    pub plugins: &'a [&'a dyn crate::plugin::ChipPlugin],
    /// The world's eFuse fab; `None` takes the process-wide allocator.
    pub fab: Option<&'a crate::system::efuse::FactoryMacAllocator>,
    /// Named binary blobs, under the names the single-chip engine takes them
    /// (`crate::system::builder::BlobMap`): `esp32c3_irom` / `esp32c3_drom` and
    /// `esp32s3_irom` / `esp32s3_drom` for the mask ROMs. A node whose blobs
    /// carry no ROM falls back to the provisioned one (a registered image, env
    /// pins, the installed toolchain or — native only — the vendored copy), so
    /// a hosted world needs none; the browser has no filesystem and passes
    /// them here.
    pub blobs: Option<&'a crate::system::builder::BlobMap>,
    /// Opt-in boot profile; `None` is the faithful path.
    pub profile: Option<NodeProfile>,
}

/// [`build_node`] with every per-node input spelled out.
pub fn build_node_with_options(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    opts: &NodeBuildOptions<'_>,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    let no_blobs = crate::system::builder::BlobMap::new();
    let blobs = opts.blobs.unwrap_or(&no_blobs);
    let family = machine_family(chip).with_context(|| format!("node '{id}'"))?;
    if let Some(profile) = opts.profile {
        check_profile(id, chip, family, profile)?;
    }
    match family {
        MachineFamily::CortexM => build_cortex_m_node(id, chip, system, firmware, opts.plugins),
        MachineFamily::CortexA => {
            #[cfg(all(feature = "qemu-arm", not(target_arch = "wasm32")))]
            {
                let NodeFirmware::Elf(bytes) = firmware else {
                    anyhow::bail!("node '{id}': Cortex-A7 currently takes a bare-metal ELF");
                };
                let bus =
                    crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
                let core = crate::system::arch_policy::cortex_a_core(chip)?;
                Ok(Box::new(crate::system::cortex_a::load_elf_for_core(
                    bus, &bytes, core,
                )?))
            }
            #[cfg(not(all(feature = "qemu-arm", not(target_arch = "wasm32"))))]
            anyhow::bail!("node '{id}': Cortex-A7 needs a native build with --features qemu-arm; browser execution is unavailable")
        }
        MachineFamily::CortexR => {
            #[cfg(all(feature = "qemu-arm-system", not(target_arch = "wasm32")))]
            {
                let NodeFirmware::Elf(bytes) = firmware else {
                    anyhow::bail!("node '{id}': Cortex-R5F takes an initialized-memory ELF");
                };
                let bus =
                    crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
                Ok(Box::new(crate::system::cortex_r::load_elf(
                    bus, chip, &bytes,
                )?))
            }
            #[cfg(not(all(feature = "qemu-arm-system", not(target_arch = "wasm32"))))]
            anyhow::bail!("node '{id}': Cortex-R5F needs a native build with --features qemu-arm-system; browser execution is unavailable")
        }
        MachineFamily::Arm7Tdmi => {
            #[cfg(all(feature = "qemu-arm-system", not(target_arch = "wasm32")))]
            {
                let NodeFirmware::Elf(bytes) = firmware else {
                    anyhow::bail!("node '{id}': ARM7TDMI takes a bare-metal ELF");
                };
                let bus =
                    crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
                Ok(Box::new(crate::system::arm7::load_elf(bus, chip, &bytes)?))
            }
            #[cfg(not(all(feature = "qemu-arm-system", not(target_arch = "wasm32"))))]
            anyhow::bail!("node '{id}': ARM7TDMI needs a native build with --features qemu-arm-system; browser execution is unavailable")
        }
        MachineFamily::RiscV => {
            build_riscv_node(id, chip, system, firmware, opts.plugins, opts.fab, blobs)
        }
        MachineFamily::Xtensa => build_xtensa_node(id, chip, system, firmware, blobs, opts.profile),
        MachineFamily::Avr => build_avr_node(id, chip, system, firmware, opts.plugins),
        MachineFamily::Pic24 => build_pic24_node(id, chip, system, firmware, opts.plugins),
        MachineFamily::Pic18 => build_pic18_node(id, chip, system, firmware, opts.plugins),
        MachineFamily::Pic16 => build_pic16_node(id, chip, system, firmware, opts.plugins),
        MachineFamily::Rx => {
            let NodeFirmware::Elf(bytes) = firmware else {
                anyhow::bail!("node '{id}': RX takes an ELF");
            };
            let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
            Ok(Box::new(crate::system::rx::load_elf(bus, &bytes)?))
        }
        MachineFamily::Mips => {
            let NodeFirmware::Elf(bytes) = firmware else {
                anyhow::bail!("node '{id}': MIPS takes an ELF");
            };
            let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
            Ok(Box::new(crate::system::mips::load_elf(bus, &bytes)?))
        }
        MachineFamily::Msp430 => {
            let NodeFirmware::Elf(bytes) = firmware else {
                anyhow::bail!("node '{id}': MSP430 takes an ELF");
            };
            let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
            Ok(Box::new(crate::system::msp430::load_elf(
                bus, chip, &bytes,
            )?))
        }
        MachineFamily::Aarch64 => {
            let NodeFirmware::Elf(bytes) = firmware else {
                anyhow::bail!("node '{id}': AArch64 takes an ELF");
            };
            let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, opts.plugins)?;
            Ok(Box::new(crate::system::aarch64::load_elf(
                bus, chip, &bytes,
            )?))
        }
    }
}

/// A profile names one chip's boot path; on any other chip it would be
/// silently meaningless, so it is refused.
fn check_profile(
    id: &str,
    chip: &ChipDescriptor,
    family: MachineFamily,
    profile: NodeProfile,
) -> anyhow::Result<()> {
    match profile {
        NodeProfile::ArduinoEsp32 => {
            if family != MachineFamily::Xtensa || is_esp32s3(chip) || chip.is_esp8266() {
                anyhow::bail!(
                    "node '{id}': profile '{}' is the classic-ESP32 (Xtensa LX6) Arduino fast \
                     boot, and chip '{}' is not a classic ESP32",
                    labwired_config::NODE_PROFILE_ARDUINO_ESP32,
                    chip.name
                );
            }
        }
    }
    Ok(())
}

/// An ESP32-S3 (Xtensa LX7). Recognised by the predicate the single-chip
/// engine dispatches on ([`ChipDescriptor::is_esp32s3`]): the in-tree S3 chip
/// YAMLs spell the core in `arch: xtensa-lx7`, which parses to plain
/// `Arch::Xtensa` with no `core:`, so a `core`-only test sent every S3 node
/// down the classic-ESP32 (LX6) path. A descriptor that does declare an LX7
/// `core:` is accepted too.
fn is_esp32s3(chip: &ChipDescriptor) -> bool {
    chip.is_esp32s3()
        || chip
            .core
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("lx7")
}

/// The ESP32-C3 is the RISC-V chip whose mask ROM is modelled (see
/// `boot::esp32c3_rom`).
fn is_esp32c3(chip: &ChipDescriptor) -> bool {
    chip.name.to_ascii_lowercase().contains("esp32c3")
}

fn build_avr_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };
    let image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;
    let mut bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, plugins)
        .with_context(|| format!("node '{id}': build bus"))?;
    let mut cpu = crate::cpu::Avr::for_chip_name(&chip.name);
    cpu.load_program_image(&image);
    // EEPROM programming time is in microseconds; count it in this clock.
    cpu.set_cpu_hz(bus.cpu_hz);
    // SPI kits stay on the bus parking controller (SPDR clocks via
    // SystemBus::clock_parking_spi) so inspect can see the panel. I²C
    // slaves still move onto the CPU TWI model.
    cpu.take_bus_i2c_slaves(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    // Same run setting the C3 rom-boot / CLI hosted-fast paths apply: widen
    // to the bus's max-safe interval once residents are walk-free (e.g.
    // edge-serviced displays). A keypad keeps per-cycle service (#1787), so
    // boards carrying one stay at interval 1. Exact batch boundaries keep
    // peripheral event cadence identical to interval-1.
    let interval = machine.max_safe_tick_interval();
    machine.config.peripheral_tick_interval = interval;
    machine.bus.config.peripheral_tick_interval = interval;
    if interval > 1 {
        machine.exact_batch_boundaries = true;
    }
    Ok(Box::new(machine))
}

/// PIC24/dsPIC33 node (M0): ELF in, CPU-internal UART1 out.
fn build_pic24_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };
    let image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;
    if image.arch != crate::Arch::Pic24 {
        anyhow::bail!(
            "node '{id}': firmware architecture {:?} is incompatible with PIC24 chip '{}'",
            image.arch,
            chip.name
        );
    }
    let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, plugins)
        .with_context(|| format!("node '{id}': build bus"))?;
    let mut cpu = crate::cpu::Pic24::new();
    cpu.load_program_image(&image);
    let machine = Machine::new(cpu, bus);
    Ok(Box::new(machine))
}

/// PIC18 node: ELF in, CPU-local flash sized from the chip
/// ([`crate::cpu::Pic18::for_chip_name`]). The EUSART is CPU-internal; no
/// node console is attached (the CLI `test` path wires it).
fn build_pic18_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };
    let image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;
    if image.arch != crate::Arch::Pic18 {
        anyhow::bail!(
            "node '{id}': firmware architecture {:?} is incompatible with PIC18 chip '{}'",
            image.arch,
            chip.name
        );
    }
    crate::cpu::pic18::check_pic18_entry(image.entry_point)
        .map_err(|e| anyhow::anyhow!("node '{id}': {e}"))?;
    let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, plugins)
        .with_context(|| format!("node '{id}': build bus"))?;
    let mut cpu = crate::cpu::Pic18::for_chip_name(&chip.name);
    cpu.load_program_image(&image);
    let machine = Machine::new(cpu, bus);
    Ok(Box::new(machine))
}

/// PIC16 node: ELF in, CPU-local flash sized from the chip
/// ([`crate::cpu::Pic16::for_chip_name`]). EM_MCHP_PIC images are retargeted
/// to PIC16 by the chip's `arch:` ([`crate::system::arch_policy::image_arch_for_chip`]).
fn build_pic16_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };
    let mut image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;
    image.arch = crate::system::arch_policy::image_arch_for_chip(image.arch, chip.arch);
    if image.arch != crate::Arch::Pic16 {
        anyhow::bail!(
            "node '{id}': firmware architecture {:?} is incompatible with PIC16 chip '{}'",
            image.arch,
            chip.name
        );
    }
    crate::cpu::pic16::check_pic16_entry(image.entry_point)
        .map_err(|e| anyhow::anyhow!("node '{id}': {e}"))?;
    let bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, plugins)
        .with_context(|| format!("node '{id}': build bus"))?;
    let mut cpu = crate::cpu::Pic16::for_chip_name(&chip.name);
    cpu.load_program_image(&image)
        .map_err(|e| anyhow::anyhow!("node '{id}': {e}"))?;
    let machine = Machine::new(cpu, bus);
    Ok(Box::new(machine))
}

fn is_cortex_m(chip: &ChipDescriptor) -> bool {
    chip.core
        .as_deref()
        .is_some_and(|core| core.trim().to_ascii_lowercase().starts_with("cortex-m"))
}

fn build_cortex_m_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<Box<dyn MachineTrait>> {
    if !is_cortex_m(chip) {
        anyhow::bail!(
            "node '{id}': chip '{}' declares arch arm but core {:?}; only Cortex-M cores are modelled",
            chip.name,
            chip.core
        );
    }
    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };

    let image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;
    validate_cortex_m_firmware(id, chip, &image)?;

    let mut bus = crate::bus::SystemBus::from_config_with_plugins(chip, system, plugins)
        .with_context(|| format!("node '{id}': build bus"))?;
    let (cpu, _nvic) = crate::system::cortex_m::configure_cortex_m(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    // `load_firmware` leaves the core at the image's boot entry, as the
    // single-machine builder (`system/builder/arm.rs`) uses it: the vector
    // table at the flash base or at `reset_vector_offset`, or an i.MX RT IVT
    // entry. A `reset()` on top of that re-entered through the vectors at
    // address 0 instead, which on the RP2350 is the boot-ROM window (the core
    // parked in `rom_park`) and on the i.MX RT is empty ITCM.
    machine
        .load_firmware(&image)
        .map_err(|e| anyhow::anyhow!("node '{id}': load firmware: {e:?}"))?;
    Ok(Box::new(machine))
}

fn build_riscv_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    plugins: &[&dyn crate::plugin::ChipPlugin],
    fab: Option<&crate::system::efuse::FactoryMacAllocator>,
    blobs: &crate::system::builder::BlobMap,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    // A blob named after an `image_env` region fills it (the C6 mask ROM is
    // `rom`): a process with no core checkout has no in-tree image to find.
    let mut bus =
        crate::bus::SystemBus::from_config_with_region_images(chip, system, plugins, blobs)
            .with_context(|| format!("node '{id}': build bus"))?;

    match firmware {
        // Faithful ROM boot: the mask ROM reads the image through the flash
        // controller and jumps to the app itself, so nothing is pre-loaded.
        NodeFirmware::FlashImage(flash_bytes) => {
            use crate::boot::esp32c3_rom as c3rom;
            // ROM boot is per-silicon: the image layout, flash controller, and
            // mask ROM all belong to one specific chip, so this cannot be
            // applied to RISC-V generally. The ESP32-C3 is the RISC-V chip whose
            // mask ROM is modelled (see `boot::esp32c3_rom`); the ESP32-S3 has
            // its own in `boot::esp32s3_rom`, reached through the Xtensa arm.
            if !is_esp32c3(chip) {
                anyhow::bail!(
                    "node '{id}': flash-image ROM boot is modelled per chip, and chip '{}' is not \
                     one of them; supply an ELF instead",
                    chip.name
                );
            }
            let images = c3rom::rom_images_from_blobs_or_provisioned(blobs).with_context(|| {
                format!(
                    "node '{id}': chip '{}' needs the real ESP32-C3 boot ROM to run a flash image; \
                     pass the node esp32c3_irom + esp32c3_drom blobs, install an ESP toolchain \
                     (esp32c3_rev3_rom.elf) or set LABWIRED_ESP32C3_ROM / LABWIRED_ESP32C3_ROM_DATA",
                    chip.name
                )
            })?;
            if !c3rom::inject_rom_regions(&mut bus, &images) {
                anyhow::bail!(
                    "node '{id}': chip '{}' has no instruction-ROM window for the boot ROM",
                    chip.name
                );
            }
            let mut machine = c3rom::build_rom_boot_machine(
                bus,
                flash_bytes,
                c3rom::RomBootOpts {
                    pinned_efuse_mac: fab.map(|f| f.next_mac()),
                    ..Default::default()
                },
                |cpu| cpu,
            );
            // The same run settings the single-chip front ends give a C3
            // (CLI `execute.rs`, the browser's heavy-chip path): the widest
            // tick batch the bus declares safe, and idle fast-forward. A
            // world node without them runs a FreeRTOS idle loop instruction
            // by instruction — ~20x slower for the same simulated time.
            let interval = machine.max_safe_tick_interval();
            machine.config.peripheral_tick_interval = interval;
            machine.bus.config.peripheral_tick_interval = interval;
            machine.config.idle_fast_forward_enabled = true;
            Ok(Box::new(machine))
        }
        NodeFirmware::Elf(bytes) => {
            let image = parse_elf_image(&bytes)
                .with_context(|| format!("node '{id}': parse firmware ELF"))?;
            use crate::Cpu as _;
            // A `core: rv64…` chip runs the 64-bit hart. Nothing ESP-specific
            // applies, and the image sets up its own stack from reset.
            if crate::cpu::riscv64::is_rv64_chip(chip) {
                let mut machine = Machine::new(crate::cpu::RiscV64::for_chip(chip), bus);
                machine
                    .load_firmware(&image)
                    .map_err(|e| anyhow::anyhow!("node '{id}': load firmware: {e:?}"))?;
                machine.cpu.set_pc(image.entry_point as u32);
                return Ok(Box::new(machine));
            }
            // The single-chip engine's C3 bare-ELF path, step for step
            // (`builder::riscv`, the browser's `new_from_config_riscv`): the
            // real mask ROM in its windows, its reset-time `.data` copy
            // replayed, and the analog-I2C and USB-Serial-JTAG models an
            // esp-hal app's ROM calls and console need. Without them an app
            // that calls into the ROM jumps through a zeroed function table.
            // No ROM resolvable (the browser with no blobs) leaves the windows
            // zero, exactly as the single-chip engine does then.
            let faithful_c3_rom = is_esp32c3(chip)
                && crate::boot::esp32c3_rom::rom_images_from_blobs_or_provisioned(blobs)
                    .is_some_and(|images| {
                        crate::boot::esp32c3_rom::install_fast_boot_rom(&mut bus, &images)
                    });
            // C6 Arduino Preferences/NVS substrate (SPI_MEM + partitions @ 0x8000).
            crate::boot::esp32c6_rom::maybe_install_arduino_flash(&mut bus, chip);
            let mut cpu = crate::system::riscv::configure_riscv(&mut bus);
            if crate::boot::esp32c2_rom::is_esp32c2(chip) {
                crate::boot::esp32c2_rom::prepare_fast_boot_cpu(&mut cpu);
            }
            if faithful_c3_rom {
                crate::boot::esp32c3_rom::prepare_fast_boot_cpu(&mut cpu);
            }
            let mut machine = crate::system::riscv_smp::machine_for_chip(
                cpu,
                bus,
                &chip.name,
                std::convert::identity,
            );
            machine
                .load_firmware(&image)
                .map_err(|e| anyhow::anyhow!("node '{id}': load firmware: {e:?}"))?;
            // C2 fast boot: replay the ROM `.data` unpack and arm the matrix.
            if crate::boot::esp32c2_rom::is_esp32c2(chip) {
                crate::boot::esp32c2_rom::seed_rom_data(&mut machine.bus);
                crate::boot::esp32c2_rom::arm_interrupt_matrix(&mut machine.bus);
                crate::boot::esp32c2_rom::seed_console_uart(&mut machine.bus);
            }
            // Fast boot skips the ROM/2nd-stage bootloader that would normally
            // set the stack pointer, so seed it at the top of app SRAM (16-byte
            // aligned, RISC-V ABI) or the first prologue store faults.
            // C6: ROM .data re-seed and the bootloader's factory map first
            // (mask-ROM unpack never ran); its stack stays below ROM-reserved
            // HP SRAM (esp32c6_rom::APP_SRAM_END).
            let sp_top =
                crate::boot::esp32c6_rom::finish_elf_fast_boot(&mut machine.bus, chip, &bytes)
                    .unwrap_or_else(|| crate::boot::esp32s31_rom::stack_or_ram_top(chip));
            if chip.name.eq_ignore_ascii_case("esp32s31") {
                if let Some(bin) = blobs.get("app_bin") {
                    crate::boot::esp32s31_rom::map_app_header(&mut machine.bus, &bytes, bin)?;
                    if let Some(table) = blobs.get("partition_table") {
                        crate::boot::esp32s31_flash::install(&mut machine.bus, bin, table)?;
                    }
                }
            }
            machine.cpu.set_sp(sp_top & !0xF);
            machine.cpu.set_pc(image.entry_point as u32);
            Ok(Box::new(machine))
        }
    }
}

fn build_xtensa_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    blobs: &crate::system::builder::BlobMap,
    profile: Option<NodeProfile>,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    if is_esp32s3(chip) {
        return build_esp32s3_node(id, chip, system, firmware, blobs);
    }

    let NodeFirmware::Elf(bytes) = firmware else {
        anyhow::bail!(
            "node '{id}': chip '{}' boots from an ELF, but the firmware is not an ELF file",
            chip.name
        );
    };
    if chip.is_esp8266() {
        let (bus, cpu) = crate::boot::esp8266_arduino::boot_elf(chip, system, &bytes)?;
        return Ok(Box::new(Machine::new(cpu, bus)));
    }
    let image =
        parse_elf_image(&bytes).with_context(|| format!("node '{id}': parse firmware ELF"))?;

    if profile == Some(NodeProfile::ArduinoEsp32) {
        return build_esp32_arduino_node(id, chip, system, &bytes, &image);
    }

    // Classic ESP32 (LX6): the Rust peripheral bank is authoritative, and the
    // second core starts halted until PRO releases it — the same construction
    // the single-chip ESP32 path uses.
    let mut bus = crate::bus::SystemBus::new();
    bus.cpu_hz = system.cpu_hz.filter(|&hz| hz > 0).unwrap_or(chip.cpu_hz);
    let pro_cpu = crate::system::xtensa::configure_xtensa_esp32_for_system(&mut bus, system)?;
    // The programmatic bank bypasses `from_config`, so copy the pad supply and
    // input thresholds explicitly or every volts-driven pin route is refused.
    bus.attach_chip_io_levels(chip);
    crate::system::xtensa::attach_esp32_external_devices(&mut bus, system)
        .with_context(|| format!("node '{id}': attach external devices"))?;
    // Debugger register names still come from the chip YAML even though the
    // peripheral bank is programmatic — see `SystemBus::attach_debug_schemas`.
    bus.attach_debug_schemas(chip, system);
    bus.refresh_peripheral_index();
    let app_cpu = crate::cpu::xtensa_lx7::XtensaLx7::new_app_cpu();

    let mut machine = Machine::new(pro_cpu, bus).with_secondary_cpu(app_cpu);
    machine
        .load_firmware(&image)
        .map_err(|e| anyhow::anyhow!("node '{id}': load firmware: {e:?}"))?;
    machine
        .reset()
        .map_err(|e| anyhow::anyhow!("node '{id}': reset: {e:?}"))?;
    // The reset leaves the core at the BROM reset vector, which this bank
    // does not emulate: enter the ELF where a 2nd-stage bootloader would land,
    // with the stacks the BROM seeds — what `builder::xtensa::build_esp32`
    // does for the single-chip engine. Without it a bare ELF node faulted on
    // its first fetch.
    use crate::Cpu as _;
    machine.cpu.set_pc(image.entry_point as u32);
    machine.cpu.set_sp(0x3FFE_0000);
    if let Some(cpu1) = machine.cpu_secondary.as_mut() {
        cpu1.set_sp(0x3FFD_8000);
    }
    Ok(Box::new(machine))
}

/// A classic-ESP32 node on the Arduino fast boot ([`NodeProfile::ArduinoEsp32`]).
///
/// Built by `boot::esp32_arduino::build_arduino_elf_machine` — the one home of
/// that recipe, shared with the debugger and the end-to-end tests — with the
/// symbols resolved by `arduino_esp32_symbols`, the same set the CLI's
/// `profile: arduino-esp32` resolves. Real dual core: Arduino's `loopTask` is
/// pinned to core 1, and the firmware drives the APP_CPU rendezvous itself.
fn build_esp32_arduino_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    elf: &[u8],
    image: &crate::memory::ProgramImage,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    use crate::boot::esp32_arduino::{
        arduino_esp32_symbols, build_arduino_elf_machine, ArduinoElfBootOpts,
    };
    use crate::peripherals::esp_xtensa_common::rom_thunks::Esp32SessionState;
    // Install clean slots, then capture the ELF-specific state and return
    // the thread's previous slots even if the build failed.
    let mut session = Esp32SessionState::new();
    session.swap();
    let built = build_arduino_elf_machine(
        image,
        arduino_esp32_symbols(elf),
        system,
        &ArduinoElfBootOpts {
            chip_cpu_hz: Some(chip.cpu_hz),
            ..ArduinoElfBootOpts::default()
        },
    );
    session.swap();
    let mut built = built.map_err(|e| anyhow::anyhow!("node '{id}': Arduino-ESP32 boot: {e}"))?;
    built.machine.cpu.world_session = Some(session);
    built.machine.bus.attach_chip_io_levels(chip);
    built.machine.bus.attach_debug_schemas(chip, system);
    built.machine.bus.refresh_peripheral_index();
    Ok(Box::new(built.machine))
}

/// Build an ESP32-S3 (Xtensa LX7) node.
///
/// Both boot paths are real: a flash image runs the genuine mask ROM from the
/// reset vector, and an ELF fast-boots into the app. The flash image is passed
/// to `configure_xtensa_esp32s3` rather than read from `LABWIRED_ESP32S3_FLASH`,
/// which is what lets two S3 nodes in one world run *different* firmware.
///
/// Both paths are dual-core, and the single-chip runner (`labwired run`) now
/// builds the same shape. The ESP-IDF handshake flags (`s_cpu_inited`,
/// `s_other_cpu_startup_done`, …) are written by the firmware running on core 1,
/// not pre-painted from firmware symbols: core 1 is released by the real
/// hardware edge (`SYSTEM_CORE_1_CONTROL_0.RESETING` 1→0 on the flash path, the
/// `ets_set_appcpu_boot_addr` handover on the ELF path) and then executes the
/// real bring-up. `s_other_cpu_startup_done` in particular is set by core 1's
/// FreeRTOS idle hook, which only runs once a systimer tick wakes core 1 out of
/// `WAITI` — see the `Waiti` arm in `cpu::xtensa_lx7`.
fn build_esp32s3_node(
    id: &str,
    chip: &ChipDescriptor,
    system: &SystemManifest,
    firmware: NodeFirmware,
    blobs: &crate::system::builder::BlobMap,
) -> anyhow::Result<Box<dyn MachineTrait>> {
    use crate::cpu::xtensa_lx7::XtensaLx7;
    use crate::system::xtensa::{configure_xtensa_esp32s3, Esp32s3BootMode, Esp32s3Opts};

    let flash_image = match &firmware {
        NodeFirmware::FlashImage(bytes) => Some(bytes.clone()),
        NodeFirmware::Elf(_) => None,
    };
    // The manifest override or chip descriptor is authoritative, exactly as on
    // the single-chip engine (`builder::xtensa`, the browser's S3 constructors):
    // its `cpu_hz` clocks both the SYSTIMER and `bus.cpu_hz`, and on the flash
    // path its flash size is the part's capacity the model reports over RDID —
    // a 16 MiB module booted on a 4 MiB backing fails `esp_flash`'s size check
    // before `app_main`.
    let base = Esp32s3Opts::default();
    let opts = match &flash_image {
        Some(image) => Esp32s3Opts {
            real_reset_boot: true,
            flash_size: crate::system::builder::esp32s3_flash_backing_size(
                chip.flash.size,
                image.len(),
            ),
            flash_image: flash_image.clone(),
            rom_images: crate::boot::esp32s3_rom::rom_images_from_blobs_or_provisioned(blobs),
            ..base
        },
        // Fast boot keeps the single-chip engine's default backing (identity
        // XIP, filled from the ELF's segments). A ROM the caller supplied wins;
        // otherwise `configure_xtensa_esp32s3` provisions one itself.
        None => Esp32s3Opts {
            rom_images: match (blobs.get("esp32s3_irom"), blobs.get("esp32s3_drom")) {
                (Some(irom), Some(drom)) => Some(crate::boot::esp32s3_rom::RomImages {
                    irom: irom.clone(),
                    drom: drom.clone(),
                }),
                _ => None,
            },
            ..base
        },
    }
    .try_with_system(Some(chip), system)?;

    let mut bus = crate::bus::SystemBus::new();
    let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
    bus.attach_chip_io_levels(chip);
    // Devices the board manifest wires (an OLED on i2c0, a panel on SPI) — the
    // same factory the single-chip S3 paths call; a node without it silently
    // dropped every `external_devices` entry.
    crate::system::xtensa::attach_esp32_external_devices(&mut bus, system)
        .with_context(|| format!("node '{id}': attach external devices"))?;
    // Debugger register names still come from the chip YAML even though the
    // peripheral bank is programmatic — see `SystemBus::attach_debug_schemas`.
    bus.attach_debug_schemas(chip, system);
    bus.refresh_peripheral_index();
    let boot_mode = wiring.boot_mode;
    let mut cpu = wiring.cpu;

    match firmware {
        NodeFirmware::FlashImage(_) => {
            if boot_mode != Esp32s3BootMode::Faithful {
                anyhow::bail!(
                    "node '{id}': chip '{}' needs the real ESP32-S3 boot ROM to run a flash image, \
                     but none was found; pass the node esp32s3_irom + esp32s3_drom blobs, install \
                     an ESP toolchain (PlatformIO/ESP-IDF) or set LABWIRED_ESP32S3_ROM_ELF (or pin \
                     LABWIRED_ESP32S3_ROM/_DROM)",
                    chip.name
                );
            }
            // The ROM and firmware install the window vectors and build a real
            // stack save chain, so use the genuine per-access overflow / RETW
            // underflow path rather than a simulated shadow stack.
            cpu.faithful_windows = true;
            let mut app_cpu = XtensaLx7::new_app_cpu();
            app_cpu.faithful_windows = true;
            Ok(Box::new(Machine::new(cpu, bus).with_secondary_cpu(app_cpu)))
        }
        NodeFirmware::Elf(bytes) => {
            use crate::boot::esp32s3::{fast_boot, BootOpts};
            fast_boot(
                &bytes,
                &mut bus,
                &mut cpu,
                &BootOpts {
                    stack_top_fallback: 0x3FCD_FFF0,
                    icache_backing: Some(wiring.icache_backing),
                    dcache_backing: Some(wiring.dcache_backing),
                    factory_flash_base: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("node '{id}': fast boot: {e}"))?;
            Ok(Box::new(
                Machine::new(cpu, bus).with_secondary_cpu(XtensaLx7::new_app_cpu()),
            ))
        }
    }
}

/// Parse an avr-gcc ELF into the [`crate::memory::ProgramImage`]
/// `labwired_loader::load_elf_bytes` produces for it.
///
/// avr-gcc links `.text` at a low VMA and `.data` at a biased data-space VMA
/// (`0x80_0000 + addr`) with its LMA in flash, so the CRT can copy it. The
/// loader emits BOTH for a data-space segment — the flash LMA copy (for LPM /
/// `__do_copy_data`) and the biased VMA copy (which
/// [`crate::cpu::Avr::load_program_image`] uses to preload SRAM) — and this is
/// that mapping, segment for segment. [`parse_elf_image`] places every segment
/// at `p_paddr` only, which drops the data-space copies.
///
/// Unlike the loader, an ELF whose `e_machine` is not AVR is refused: loading a
/// foreign image into the AVR interpreter would decode garbage.
pub fn parse_avr_elf_image(bytes: &[u8]) -> anyhow::Result<crate::memory::ProgramImage> {
    use crate::cpu::avr::{classify_avr_vma, AvrLoadSpace};
    use goblin::elf::program_header::PT_LOAD;
    use goblin::elf::Elf;

    let elf = Elf::parse(bytes).context("Failed to parse ELF binary")?;
    let machine = elf.header.e_machine;
    if elf_arch(machine) != Some(crate::Arch::Avr) {
        anyhow::bail!("firmware is not an AVR ELF (e_machine {machine})");
    }
    let mut image = crate::memory::ProgramImage::new(elf.entry, crate::Arch::Avr);
    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD || ph.p_filesz == 0 {
            continue;
        }
        let (off, n) = (ph.p_offset as usize, ph.p_filesz as usize);
        check_load_segment(ph, bytes.len())?;
        let data = bytes[off..off + n].to_vec();
        let vma = if ph.p_vaddr != 0 {
            ph.p_vaddr
        } else {
            ph.p_paddr
        };
        let (space, data_addr) = classify_avr_vma(vma);
        match space {
            AvrLoadSpace::Flash => {
                let flash_addr = if ph.p_paddr != 0 {
                    ph.p_paddr
                } else {
                    data_addr
                };
                image.add_segment(flash_addr, data);
            }
            AvrLoadSpace::Data | AvrLoadSpace::Eeprom => {
                // Flash LMA holds the initializer image.
                // Below 256 KB: the largest modelled AVR flash (ATmega2560).
                if ph.p_paddr < 0x4_0000 {
                    image.add_segment(ph.p_paddr, data.clone());
                }
                // Keep the biased VMA so `load_program_image` can tell data
                // space from program space.
                image.add_segment(vma, data);
            }
        }
    }
    Ok(image)
}

/// A nonempty PT_LOAD segment's header is checked before it is loaded or
/// skipped: its bytes must lie inside the file, and it cannot carry more file
/// bytes than it occupies in memory.
fn check_load_segment(ph: &goblin::elf::ProgramHeader, file_len: usize) -> anyhow::Result<()> {
    if ph.p_filesz > ph.p_memsz {
        anyhow::bail!(
            "ELF segment at {:#x} has p_filesz {:#x} > p_memsz {:#x}",
            ph.p_paddr,
            ph.p_filesz,
            ph.p_memsz
        );
    }
    let end = (ph.p_offset as usize).checked_add(ph.p_filesz as usize);
    if end.is_none_or(|end| end > file_len) {
        anyhow::bail!(
            "ELF segment at {:#x} runs past the end of the file",
            ph.p_paddr
        );
    }
    Ok(())
}

/// Parse ELF bytes into a [`crate::memory::ProgramImage`].
///
/// Core cannot depend on the `loader` crate (that crate depends on core), so
/// this is the in-core equivalent. PT_LOAD segments are placed at their load
/// address (`p_paddr`), which is what makes the `.data`-LMA-in-flash convention
/// work on Cortex-M.
pub fn parse_elf_image(bytes: &[u8]) -> anyhow::Result<crate::memory::ProgramImage> {
    use goblin::elf::program_header::PT_LOAD;
    use goblin::elf::Elf;

    let elf = Elf::parse(bytes).context("parse ELF")?;
    let machine = elf.header.e_machine;
    let arch = elf_arch(machine)
        .ok_or_else(|| anyhow::anyhow!("unsupported ELF machine type {machine}"))?;
    if arch == crate::Arch::Pic24 {
        crate::cpu::pic24::check_xc16_entry(elf.entry).map_err(anyhow::Error::msg)?;
    }
    if arch == crate::Arch::Pic18 {
        crate::cpu::pic18::check_pic18_entry(elf.entry).map_err(anyhow::Error::msg)?;
    }
    let mut image = crate::memory::ProgramImage::new(elf.entry, arch);
    if arch == crate::Arch::Pic24 {
        // XC16 executable sections are already in the CPU's 4-byte slot form
        // (24-bit word + pad) and addresses are PC units. Program headers can
        // cover several sections at once, so walk the sections to keep every
        // section at its own address (the real toolchain puts `.reset`,
        // `.ivt.*`/`.aivt.*` and `.text` at non-contiguous PC addresses).
        parse_pic24_sections(&elf, bytes, &mut image)?;
        return Ok(image);
    }
    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD || ph.p_filesz == 0 {
            continue;
        }
        let off = ph.p_offset as usize;
        check_load_segment(ph, bytes.len())?;
        let addr = if arch == crate::Arch::Mips {
            // MIPS ELFs name KSEG0/KSEG1 addresses; the bus is physical.
            crate::system::mips::kseg_to_physical(ph.p_paddr)
        } else if arch == crate::Arch::XtensaLx7 && ph.p_vaddr != 0 {
            // ESP-IDF app ELFs distinguish the flash/load address in p_paddr
            // from the address visible to the running core in p_vaddr. Fast
            // boot skips the bootloader, so populate the runtime VMA directly.
            ph.p_vaddr
        } else {
            ph.p_paddr
        };
        for (piece_off, piece_len) in file_backed_pieces(&elf, ph) {
            let start = off + piece_off;
            image.add_segment(
                addr + piece_off as u64,
                bytes[start..start + piece_len].to_vec(),
            );
        }
    }
    Ok(image)
}

const EM_MSP430: u16 = 105;

/// Split a `PT_LOAD` file image into the byte ranges that real sections own.
///
/// A `SHT_NOBITS` section has no file content, yet a linker can still place
/// one inside a segment's `p_filesz` range. ESP-IDF 5 does exactly this on the
/// ESP32-C6, where IROM and DROM share the 0x4200_0000 window: the rodata
/// segment starts with `.flash_rodata_dummy`, a 192 KiB NOBITS placeholder at
/// the *same* address as `.flash.text`. esptool drops it and the bootloader
/// maps text and rodata through separate MMU pages, so on silicon the code is
/// intact. Copying the filler as data would zero `.flash.text` instead.
///
/// Returns `(offset, len)` pieces relative to the segment's file image. With
/// no NOBITS section inside `p_filesz` (every ordinary ELF: `.bss` sits past
/// it) this is the whole segment, unchanged.
///
/// An MSP430 segment that starts at file offset 0 also loses the ELF and
/// program headers in front of its first section.
///
/// Shared with the `loader` crate, so `labwired test`, the browser, the
/// builder and a world node load the same bytes.
pub fn file_backed_pieces(
    elf: &goblin::elf::Elf<'_>,
    ph: &goblin::elf::ProgramHeader,
) -> Vec<(usize, usize)> {
    use goblin::elf::section_header::{SHF_ALLOC, SHT_NOBITS};
    let filesz = ph.p_filesz as usize;
    let mut holes: Vec<(usize, usize)> = elf
        .section_headers
        .iter()
        .filter(|sh| {
            sh.sh_type == SHT_NOBITS && sh.sh_flags & u64::from(SHF_ALLOC) != 0 && sh.sh_size != 0
        })
        .filter_map(|sh| {
            // The section belongs to THIS segment only when its address and
            // its file position sit at the same offset into it. Matching on
            // the address alone is wrong for the C6 case: the dummy shares
            // its address with `.flash.text`, which is a different segment.
            let at = sh.sh_addr.checked_sub(ph.p_vaddr)?;
            if sh.sh_offset.checked_sub(ph.p_offset)? != at {
                return None;
            }
            let lo = at as usize;
            let hi = (at + sh.sh_size).min(filesz as u64) as usize;
            (lo < hi).then_some((lo, hi))
        })
        .collect();
    // msp430-elf ld starts the first segment at file offset 0, so it covers
    // the ELF and program headers; their load address is below the flash and
    // on some parts not mapped at all. A programmer writes sections, not
    // headers: skip up to the first allocated section in the segment.
    if elf.header.e_machine == EM_MSP430 && ph.p_offset == 0 {
        let first = elf
            .section_headers
            .iter()
            .filter(|sh| sh.sh_flags & u64::from(SHF_ALLOC) != 0 && sh.sh_type != SHT_NOBITS)
            .filter(|sh| sh.sh_size != 0 && sh.sh_offset < ph.p_filesz)
            .map(|sh| sh.sh_offset as usize)
            .min();
        if let Some(first) = first.filter(|f| *f > 0) {
            holes.push((0, first));
        }
    }
    holes.sort_unstable();
    let mut pieces = Vec::new();
    let mut cursor = 0usize;
    for (lo, hi) in holes {
        if lo > cursor {
            pieces.push((cursor, lo - cursor));
        }
        cursor = cursor.max(hi);
    }
    if cursor < filesz {
        pieces.push((cursor, filesz - cursor));
    }
    pieces
}

/// Load a PIC24 XC16 ELF from its **section** table (see [`parse_elf_image`]).
///
/// Only executable sections are loaded; non-executable program-space data
/// (PSV/table reads) is not modelled and is skipped. Every loaded section
/// must be a whole number of 4-byte slots — the parsers reject anything else
/// instead of guessing (verified against XC16 v1.70 output).
pub fn parse_pic24_sections(
    elf: &goblin::elf::Elf<'_>,
    bytes: &[u8],
    image: &mut crate::memory::ProgramImage,
) -> anyhow::Result<()> {
    use goblin::elf::section_header::{SHF_EXECINSTR, SHT_PROGBITS};
    let mut loaded = 0usize;
    for sh in &elf.section_headers {
        if sh.sh_type != SHT_PROGBITS || sh.sh_size == 0 {
            continue;
        }
        let (off, n) = (sh.sh_offset as usize, sh.sh_size as usize);
        if off + n > bytes.len() {
            anyhow::bail!(
                "PIC24 section at {:#x} runs past the end of the ELF file",
                sh.sh_addr
            );
        }
        if sh.sh_flags & u64::from(SHF_EXECINSTR) == 0 {
            // Read-only program-space data (PSV/table reads) is not modelled:
            // skip it rather than misread it as instructions.
            continue;
        }
        let data = &bytes[off..off + n];
        crate::cpu::pic24::check_xc16_section(sh.sh_addr, data).map_err(anyhow::Error::msg)?;
        image.add_segment(sh.sh_addr, data.to_vec());
        loaded += 1;
    }
    if loaded == 0 {
        anyhow::bail!("PIC24 ELF has no executable sections to load");
    }
    Ok(())
}

/// A Cortex-M image must carry a usable reset vector, or the machine boots to
/// a garbage PC and fails far from the real cause.
fn validate_cortex_m_firmware(
    node_id: &str,
    chip: &ChipDescriptor,
    image: &crate::memory::ProgramImage,
) -> anyhow::Result<()> {
    if image.arch != crate::Arch::Arm {
        anyhow::bail!(
            "node '{node_id}': firmware architecture {:?} is incompatible with Cortex-M chip '{}'",
            image.arch,
            chip.name
        );
    }

    // No parse and no error path: the sizes were validated when the chip
    // deserialised, so "invalid flash size" is no longer reachable here.
    let flash_size = chip.flash.size;
    let ram_size = chip.ram.size;
    let vector_base = chip
        .flash
        .base
        .checked_add(chip.reset_vector_offset)
        .context("Cortex-M reset vector address overflow")?;
    let stack_pointer = image_u32_at(image, vector_base);
    let reset_handler = image_u32_at(image, vector_base.saturating_add(4));
    let reset_target = reset_handler.map(|handler| u64::from(handler & !1));
    let valid_stack = stack_pointer.is_some_and(|stack| {
        let stack = u64::from(stack);
        stack >= chip.ram.base && stack <= chip.ram.base.saturating_add(ram_size)
    });
    let valid_reset = reset_handler.is_some_and(|handler| handler & 1 == 1)
        && reset_target.is_some_and(|target| {
            target >= chip.flash.base && target < chip.flash.base.saturating_add(flash_size)
        });
    // i.MX RT serial-NOR boot (FlexSPI): `flash.base + reset_vector_offset`
    // holds an Image Vector Table, not a vector table (IMXRT1060RM §9.7.1:
    // header tag 0xD1, version 0x40..=0x43, then the entry address). The
    // machine reset already enters such an image at the IVT entry (see
    // `Machine::reset`); accept the same image here, with the entry in flash.
    let ivt_entry_in_flash = chip.reset_vector_offset != 0
        && stack_pointer
            .is_some_and(|header| header & 0xFF == 0xD1 && (0x40..=0x43).contains(&(header >> 24)))
        && reset_target.is_some_and(|target| {
            target >= chip.flash.base && target < chip.flash.base.saturating_add(flash_size)
        });
    if (!valid_stack || !valid_reset) && !ivt_entry_in_flash {
        anyhow::bail!(
            "node '{node_id}': firmware does not contain a valid Cortex-M Thumb reset vector for chip '{}'",
            chip.name
        );
    }
    Ok(())
}

fn image_u32_at(image: &crate::memory::ProgramImage, address: u64) -> Option<u32> {
    let mut bytes = [0_u8; 4];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let byte_address = address.checked_add(index as u64)?;
        *byte = image.segments.iter().find_map(|segment| {
            let offset = usize::try_from(byte_address.checked_sub(segment.start_addr)?).ok()?;
            segment.data.get(offset).copied()
        })?;
    }
    Some(u32::from_le_bytes(bytes))
}
