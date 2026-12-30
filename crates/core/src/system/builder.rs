// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::bus::SystemBus;
use crate::cpu::xtensa_lx7::XtensaLx7;
use crate::system::arch_policy::{machine_family, MachineFamily};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::info;

/// Builds a SystemBus from an already-resolved system.
/// If none is provided, returns a default (empty/default) SystemBus.
pub fn build_system_bus(
    system: Option<&labwired_config::ResolvedSystem>,
) -> anyhow::Result<SystemBus> {
    build_system_bus_with_plugins(system, &[])
}

/// [`build_system_bus`] with out-of-tree chip plugins: the system's chip
/// resolves against the plugins' embedded YAMLs, and each peripheral type is
/// offered to the plugins before the in-tree factories.
pub fn build_system_bus_with_plugins(
    system: Option<&labwired_config::ResolvedSystem>,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<SystemBus> {
    let bus = if let Some(system) = system {
        info!("Loading chip descriptor: {}", system.manifest.chip);
        let chip =
            system.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))?;
        let mut manifest = system.manifest.clone();
        // Peripheral descriptor paths inside a chip file are resolved relative
        // to it, so a file-backed chip keeps its full path. A built-in name has
        // no directory and is left as the name — its descriptors are embedded.
        if !labwired_config::is_builtin_chip_spec(&manifest.chip) {
            manifest.chip = system
                .base_dir()
                .join(&manifest.chip)
                .to_string_lossy()
                .into_owned();
        }
        resolve_can_recording_paths(&mut manifest, system.base_dir())?;
        SystemBus::from_config_with_plugins(&chip, &manifest, plugins)?
    } else {
        info!("Using default hardware configuration");
        SystemBus::new()
    };

    Ok(bus)
}

/// A `can-bridge`'s `recording_path` names a file relative to the system
/// manifest. Read it here, where the manifest's directory is known, and hand
/// the bridge its text as `recording`.
fn resolve_can_recording_paths(
    manifest: &mut labwired_config::SystemManifest,
    base_dir: &Path,
) -> anyhow::Result<()> {
    for dev in &mut manifest.external_devices {
        if dev.r#type != "can-bridge" {
            continue;
        }
        let Some(path) = dev.config.get("recording_path").and_then(|v| v.as_str()) else {
            continue;
        };
        if dev.config.contains_key("recording") {
            anyhow::bail!(
                "can-bridge '{}': set `recording` or `recording_path`, not both",
                dev.id
            );
        }
        let full = base_dir.join(path);
        let text = std::fs::read_to_string(&full).map_err(|e| {
            anyhow::anyhow!(
                "can-bridge '{}': reading recording_path {}: {e}",
                dev.id,
                full.display()
            )
        })?;
        dev.config.remove("recording_path");
        dev.config
            .insert("recording".into(), serde_yaml::Value::String(text));
    }
    Ok(())
}

/// Build a complete ESP32-classic (Xtensa LX6) dual-core simulation system
/// from an already-parsed `SystemManifest`.
///
/// This is the manifest-driven counterpart to the WASM path in
/// `WasmSimulator::new_from_config_xtensa_esp32`. It:
///   1. Calls `configure_xtensa_esp32` which registers the full ESP32
///      peripheral bank (IRAM/DRAM/Flash/ROM/UART0/SPI0–SPI3/GPIO/…) on a
///      fresh `SystemBus` — the YAML peripherals list is intentionally
///      bypassed because the YAML only documents the memory map; the Rust
///      code is authoritative.
///   2. Calls `attach_esp32_external_devices` to wire any devices declared
///      in `manifest.external_devices` (e.g. the SSD1680 e-paper panel on
///      SPI3) onto the already-configured bus.
///   3. Constructs a real **APP_CPU** (`XtensaLx7::new_app_cpu`) — PRID
///      0xABAB / core 1, starts **halted** until PRO releases it via the
///      silicon boot path (`ets_set_appcpu_boot_addr` / DPORT unstall →
///      `Machine` drains `APPCPU_BOOT_ADDR` and `unhalt()`s core 1). This is
///      the same dual-core model the wasm playground and
///      `e2e_labwired_ereader` use. Arduino-ESP32 / FreeRTOS need that second
///      core (loopTask is pinned to `CONFIG_ARDUINO_RUNNING_CORE=1`).
///
/// `system_path` is only used to resolve any chip descriptor path that
/// still needs to be verified; pass the directory that contains the manifest.
///
/// Returns `(bus, pro_cpu, app_cpu)` so the caller can
/// `Machine::new(pro, bus).with_secondary_cpu(app)` without re-running
/// `configure_xtensa_esp32` (which would clear the bus).
pub fn build_esp32_system_from_manifest(
    manifest: &labwired_config::SystemManifest,
    system_path: &Path,
) -> anyhow::Result<(SystemBus, XtensaLx7, XtensaLx7)> {
    build_esp32_system_from_manifest_with_plugins(manifest, system_path, &|_| None)
}

/// [`build_esp32_system_from_manifest`] with plugin chip lookup: bare chip
/// names not found among the built-ins are offered to `plugin_chips` (chip
/// name → embedded YAML) before giving up.
pub fn build_esp32_system_from_manifest_with_plugins(
    manifest: &labwired_config::SystemManifest,
    system_path: &Path,
    plugin_chips: &dyn Fn(&str) -> Option<&'static str>,
) -> anyhow::Result<(SystemBus, XtensaLx7, XtensaLx7)> {
    let chip_dir = system_path.parent().unwrap_or_else(|| Path::new("."));
    info!("Loading chip descriptor: {}", manifest.chip);
    let chip =
        labwired_config::ChipDescriptor::resolve_with(&manifest.chip, chip_dir, plugin_chips)?;

    let mut bus = SystemBus::new();
    bus.cpu_hz = manifest.cpu_hz.unwrap_or(chip.cpu_hz);
    let pro_cpu = crate::system::xtensa::configure_xtensa_esp32_for_system(&mut bus, manifest)?;
    // The peripheral bank is programmatic, but voltage routes still need the
    // resolved descriptor's electrical data, just as SystemBus::from_config does.
    // Keep absent metadata absent so co-simulation refuses untranscribed levels.
    bus.attach_chip_io_levels(&chip);
    bus.attach_chip_analog_pins(&chip);
    crate::system::xtensa::attach_esp32_external_devices(&mut bus, manifest)?;
    // The peripheral BANK is programmatic (above), but the chip YAML is still
    // where a peripheral's debugger register schema is declared. Without this,
    // every `debug_schema:` on an Xtensa chip is inert and the whole bank
    // inspects as `registers: []`.
    bus.attach_debug_schemas(&chip, &anchor_chip_path(manifest, chip_dir));
    bus.refresh_peripheral_index();
    let app_cpu = XtensaLx7::new_app_cpu();

    Ok((bus, pro_cpu, app_cpu))
}

/// Build the narrow, single-core ESP32-S2 system profile from its chip
/// descriptor. Unlike classic ESP32 and S3, the S2 board profile uses the
/// descriptor's memory and peripheral map directly and does not install a
/// programmatic ESP peripheral bank.
pub fn build_esp32s2_system_from_manifest_with_plugins(
    manifest: &labwired_config::SystemManifest,
    system_path: &Path,
    plugin_chips: &dyn Fn(&str) -> Option<&'static str>,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<(SystemBus, XtensaLx7, u32)> {
    let chip_dir = system_path.parent().unwrap_or_else(|| Path::new("."));
    let chip =
        labwired_config::ChipDescriptor::resolve_with(&manifest.chip, chip_dir, plugin_chips)?;
    if !chip.is_esp32s2() {
        anyhow::bail!("ESP32-S2 builder received chip descriptor '{}'", chip.name);
    }

    let anchored = anchor_chip_path(manifest, chip_dir);
    let mut bus = SystemBus::from_config_with_plugins(&chip, &anchored, plugins)?;
    bus.bit_band_enabled = false;
    bus.attach_debug_schemas(&chip, &anchored);
    bus.refresh_peripheral_index();

    let stack_top = chip
        .ram
        .base
        .checked_add(chip.ram.size)
        .and_then(|top| top.checked_sub(16))
        .and_then(|top| u32::try_from(top).ok())
        .ok_or_else(|| anyhow::anyhow!("ESP32-S2 RAM range cannot provide a 32-bit stack"))?;

    Ok((bus, XtensaLx7::new(), stack_top))
}

/// A copy of `manifest` whose `chip:` is anchored to `chip_dir`, mirroring what
/// [`build_system_bus`] does before `from_config`.
///
/// `SystemBus::resolve_peripheral_path` resolves a chip-relative descriptor path
/// against `manifest.chip`'s directory, so a manifest carrying a chip path
/// relative to ITSELF would resolve descriptors against the process CWD instead.
/// A built-in chip name has no directory and is left as the name — its
/// descriptors come from the embedded registry, not the filesystem.
pub fn anchor_chip_path(
    manifest: &labwired_config::SystemManifest,
    chip_dir: &Path,
) -> labwired_config::SystemManifest {
    let mut anchored = manifest.clone();
    if !labwired_config::is_builtin_chip_spec(&anchored.chip) {
        anchored.chip = chip_dir.join(&anchored.chip).to_string_lossy().into_owned();
    }
    anchored
}

/// Thin wrapper around [`build_esp32_system_from_manifest`] for callers that
/// only have a path.  Parses the manifest from disk and delegates.
pub fn build_esp32_system(system_path: &Path) -> anyhow::Result<(SystemBus, XtensaLx7, XtensaLx7)> {
    info!("Loading ESP32 system manifest: {:?}", system_path);
    let manifest = labwired_config::SystemManifest::from_file(system_path)?;
    build_esp32_system_from_manifest(&manifest, system_path)
}

// ── Shared machine builder ──────────────────────────────────────────────────
//
// One constructor for (chip, system, firmware) → runnable machine plus the
// UART wires a frontend needs. The per-architecture bodies used to be
// copy-pasted into the browser crate and the CLI; they move here one family at
// a time, each ported verbatim from the browser constructor.

mod aarch64;
mod arm;
mod arm7;
mod avr;
mod cortex_a;
mod cortex_r;
mod mips;
mod msp430;
mod pic16;
mod pic18;
mod pic24;
mod riscv;
mod rx;
mod xtensa;

pub use xtensa::esp32s3_flash_backing_size;

/// Named binary blobs a board references (mask ROM images, merged flash, ...).
pub type BlobMap = HashMap<String, Vec<u8>>;

/// Derive the PIC24 package port masks (RA, RB, RC) from a chip's
/// `pic24_gpio` peripherals. A port without a declared `mask` keeps the
/// 44-pin dsPIC33FJ32MC204 default. The 28-pin sibling declares RA0-RA4
/// (`0x001F`), RB0-RB15 (`0xFFFF`) and no PORTC (`0x0000`).
pub fn pic24_port_masks(chip: &labwired_config::ChipDescriptor) -> [u16; 3] {
    let mut masks = [
        crate::cpu::pic24::PORT_A_MASK,
        crate::cpu::pic24::PORT_B_MASK,
        crate::cpu::pic24::PORT_C_MASK,
    ];
    for p in &chip.peripherals {
        if p.r#type != "pic24_gpio" {
            continue;
        }
        let Some(port) = p.config.get("port").and_then(|v| v.as_str()) else {
            continue;
        };
        let idx = match port {
            "a" => 0,
            "b" => 1,
            "c" => 2,
            _ => continue,
        };
        if let Some(mask) = p.config.get("mask").and_then(|v| v.as_u64()) {
            masks[idx] = mask as u16;
        }
    }
    masks
}

/// The image a machine runs.
pub enum FirmwareSource<'a> {
    /// ELF bytes.
    Elf(&'a [u8]),
    /// Raw flash image (ESP fast-boot / rom-boot); `symbols` is an optional
    /// companion ELF used only for symbol resolution.
    FlashImage {
        image: &'a [u8],
        symbols: Option<&'a [u8]>,
    },
}

/// How the machine reaches the application.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BootMode {
    /// Load the image and start at its entry point.
    #[default]
    FastBoot,
    /// Run the chip's real mask ROM from the reset vector.
    RomBoot,
}

/// Frontend-facing knobs that do not change what the machine is.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// Also echo console bytes to the host's stdout (the CLI's default).
    pub echo_uart_stdout: bool,
    /// Restrict host serial input to this named UART. `None` preserves the
    /// legacy broadcast to all UART RX queues. TX is selected independently
    /// by the manifest's `debug_uart` declaration.
    pub uart_rx: Option<String>,
    /// Attach a SEGGER RTT model and capture its up-channel bytes (debug
    /// adapters, IDE consoles). `None` leaves RTT off, as before.
    pub rtt: Option<RttCapture>,
}

/// Where RTT output goes, and the control block if the firmware names one
/// (`_SEGGER_RTT`); `None` scans RAM for it.
#[derive(Debug, Clone)]
pub struct RttCapture {
    pub sink: Arc<Mutex<Vec<u8>>>,
    pub control_block: Option<u32>,
}

type UartRxSources = Vec<Arc<Mutex<VecDeque<u8>>>>;

/// Wire the host-side streams the options ask for (RTT capture, serial input)
/// before constructing the CPU, so an unavailable port cannot silently swallow
/// input or redirect it to another peripheral.
fn wire_host_streams(bus: &mut SystemBus, options: &BuildOptions) -> anyhow::Result<UartRxSources> {
    if let Some(rtt) = &options.rtt {
        bus.attach_segger_rtt(rtt.control_block);
        bus.attach_rtt_sink(Some(rtt.sink.clone()), false);
    }
    uart_rx_sources(bus, options)
}

fn uart_rx_sources(bus: &SystemBus, options: &BuildOptions) -> anyhow::Result<UartRxSources> {
    match options.uart_rx.as_deref() {
        None => Ok(bus.attach_uart_rx_source()),
        Some(name) => bus
            .attach_uart_rx_source_named(name)
            .map(|source| vec![source])
            .ok_or_else(|| anyhow::anyhow!("UART receive source {name:?} is unavailable")),
    }
}

/// Everything [`build_machine`] needs.
pub struct BuildRequest<'a> {
    pub chip: &'a labwired_config::ChipDescriptor,
    /// The board manifest. `chip` inside it must already be the absolute
    /// descriptor path (as [`build_system_bus`] rewrites it), because peripheral
    /// descriptor paths resolve relative to it.
    pub system: &'a labwired_config::SystemManifest,
    pub firmware: FirmwareSource<'a>,
    pub boot: BootMode,
    /// Mask ROM images, under the names the browser passes them:
    /// `esp32c3_irom` / `esp32c3_drom` (ESP32-C3) and `esp32s3_irom` /
    /// `esp32s3_drom` (ESP32-S3). Required by the flash-image boots, optional
    /// on an ESP ELF fast boot, ignored elsewhere.
    pub blobs: &'a BlobMap,
    pub options: BuildOptions,
}

/// The console capture and RX feeders attached at construction.
pub struct UartWires {
    /// Console TX bytes (the board console the host is plugged into).
    pub sink: Arc<Mutex<Vec<u8>>>,
    /// Selected UART RX queues; bytes pushed here reach firmware.
    pub rx: Vec<Arc<Mutex<VecDeque<u8>>>>,
}

/// A constructed, loaded machine and its wiring.
pub struct BuiltMachine {
    pub machine: Box<dyn crate::session::machine::SessionMachine>,
    pub uart: UartWires,
    pub board_io: Vec<labwired_config::BoardIoBinding>,
    pub arch: labwired_config::Arch,
    /// The ELF (or the companion symbols ELF) for symbol resolution; empty when
    /// the image carries none.
    pub firmware_bytes: Vec<u8>,
}

/// Build a runnable machine from a chip, its board manifest, and firmware.
///
/// Dispatch goes through [`machine_family`], the one architecture policy: a
/// chip declaring no architecture is refused rather than guessed as Cortex-M.
///
/// | family | firmware + boot | path |
/// |---|---|---|
/// | Cortex-M | `Elf` + `FastBoot` | ELF load, no reset |
/// | RISC-V | `Elf` + `FastBoot` | ELF at its entry, SP at top of RAM |
/// | RISC-V (C3) | `FlashImage` + `FastBoot` | 2nd-stage bootloader entered directly |
/// | RISC-V (C3) | `FlashImage` + `RomBoot` | mask ROM from the reset vector |
/// | ESP32-S3 | `Elf` + `FastBoot` | `boot::esp32s3::fast_boot` |
/// | ESP32-S3 | `FlashImage` + `RomBoot` | mask ROM, MMU XIP, dual core |
/// | ESP32 | `Elf` + `FastBoot` | ELF at its entry, dual core |
/// | AVR | `Elf` + `FastBoot` | ELF into the CPU's own flash |
///
/// Any other combination is an error saying so ("not supported: ..." for a
/// boot path the engine has no constructor for); nothing falls back to a
/// different path.
pub fn build_machine(req: BuildRequest<'_>) -> anyhow::Result<BuiltMachine> {
    build_machine_with_plugins(req, &[])
}

/// [`build_machine`] with an out-of-tree chip plugin registry. Plugins are
/// offered each configured peripheral before the in-tree factories.
pub fn build_machine_with_plugins(
    req: BuildRequest<'_>,
    plugins: &[&dyn crate::plugin::ChipPlugin],
) -> anyhow::Result<BuiltMachine> {
    match machine_family(req.chip)? {
        MachineFamily::CortexM => arm::build(req, plugins),
        MachineFamily::CortexA => cortex_a::build(req, plugins),
        MachineFamily::CortexR => cortex_r::build(req, plugins),
        MachineFamily::Arm7Tdmi => arm7::build(req, plugins),
        MachineFamily::RiscV => riscv::build(req, plugins),
        MachineFamily::Xtensa => xtensa::build(req, plugins),
        MachineFamily::Avr => avr::build(req, plugins),
        MachineFamily::Pic24 => pic24::build(req, plugins),
        MachineFamily::Pic18 => pic18::build(req, plugins),
        MachineFamily::Pic16 => pic16::build(req, plugins),
        MachineFamily::Aarch64 => aarch64::build(req, plugins),
        MachineFamily::Rx => rx::build(req, plugins),
        MachineFamily::Mips => mips::build(req, plugins),
        MachineFamily::Msp430 => msp430::build(req, plugins),
    }
}

#[cfg(test)]
mod host_stream_tests {
    use super::*;

    #[test]
    fn wire_host_streams_attaches_an_rtt_model_with_the_requested_sink() {
        let mut bus = SystemBus::new();
        let sink = Arc::new(Mutex::new(Vec::new()));
        let options = BuildOptions {
            rtt: Some(RttCapture {
                sink: sink.clone(),
                control_block: None,
            }),
            ..Default::default()
        };
        wire_host_streams(&mut bus, &options).unwrap();
        sink.lock().unwrap().extend_from_slice(b"rtt");
        assert_eq!(bus.drain_rtt_output(), b"rtt");
    }

    #[test]
    fn wire_host_streams_leaves_rtt_off_by_default() {
        let mut bus = SystemBus::new();
        wire_host_streams(&mut bus, &BuildOptions::default()).unwrap();
        assert!(bus.segger_rtt_status().is_none());
    }
}

#[cfg(test)]
mod esp32_input_threshold_tests {
    use super::build_esp32_system_from_manifest;
    use crate::cosim::{CosimSignalValue, CosimSignals, SignalRouter};
    use labwired_config::{CosimAdapter, CosimModelConfig, SystemManifest};
    use std::collections::HashMap;
    use std::path::Path;

    #[test]
    fn classic_esp32_hosted_bus_carries_the_descriptor_adc_pad_map() {
        // The programmatic bank bypasses `from_config`, which is where the
        // `analog_pins:` table used to be loaded. GPIO34 is SAR ADC1_CH6 in
        // esp32.yaml; GPIO2 has no ADC1 function there.
        let manifest: SystemManifest =
            serde_yaml::from_str("name: esp32-analog-pads\nchip: esp32\n").expect("parse manifest");
        let (mut bus, _, _) = build_esp32_system_from_manifest(&manifest, Path::new("system.yaml"))
            .expect("build classic ESP32");
        assert!(bus.set_analog_pad_mv("GPIO34", 1_650), "GPIO34 is ADC1_CH6");
        assert!(
            !bus.set_analog_pad_mv("GPIO2", 1_650),
            "GPIO2 is not on the map"
        );
    }

    #[test]
    fn classic_esp32_voltage_routes_use_the_descriptor_thresholds() {
        // Exercise the programmatic builder used by hosted ESP32 runs, not the
        // generic from_config path, which already copied this electrical data.
        let manifest: SystemManifest =
            serde_yaml::from_str("name: esp32-voltage-inputs\nchip: esp32\n")
                .expect("parse manifest");
        let (mut bus, _, _) = build_esp32_system_from_manifest(&manifest, Path::new("system.yaml"))
            .expect("build classic ESP32");
        // Binding knows every analog output carries volts. Apply sampled F64
        // voltages directly: no firmware or external analog solver is needed.
        let model = CosimModelConfig {
            id: "voltage_probe".into(),
            adapter: CosimAdapter::Analog,
            model: None,
            step_ns: 1_000,
            inputs: HashMap::new(),
            outputs: HashMap::from([
                ("v_clk".into(), "board.gpio_in.gpio32".into()),
                ("v_dt".into(), "board.gpio_in.gpio33".into()),
            ]),
            config: HashMap::new(),
        };
        let (mut router, errors) = SignalRouter::bind(&[model], &bus);
        assert!(errors.is_empty(), "analog pin routes must bind: {errors:?}");
        assert!(!router.is_empty());

        // ESP32 at 3.3 V: VIL = 0.825 V, VIH = 2.475 V. Between the thresholds,
        // preserve the previous state. Distinct levels also catch pin aliasing.
        for (clk_volts, dt_volts, clk_high, dt_high) in [
            (0.0, 3.3, false, true),
            (2.4, 0.9, false, true),
            (2.5, 0.8, true, false),
            (0.9, 2.4, true, false),
            (0.8, 2.5, false, true),
        ] {
            let signals = CosimSignals::from([
                (
                    "board.gpio_in.gpio32".into(),
                    CosimSignalValue::F64(clk_volts),
                ),
                (
                    "board.gpio_in.gpio33".into(),
                    CosimSignalValue::F64(dt_volts),
                ),
            ]);
            let errors = router.apply(&mut bus, &signals, 0);
            assert!(errors.is_empty(), "voltage application failed: {errors:?}");
            let gpio = bus
                .peripherals
                .iter()
                .find(|entry| entry.name == "gpio")
                .expect("classic ESP32 GPIO peripheral");
            assert_eq!(
                gpio.dev.read_gpio_input(32),
                Some(clk_high),
                "GPIO32 at {clk_volts} V"
            );
            assert_eq!(
                gpio.dev.read_gpio_input(33),
                Some(dt_high),
                "GPIO33 at {dt_volts} V"
            );
        }
    }
}

#[cfg(test)]
mod esp32_clock_tests {
    use super::{
        build_esp32_system_from_manifest, build_machine, BlobMap, BootMode, BuildOptions,
        BuildRequest, FirmwareSource,
    };
    use crate::bus::Bus;
    use crate::cosim::CosimSession;
    use labwired_config::{ChipDescriptor, SystemManifest};
    use std::path::Path;

    fn inputs() -> (ChipDescriptor, SystemManifest) {
        let chip = serde_yaml::from_str(include_str!("../../../../configs/chips/esp32.yaml"))
            .expect("ESP32 chip descriptor");
        let manifest = serde_yaml::from_str(
            r#"
name: esp32-clock
chip: esp32
cosim_models:
  - id: pad
    adapter: analog
    step_ns: 1000
    outputs: { pad: board.gpio_in.gpio18 }
    config:
      netlist_text: |
        Vpad pad 0 dc 3.3
        Rload pad 0 10k
      probes: { pad: "v(pad)" }
"#,
        )
        .expect("analog clock manifest");
        (chip, manifest)
    }

    #[test]
    fn classic_esp32_clock_reaches_hosted_cosim_and_peripheral_registration() {
        let (chip, mut manifest) = inputs();
        for override_hz in [None, Some(chip.cpu_hz / 2)] {
            manifest.cpu_hz = override_hz;
            let expected_hz = override_hz.unwrap_or(chip.cpu_hz);
            let (mut bus, _, _) =
                build_esp32_system_from_manifest(&manifest, Path::new("system.yaml"))
                    .expect("hosted ESP32 constructor");
            let cosim = CosimSession::new(&manifest.cosim_models, Path::new("."), &bus)
                .expect("analog routes bind")
                .expect("analog model exists");
            assert_eq!(cosim.cpu_hz(), expected_hz, "hosted analog clock");

            // APB timer 0, 8-bit PWM, divider 1, duty 50%. The first pulse
            // latches at overflow. Its edges must use the clock that was
            // present when the constructor registered LEDC on the bus.
            bus.write_u32(0x3ff5_9140, 8 | (256 << 5) | (1 << 25))
                .unwrap();
            bus.write_u32(0x3ff5_9000, 1 << 2).unwrap();
            bus.write_u32(0x3ff5_9008, 128 << 4).unwrap();
            bus.write_u32(0x3ff5_900c, 1 << 31).unwrap();
            let index = bus.find_peripheral_index_by_name("ledc").expect("LEDC");
            let ledc = &mut bus.peripherals[index].dev;
            let period_cycles = 256 * expected_hz / 80_000_000;
            ledc.sync_to(period_cycles + 1);
            assert!(
                ledc.wire_lines().expect("LEDC pad wire").level(0),
                "LEDC pulse rises at selected clock"
            );
            ledc.sync_to(period_cycles + period_cycles / 2 + 1);
            assert!(
                !ledc.wire_lines().expect("LEDC pad wire").level(0),
                "LEDC pulse falls at selected clock"
            );
        }
    }

    #[test]
    fn classic_esp32_clock_reaches_session_cosimulation() {
        let (chip, mut manifest) = inputs();
        let firmware = include_bytes!("../../../../tests/fixtures/tier1/esp32.elf");
        let blobs = BlobMap::new();
        for override_hz in [None, Some(chip.cpu_hz / 2)] {
            manifest.cpu_hz = override_hz;
            let built = build_machine(BuildRequest {
                chip: &chip,
                system: &manifest,
                firmware: FirmwareSource::Elf(firmware),
                boot: BootMode::FastBoot,
                blobs: &blobs,
                options: BuildOptions::default(),
            })
            .expect("session ESP32 constructor");
            let cosim = built
                .machine
                .bind_cosim(&manifest.cosim_models, Path::new("."))
                .expect("analog routes bind")
                .expect("analog model exists");
            assert_eq!(cosim.cpu_hz(), override_hz.unwrap_or(chip.cpu_hz));
        }
    }
}
