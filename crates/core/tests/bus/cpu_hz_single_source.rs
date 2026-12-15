// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The simulated CPU clock has ONE home: `ChipDescriptor::cpu_hz`, overridable
//! per board by `SystemManifest::cpu_hz`.
//!
//! It used to have four. The declarative-device attach arms defaulted to a flat
//! `80_000_000`, the WS2812 kit to `160_000_000`, and the TypeScript emitter
//! chose between those same two numbers by comparing the board name against the
//! string `"esp32c3"`. Ten system manifests declared a `cpu_hz:` that serde
//! silently dropped, because `SystemManifest` had no such field; `arduino-nano`
//! declared its 16 MHz under a `clock:` key that did not exist either.
//!
//! Nothing failed when those disagreed. A DHT22 converts its datasheet
//! microseconds to simulated cycles with this number, so a device told 80 MHz
//! on a 16 MHz part stretches every bit cell by five and the firmware decodes
//! noise — a wrong answer from an oracle, which is the one failure mode this
//! simulator cannot have.
//!
//! These tests are the guard. They are written against the corpus and the
//! public attach path, not against the code that resolves the clock, so they
//! fail if a chip stops declaring one, if a manifest key goes back to being
//! ignored, or if the resolution order is reordered.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::peripherals::components::declarative_gpio::DeclarativeGpioDevice;
use std::path::PathBuf;

fn configs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../configs")
}

fn yaml_files(sub: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(configs_dir().join(sub))
        .unwrap_or_else(|e| panic!("read configs/{sub}: {e}"))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    out.sort();
    assert!(!out.is_empty(), "configs/{sub} holds no YAML");
    out
}

/// Every chip in the corpus states the clock it runs at.
///
/// The field defaults to `0` so an out-of-tree descriptor written before it
/// existed still loads; in-tree, `0` means someone added a chip and left the
/// engine guessing, which is what this catches.
#[test]
fn every_chip_descriptor_declares_a_cpu_hz() {
    let mut undeclared = Vec::new();
    for path in yaml_files("chips") {
        let chip = ChipDescriptor::from_file(&path)
            .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        if chip.cpu_hz == 0 {
            undeclared.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    assert!(
        undeclared.is_empty(),
        "these chip descriptors declare no `cpu_hz:` — add one (the clock the \
         simulator runs that part at, in Hz) so self-timed devices on the board \
         are not handed a guess: {undeclared:?}"
    );
}

/// No system manifest carries a top-level key the engine throws away.
///
/// `arduino-nano.yaml` spelled its clock `clock: {cpu_hz: …}`. Serde ignored the
/// whole block and nothing reported it, so the board looked configured and was
/// not. `deny_unknown_fields` would catch this at load time, but it would also
/// reject manifests the hosted runner receives from older clients, so the guard
/// lives here instead — over the corpus we own.
#[test]
fn system_manifests_declare_no_key_the_engine_ignores() {
    // Every field `SystemManifest` models. Add a field there → add it here.
    const MODELLED: &[&str] = &[
        "schema_version",
        "name",
        "chip",
        "cpu_hz",
        "memory_overrides",
        "external_devices",
        "parts",
        "cosim_models",
        "motor_models",
        "board_io",
        "debug_uart",
        "wifi_ap",
        "peripherals",
        "walk_deleted",
    ];

    // Keys the engine ignores TODAY, each with the day it dies. This is not a
    // free pass: the entry below is a documented, cross-repo-planned feature,
    // and it is the only shape allowed here — a scalar typo like the
    // `clock: {cpu_hz: …}` this test was written for still fails.
    //
    // `connectors` — the nine maker-board manifests (including nano-33-iot,
    // metro-m4, arduino-uno-r4-minima, teensy-41, stm32f7-discovery) carry a
    // `connectors: [{type: uart, peripheral: …, endpoint: host_console}]`
    // block. It is specified in `docs/configuration_reference.md`
    // § "External Device Connections (Planned)", the superproject's board
    // carry-over explicitly expects core to parse it ("Remove this entry the
    // day core parses `connectors`"), and the boards' consoles work through
    // the existing defaults meanwhile. DELETE this entry the day
    // `SystemManifest` grows the field (and add the field to MODELLED above).
    const PLANNED_UNMODELLED: &[&str] = &["connectors"];

    let mut stray: Vec<String> = Vec::new();
    for path in yaml_files("systems") {
        let text = std::fs::read_to_string(&path).expect("read manifest");
        let doc: serde_yaml::Value =
            serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        let Some(map) = doc.as_mapping() else {
            continue;
        };
        for key in map.keys().filter_map(|k| k.as_str()) {
            if !MODELLED.contains(&key) && !PLANNED_UNMODELLED.contains(&key) {
                stray.push(format!(
                    "{}: {key}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    assert!(
        stray.is_empty(),
        "these manifests declare top-level keys `SystemManifest` does not model, \
         so the engine reads none of them: {stray:?}"
    );
}

/// A data pin each chip family actually has, for the DHT22 to hang off.
fn data_pin(chip_yaml: &str) -> &'static str {
    match chip_yaml {
        "esp32c3.yaml" => "GPIO8",
        _ => "PA8",
    }
}

/// Build a bus for `chip_yaml` with one DHT22 and return the clock it got.
/// `manifest_clock` and `device_clock` are the two overrides under test.
fn dht22_clock(chip_yaml: &str, manifest_clock: Option<u64>, device_clock: Option<u64>) -> u64 {
    let chip = ChipDescriptor::from_file(configs_dir().join("chips").join(chip_yaml))
        .expect("read chip descriptor");
    let pin = data_pin(chip_yaml);
    let manifest_line = manifest_clock
        .map(|hz| format!("cpu_hz: {hz}\n"))
        .unwrap_or_default();
    let device_line = device_clock
        .map(|hz| format!("      cpu_hz: {hz}\n"))
        .unwrap_or_default();
    let manifest: SystemManifest = serde_yaml::from_str(&format!(
        r#"
name: "clock-resolution"
chip: "../chips/{chip_yaml}"
{manifest_line}external_devices:
  - id: "sensor"
    type: "dht22"
    connection: "gpio"
    config:
      data_pin: "{pin}"
{device_line}board_io: []
"#
    ))
    .expect("parse manifest");

    let bus = SystemBus::from_config(&chip, &manifest).expect("build bus");
    let sensors: Vec<&DeclarativeGpioDevice> =
        bus.gpio_devices_of::<DeclarativeGpioDevice>().collect();
    assert_eq!(sensors.len(), 1, "exactly one DHT22 attached");
    sensors[0].cpu_hz()
}

/// With nothing else declared, a self-timed device runs off the chip's clock.
///
/// The STM32F103 is 72 MHz. Before the descriptor carried it, this device was
/// handed the attach arm's flat 80 MHz — an 11% timing error on every bit cell,
/// on a device whose entire job is to time bit cells.
#[test]
fn chip_clock_reaches_a_self_timed_device() {
    assert_eq!(dht22_clock("stm32f103.yaml", None, None), 72_000_000);
    assert_eq!(dht22_clock("esp32c3.yaml", None, None), 160_000_000);
}

/// The clock a board declares is the clock, whatever the part's rating says.
///
/// Three chips whose real clocks are nowhere near the 80 MHz every board used
/// to be handed: the ATmega328P at 16 MHz (five times slower), the RP2040 at
/// 125 MHz, and the STM32H735 at 550 MHz (nearly seven times faster). The
/// assertion is at the descriptor rather than through an attached device
/// because the AVR has no GPIO output register the one-wire primitive can bind
/// to, so a DHT22 cannot be placed on it in the engine at all today.
#[test]
fn chip_descriptors_carry_the_real_clock_not_the_old_flat_default() {
    let clock = |f: &str| {
        ChipDescriptor::from_file(configs_dir().join("chips").join(f))
            .expect("read chip descriptor")
            .cpu_hz
    };
    assert_eq!(clock("atmega328p.yaml"), 16_000_000);
    assert_eq!(clock("stm32h735.yaml"), 550_000_000);
    assert_eq!(clock("rp2040.yaml"), 125_000_000);
}

/// A board that runs the part slower than its rating says so, and is believed.
///
/// This is the NUCLEO-L476RG case: an 80 MHz part whose firmware never leaves
/// the 4 MHz MSI reset clock. The board has declared that for a long time; until
/// `SystemManifest::cpu_hz` existed, serde dropped the line.
#[test]
fn manifest_clock_overrides_the_chip() {
    assert_eq!(
        dht22_clock("stm32l476.yaml", None, None),
        80_000_000,
        "chip default is the rated clock"
    );
    assert_eq!(
        dht22_clock("stm32l476.yaml", Some(4_000_000), None),
        4_000_000,
        "the board's declared clock wins over the chip's rating"
    );
}

/// The clocks the shipped manifests declare are the clocks they now get.
///
/// Not a synthetic manifest: these are the corpus files, read from disk,
/// through the same loader the CLI and the browser use. The corpus writes
/// hertz with underscores (`160_000_000`), which YAML hands to serde as a
/// *string* — so this is also the proof that the lax parse is what makes those
/// lines mean anything.
#[test]
fn shipped_manifests_parse_the_clock_they_declare() {
    let manifest = |f: &str| {
        SystemManifest::from_file(configs_dir().join("systems").join(f))
            .unwrap_or_else(|e| panic!("load {f}: {e}"))
    };
    assert_eq!(
        manifest("nucleo-l476rg.yaml").cpu_hz,
        Some(4_000_000),
        "the MSI reset clock this board documents in a comment is now read"
    );
    assert_eq!(
        manifest("esp32c3-devkit.yaml").cpu_hz,
        Some(160_000_000),
        "underscored hertz survive the parse"
    );
    assert_eq!(
        manifest("arduino-nano.yaml").cpu_hz,
        Some(16_000_000),
        "was nested under a `clock:` key nothing modelled"
    );
}

/// A `config.cpu_hz` on the placed device still beats everything.
///
/// This is what the diagram emitter writes, so every lab compiled today takes
/// this path and behaves exactly as it did before the chip carried a clock.
#[test]
fn explicit_device_clock_beats_board_and_chip() {
    assert_eq!(
        dht22_clock("stm32l476.yaml", Some(4_000_000), Some(8_000_000)),
        8_000_000
    );
}

/// The engine's own ESP32 clock constants and the chip descriptors must agree.
///
/// These constants are what the UART divisor, the SPI bit time and the systimer
/// are computed from. If a descriptor said one thing and the peripheral another,
/// the board's serial output and its DHT22 would disagree about how long a
/// microsecond is — and the descriptor's number would be the plausible lie.
#[test]
fn esp_chip_descriptors_match_the_engine_constants() {
    let clock = |f: &str| {
        ChipDescriptor::from_file(configs_dir().join("chips").join(f))
            .expect("read chip descriptor")
            .cpu_hz
    };
    assert_eq!(
        clock("esp32c3.yaml"),
        labwired_core::peripherals::esp32c3::uart::CPU_CLOCK_HZ,
        "esp32c3.yaml vs peripherals/esp32c3/uart.rs"
    );
    assert_eq!(
        clock("esp32c3.yaml"),
        labwired_core::peripherals::esp32c3::rtc_timer::CPU_HZ,
        "esp32c3.yaml vs peripherals/esp32c3/rtc_timer.rs"
    );
    // The C6's UART twin is parameterized with its own core clock (160 MHz,
    // not the C3's shared constant by accident): the descriptor and the model
    // constant must not drift, or the baud pacing runs at the wrong rate.
    assert_eq!(
        clock("esp32c6.yaml"),
        labwired_core::peripherals::esp32c6::uart::CPU_CLOCK_HZ,
        "esp32c6.yaml vs peripherals/esp32c6/uart.rs"
    );
    assert_eq!(
        clock("nrf54l15.yaml"),
        u64::from(labwired_core::peripherals::nrf54l::grtc::CPU_HZ_DEFAULT),
        "nrf54l15.yaml vs peripherals/nrf54l/grtc.rs"
    );
    // The S3's core clock does not live in a peripheral: it is carried by
    // `Esp32s3Opts`, which every S3 construction site spreads from
    // `..Esp32s3Opts::default()`. That default is therefore the S3's engine
    // constant, and it is the number the SYSTIMER divides down — so it is
    // pinned here exactly like the C3's.
    assert_eq!(
        clock("esp32.yaml"),
        labwired_core::system::xtensa::ESP32_CPU_CLOCK_HZ,
        "esp32.yaml vs system/xtensa/esp32.rs ESP32_CPU_CLOCK_HZ"
    );
    assert_eq!(
        clock("esp32s3.yaml"),
        u64::from(labwired_core::system::xtensa::Esp32s3Opts::default().cpu_clock_hz),
        "esp32s3.yaml vs Esp32s3Opts::default() in system/xtensa/esp32s3.rs"
    );
    assert_eq!(
        clock("esp32s3.yaml"),
        u64::from(labwired_core::system::xtensa::ESP32S3_CPU_CLOCK_HZ),
        "esp32s3.yaml vs system/xtensa/esp32s3.rs ESP32S3_CPU_CLOCK_HZ"
    );
    // A board that declares its own clock must reach the opts, not just the
    // descriptor: `for_chip` is the only path that carries it.
    assert_eq!(
        clock("esp32s3-zero.yaml"),
        u64::from(
            labwired_core::system::xtensa::Esp32s3Opts::for_chip(
                &ChipDescriptor::from_file(configs_dir().join("chips").join("esp32s3-zero.yaml"))
                    .expect("read chip descriptor")
            )
            .cpu_clock_hz
        ),
        "esp32s3-zero.yaml vs Esp32s3Opts::for_chip"
    );
}

/// The S3's SYSTIMER must keep simulated time at the rate the part runs at.
///
/// This is the user-visible half of the pin above: SYSTIMER divides the CPU
/// cycle stream by `cpu_clock_hz / 16 MHz`, and `sim_time_us` — the counter
/// esp-idf's `esp_timer` and esp-hal's `Delay` read — is that tick count over
/// 16. With the opts stuck at 80 MHz while the part (and TIMG0, and every
/// board YAML) runs at 240, the divider was 5 instead of 15 and firmware saw
/// every microsecond elapse three times too fast: a one-second delay returned
/// after a third of a second of modelled time.
///
/// Asserted through the production wiring — `configure_xtensa_esp32s3` →
/// peripheral config → factory → model — so a field that is set but never
/// threaded still fails.
#[test]
fn esp32s3_systimer_keeps_time_at_the_declared_core_clock() {
    use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3Opts};

    let chip = ChipDescriptor::from_file(configs_dir().join("chips").join("esp32s3.yaml"))
        .expect("read chip descriptor");

    let mut bus = SystemBus::new();
    let _wiring = configure_xtensa_esp32s3(&mut bus, &Esp32s3Opts::for_chip(&chip));

    // Exactly one second of CPU cycles at the clock the chip declares.
    bus.set_current_cycle(chip.cpu_hz);

    let systimer = bus
        .peripherals
        .iter()
        .find(|p| p.name == "systimer")
        .expect("configure_xtensa_esp32s3 registers a systimer");

    assert_eq!(
        systimer.dev.sim_time_us(),
        Some(1_000_000),
        "one second of CPU cycles at the declared {} Hz must read as 1 s of \
         simulated time; a wrong divider makes esp_timer_get_time lie by that ratio",
        chip.cpu_hz
    );
}

/// Build an ESP32-S3 bus via the programmatic Xtensa path (`configure_xtensa_esp32s3`
/// + `attach_esp32_external_devices`) and return `(bus_cpu_hz, device_cpu_hz, systimer_us_at_1s)`.
fn esp32s3_device_clock(
    device_type: &str,
    pin_config: &str,
    manifest_clock: Option<u64>,
    device_clock: Option<u64>,
) -> (u64, u64, Option<u64>) {
    use labwired_core::system::xtensa::{
        attach_esp32_external_devices, configure_xtensa_esp32s3, Esp32s3Opts,
    };

    let chip = ChipDescriptor::from_file(configs_dir().join("chips").join("esp32s3.yaml"))
        .expect("read esp32s3 chip descriptor");
    let manifest_line = manifest_clock
        .map(|hz| format!("cpu_hz: {hz}\n"))
        .unwrap_or_default();
    let device_line = device_clock
        .map(|hz| format!("      cpu_hz: {hz}\n"))
        .unwrap_or_default();
    let manifest: SystemManifest = serde_yaml::from_str(&format!(
        r#"
name: "esp32s3-clock-resolution"
chip: "../chips/esp32s3.yaml"
{manifest_line}external_devices:
  - id: "dev0"
    type: "{device_type}"
    connection: "gpio"
    config:
{pin_config}{device_line}board_io: []
"#
    ))
    .expect("parse manifest");

    let mut bus = SystemBus::new();
    let opts = Esp32s3Opts::for_system(&chip, &manifest);
    let _wiring = configure_xtensa_esp32s3(&mut bus, &opts);
    attach_esp32_external_devices(&mut bus, &manifest).expect("attach external devices");

    let expected_bus_hz = manifest_clock.unwrap_or(chip.cpu_hz);
    bus.set_current_cycle(expected_bus_hz);
    let systimer_us = bus
        .peripherals
        .iter()
        .find(|p| p.name == "systimer")
        .and_then(|p| p.dev.sim_time_us());

    let devices: Vec<&DeclarativeGpioDevice> =
        bus.gpio_devices_of::<DeclarativeGpioDevice>().collect();
    assert_eq!(devices.len(), 1, "exactly one {device_type} attached");
    (bus.cpu_hz, devices[0].cpu_hz(), systimer_us)
}

/// Programmatic ESP32-S3 buses skip `SystemBus::from_config`, so `bus.cpu_hz`
/// used to stay `0` and every self-timed external device silently fell back to
/// `DEFAULT_DEVICE_CPU_HZ` (80 MHz) instead of inheriting the 240 MHz system
/// clock — a 3x timing error on HC-SR04 echo pulses, DHT22 bit cells, etc.
#[test]
fn esp32s3_external_devices_inherit_system_cpu_hz() {
    let hcsr04_pins = "      trig_pin: \"GPIO4\"\n      echo_pin: \"GPIO5\"\n";
    let dht22_pins = "      data_pin: \"GPIO6\"\n";

    // Chip default (240 MHz) reaches both HC-SR04 and DHT22 when neither the
    // manifest nor the device placement specifies `cpu_hz`.
    assert_eq!(
        esp32s3_device_clock("hc-sr04", hcsr04_pins, None, None),
        (240_000_000, 240_000_000, Some(1_000_000)),
        "HC-SR04 without device cpu_hz must inherit ESP32-S3 240 MHz chip clock"
    );
    assert_eq!(
        esp32s3_device_clock("dht22", dht22_pins, None, None),
        (240_000_000, 240_000_000, Some(1_000_000)),
        "DHT22 without device cpu_hz must inherit ESP32-S3 240 MHz chip clock"
    );

    // Manifest `cpu_hz:` override wins over the chip rating for bus, device,
    // and SYSTIMER alike.
    assert_eq!(
        esp32s3_device_clock("hc-sr04", hcsr04_pins, Some(160_000_000), None),
        (160_000_000, 160_000_000, Some(1_000_000)),
        "manifest cpu_hz override must propagate to bus, device, and SYSTIMER"
    );

    // Explicit per-device `config.cpu_hz` still wins over the bus clock.
    assert_eq!(
        esp32s3_device_clock("hc-sr04", hcsr04_pins, Some(240_000_000), Some(80_000_000)),
        (240_000_000, 80_000_000, Some(1_000_000)),
        "explicit device config.cpu_hz must still override the bus clock"
    );
}

/// Classic ESP32 programmatic buses (`configure_xtensa_esp32` +
/// `attach_esp32_external_devices`) follow the same resolution order:
/// device `config.cpu_hz` -> manifest `cpu_hz` -> chip `ESP32_CPU_CLOCK_HZ`.
#[test]
fn esp32_classic_external_devices_inherit_system_cpu_hz() {
    use labwired_core::system::xtensa::{attach_esp32_external_devices, configure_xtensa_esp32};

    let run = |manifest_clock: Option<u64>, device_clock: Option<u64>| -> (u64, u64) {
        let manifest_line = manifest_clock
            .map(|hz| format!("cpu_hz: {hz}\n"))
            .unwrap_or_default();
        let device_line = device_clock
            .map(|hz| format!("      cpu_hz: {hz}\n"))
            .unwrap_or_default();
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            r#"
name: "esp32-clock-resolution"
chip: "../chips/esp32.yaml"
{manifest_line}external_devices:
  - id: "sonar"
    type: "hc-sr04"
    connection: "gpio"
    config:
      trig_pin: "GPIO4"
      echo_pin: "GPIO5"
{device_line}board_io: []
"#
        ))
        .expect("parse manifest");

        let mut bus = SystemBus::new();
        let _cpu = configure_xtensa_esp32(&mut bus);
        attach_esp32_external_devices(&mut bus, &manifest).expect("attach external devices");
        let devices: Vec<&DeclarativeGpioDevice> =
            bus.gpio_devices_of::<DeclarativeGpioDevice>().collect();
        assert_eq!(devices.len(), 1, "exactly one HC-SR04 attached");
        (bus.cpu_hz, devices[0].cpu_hz())
    };

    assert_eq!(run(None, None), (240_000_000, 240_000_000));
    assert_eq!(run(Some(160_000_000), None), (160_000_000, 160_000_000));
    assert_eq!(
        run(Some(240_000_000), Some(80_000_000)),
        (240_000_000, 80_000_000)
    );

    // Non-default chip descriptor clock propagates through `build_arduino_elf_machine`
    // when the manifest omits `cpu_hz:`.
    let custom_chip_manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "esp32-custom-chip-clock"
chip: "../chips/esp32.yaml"
external_devices:
  - id: "sonar"
    type: "hc-sr04"
    connection: "gpio"
    config:
      trig_pin: "GPIO4"
      echo_pin: "GPIO5"
board_io: []
"#,
    )
    .expect("parse manifest");
    let built = labwired_core::boot::esp32_arduino::build_arduino_elf_machine(
        &labwired_core::memory::ProgramImage::new(0x4008_0000, labwired_core::Arch::XtensaLx7),
        std::collections::HashMap::new(),
        &custom_chip_manifest,
        &labwired_core::boot::esp32_arduino::ArduinoElfBootOpts {
            chip_cpu_hz: Some(160_000_000),
            ..labwired_core::boot::esp32_arduino::ArduinoElfBootOpts::default()
        },
    )
    .expect("boot arduino esp32 machine with custom chip clock");
    let arduino_devices: Vec<&DeclarativeGpioDevice> = built
        .machine
        .bus
        .gpio_devices_of::<DeclarativeGpioDevice>()
        .collect();
    assert_eq!(arduino_devices.len(), 1);
    assert_eq!(
        (built.machine.bus.cpu_hz, arduino_devices[0].cpu_hz()),
        (160_000_000, 160_000_000),
        "custom classic-ESP32 chip_cpu_hz must reach bus and attached external devices"
    );
}

/// ESP32-S3 timer groups (`timg0_s3`, `timg1_s3`) must divide from the same
/// manifest/chip core clock as SYSTIMER and `bus.cpu_hz`.
#[test]
fn esp32s3_timer_groups_follow_manifest_cpu_hz() {
    use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3Opts};
    use labwired_core::Bus;

    let chip = ChipDescriptor::from_file(configs_dir().join("chips").join("esp32s3.yaml"))
        .expect("read esp32s3 chip descriptor");

    let counts_after_60_cycles = |manifest_clock: Option<u64>| -> (u32, u32) {
        let manifest_line = manifest_clock
            .map(|hz| format!("cpu_hz: {hz}\n"))
            .unwrap_or_default();
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            "name: \"timg-clock\"\nchip: \"../chips/esp32s3.yaml\"\n{manifest_line}external_devices: []\nboard_io: []\n"
        ))
        .expect("parse manifest");

        let mut bus = SystemBus::new();
        let _wiring =
            configure_xtensa_esp32s3(&mut bus, &Esp32s3Opts::for_system(&chip, &manifest));

        // TIMG0 @ 0x6001_F000 and TIMG1 @ 0x6002_0000: enable T0, count up, divider = 2.
        // cpu_per_count = divider * (cpu_clock_hz / 80 MHz):
        //   240 MHz -> 2 * 3 = 6 CPU cycles/count -> 60 cycles = 10 counts
        //   160 MHz -> 2 * 2 = 4 CPU cycles/count -> 60 cycles = 15 counts
        const TIMG0_BASE: u64 = 0x6001_F000;
        const TIMG1_BASE: u64 = 0x6002_0000;
        let t0_config: u32 = (1 << 31) | (1 << 30) | (2 << 13);
        bus.write_u32(TIMG0_BASE, t0_config)
            .expect("write TIMG0 T0CONFIG");
        bus.write_u32(TIMG1_BASE, t0_config)
            .expect("write TIMG1 T0CONFIG");
        // Mirror the machine clock for lazy scheduler-driven timers as
        // well as ticking the legacy peripherals on each cycle.
        for cycle in 1..=60 {
            bus.set_current_cycle(cycle);
            bus.tick_peripherals();
        }
        bus.write_u32(TIMG0_BASE + 0x0C, 1)
            .expect("latch TIMG0 T0UPDATE");
        bus.write_u32(TIMG1_BASE + 0x0C, 1)
            .expect("latch TIMG1 T0UPDATE");
        (
            bus.read_u32(TIMG0_BASE + 0x04).expect("read TIMG0 T0LO"),
            bus.read_u32(TIMG1_BASE + 0x04).expect("read TIMG1 T0LO"),
        )
    };

    assert_eq!(counts_after_60_cycles(None), (10, 10));
    assert_eq!(counts_after_60_cycles(Some(160_000_000)), (15, 15));
}

/// Reject zero, out-of-range, or post-SYSTIMER mismatched `manifest.cpu_hz`
/// overrides on ESP32-S3 rather than silently splitting SYSTIMER from `bus.cpu_hz`,
/// and ensure `Esp32s3Opts { cpu_clock_hz: 0, .. }` resolves consistently to the
/// nominal 240 MHz clock for both bus and SYSTIMER.
#[test]
fn esp32s3_rejects_invalid_or_split_manifest_cpu_hz() {
    use labwired_core::system::xtensa::{
        attach_esp32_external_devices, configure_xtensa_esp32s3, Esp32s3Opts, ESP32S3_CPU_CLOCK_HZ,
    };

    let make_manifest = |cpu_hz: u64| -> SystemManifest {
        serde_yaml::from_str(&format!(
            r#"
name: "esp32s3-invalid-clock"
chip: "../chips/esp32s3.yaml"
cpu_hz: {cpu_hz}
external_devices: []
board_io: []
"#
        ))
        .expect("parse manifest")
    };

    // Zero opts clock resolves to nominal 240 MHz for both bus and SYSTIMER.
    let mut zero_opts_bus = SystemBus::new();
    let _wiring = configure_xtensa_esp32s3(
        &mut zero_opts_bus,
        &Esp32s3Opts {
            cpu_clock_hz: 0,
            ..Esp32s3Opts::default()
        },
    );
    assert_eq!(zero_opts_bus.cpu_hz, u64::from(ESP32S3_CPU_CLOCK_HZ));
    zero_opts_bus.set_current_cycle(u64::from(ESP32S3_CPU_CLOCK_HZ));
    let systimer_us = zero_opts_bus
        .peripherals
        .iter()
        .find(|p| p.name == "systimer")
        .and_then(|p| p.dev.sim_time_us());
    assert_eq!(systimer_us, Some(1_000_000));

    // Invalid manifest overrides fail closed on S3 (zero, sub-APB, non-multiple
    // of 80 MHz APB such as 120 MHz, and > u32::MAX).
    for invalid_hz in [
        0_u64,
        8_000_000,
        40_000_000,
        120_000_000,
        u64::from(u32::MAX) + 1,
    ] {
        let manifest = make_manifest(invalid_hz);
        let mut bus = SystemBus::new();
        let opts = Esp32s3Opts::default().with_manifest_cpu_hz(&manifest);
        let _wiring = configure_xtensa_esp32s3(&mut bus, &opts);
        let err = attach_esp32_external_devices(&mut bus, &manifest)
            .expect_err(&format!("cpu_hz={invalid_hz} must fail closed on ESP32-S3"));
        assert!(
            err.to_string().contains("cpu_hz"),
            "unexpected error for cpu_hz={invalid_hz}: {err}"
        );
    }

    // Mismatch between pre-configured S3 SYSTIMER (240 MHz) and manifest (160 MHz) fails closed.
    let manifest_160 = make_manifest(160_000_000);
    let mut split_bus = SystemBus::new();
    let _wiring = configure_xtensa_esp32s3(&mut split_bus, &Esp32s3Opts::default());
    let err = attach_esp32_external_devices(&mut split_bus, &manifest_160)
        .expect_err("post-SYSTIMER manifest cpu_hz mismatch must fail closed");
    assert!(
        err.to_string().contains("disagrees"),
        "unexpected mismatch error: {err}"
    );

    // Unsupported non-zero chip descriptor clocks fail closed in `try_for_chip`
    // and `try_for_system` when the manifest omits `cpu_hz`, while a legacy
    // descriptor with `cpu_hz == 0` preserves the 240 MHz fallback.
    let mut chip = ChipDescriptor::from_file(configs_dir().join("chips").join("esp32s3.yaml"))
        .expect("read esp32s3 chip descriptor");
    let no_clock_manifest: SystemManifest = serde_yaml::from_str(
        "name: \"esp32s3-chip-clock-check\"\nchip: \"../chips/esp32s3.yaml\"\nexternal_devices: []\nboard_io: []\n",
    )
    .expect("parse manifest");

    chip.cpu_hz = 0;
    assert_eq!(
        Esp32s3Opts::try_for_chip(&chip)
            .expect("omitted chip clock falls back to 240 MHz")
            .cpu_clock_hz,
        ESP32S3_CPU_CLOCK_HZ
    );
    assert_eq!(
        Esp32s3Opts::try_for_system(&chip, &no_clock_manifest)
            .expect("omitted chip & manifest clock falls back to 240 MHz")
            .cpu_clock_hz,
        ESP32S3_CPU_CLOCK_HZ
    );

    for invalid_chip_hz in [40_000_000_u64, 120_000_000, u64::from(u32::MAX) + 1] {
        chip.cpu_hz = invalid_chip_hz;
        assert!(
            Esp32s3Opts::try_for_chip(&chip).is_err(),
            "unsupported chip cpu_hz={invalid_chip_hz} must fail closed in try_for_chip"
        );
        assert!(
            Esp32s3Opts::try_for_system(&chip, &no_clock_manifest).is_err(),
            "unsupported chip cpu_hz={invalid_chip_hz} must fail closed in try_for_system when manifest omits cpu_hz"
        );
        // Valid manifest override still takes precedence over an unsupported chip clock.
        assert_eq!(
            Esp32s3Opts::try_for_system(&chip, &manifest_160)
                .expect("valid manifest override beats chip clock")
                .cpu_clock_hz,
            160_000_000
        );
    }
}
