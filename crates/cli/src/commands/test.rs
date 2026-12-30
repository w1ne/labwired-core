// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! `labwired test` subcommand: run the Tier-1 protocol suite.

use crate::*;
use tracing::warn;

fn itm_capture_enabled(itm_flag: bool, assertions: &[TestAssertion]) -> bool {
    itm_flag
        || assertions
            .iter()
            .any(|a| matches!(a, TestAssertion::ItmContains(_)))
}

fn arm_test_family(
    system: Option<&labwired_config::ResolvedSystem>,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> anyhow::Result<labwired_core::system::arch_policy::MachineFamily> {
    use labwired_core::system::arch_policy::{machine_family, MachineFamily};
    let Some(system) = system else {
        return Ok(MachineFamily::CortexM);
    };
    let chip = system.chip_with_plugins(&crate::plugin_chip_yaml(plugins))?;
    let family = machine_family(&chip)?;
    if !matches!(
        family,
        MachineFamily::CortexM
            | MachineFamily::CortexA
            | MachineFamily::CortexR
            | MachineFamily::Arm7Tdmi
    ) {
        anyhow::bail!("ARM ELF does not match chip '{}' ({family:?})", chip.name);
    }
    Ok(family)
}

/// The declared Cortex-A core for a [`arm_test_family`] `CortexA` run.
#[cfg(feature = "qemu-arm")]
fn arm_test_cortex_a_core(
    system: Option<&labwired_config::ResolvedSystem>,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> anyhow::Result<labwired_core::system::arch_policy::CortexACore> {
    let system = system.ok_or_else(|| anyhow::anyhow!("Cortex-A run needs a system manifest"))?;
    let chip = system.chip_with_plugins(&crate::plugin_chip_yaml(plugins))?;
    labwired_core::system::arch_policy::cortex_a_core(&chip)
}

/// Turn on scheduler-safe CPU idle fast-forward for this `labwired test` run.
///
/// `SimulationConfig::idle_fast_forward_enabled` stays **false** in core's
/// `Default` (see `crates/core/src/config.rs`) so every embedder keeps
/// instruction-for-instruction behaviour unless it explicitly opts in. That
/// guarantee is preserved: this opts in at the *run path*, it does not flip
/// the library default.
///
/// `labwired test` is the hosted simulation runner — the process
/// `services/labwired-builder`'s `/run` endpoint execs for every hosted
/// `labwired_run` — and a firmware that sleeps is the common case there. With
/// the flag off, an ESP32-C3 `vTaskDelay(200)` retires ~32M instructions of an
/// idle FreeRTOS task to produce nothing (~160k instructions per idle
/// millisecond, exactly linear in the delay), which is the bulk of a BLE
/// bring-up's step budget. Fast-forward skips that window to the next
/// scheduler deadline instead. `Machine::try_idle_fast_forward` refuses
/// whenever anything could observe the skipped cycles (cycle-accurate bus,
/// polled logic capture, honored breakpoints, active legacy peripheral ticks)
/// and clamps the skip to the next event/motor deadline, so the FIRMWARE sees
/// the same thing: `interpreted + idle_ff == total_cycles`, and the serial of
/// a C3 BLE bring-up is byte-identical with the flag on and off (measured).
///
/// ⚠️ What it DOES change is `cycles` in result.json. That field is not
/// `Machine::total_cycles`; it is accumulated by a per-step observer
/// (`PerformanceMetrics`), so cycles the CPU skipped while parked are not in
/// it. On the C3 BLE image, reaching the same serial milestone reports
/// 120,356,558 cycles with the flag off and 31,740,172 with it on, for an
/// identical `total_cycles` of 44,646,954. That field is a performance figure
/// only. Every test limit and trigger (`max_cycles`, `after_cycles` stimuli and
/// UART injections) is checked against `Machine::total_cycles`, which idle
/// skips advance, and each advance is capped at the next threshold as a
/// simulated-cycle limit, so fast-forward moves none of them: `max_cycles`
/// bounds device time and a stimulus lands on its cycle with the flag on or
/// off (see `execute_test_loop`).
///
/// Escape hatch (opt-out, not opt-in): `LABWIRED_IDLE_FAST_FORWARD=0` restores
/// per-instruction idling for one run, so a fidelity investigation can diff
/// the two arms without rebuilding the CLI.
///
/// The CLI includes `event-scheduler` by default. A custom
/// `--no-default-features` build must enable it explicitly or the idle skip
/// remains inert (`try_idle_fast_forward` returns zero).
///
/// `LABWIRED_MATRIX_SPEED=1` is still accepted by the Arduino-matrix scripts;
/// it now only asks for the log line, because the setting it used to gate is
/// the default.
///
/// Tick-interval widening is deliberately **not** applied here: under the
/// event-scheduler feature, wide ticks have regressed ESP classic/S3/C3
/// FreeRTOS labs before.
fn apply_run_speed_opts<C: labwired_core::Cpu>(machine: &mut labwired_core::Machine<C>) {
    let opted_out = std::env::var("LABWIRED_IDLE_FAST_FORWARD").as_deref() == Ok("0");
    machine.config.idle_fast_forward_enabled = !opted_out;
    // Cortex-M JIT is opt-in for `labwired test` (same as RISC-V): the
    // interpreter stays the default oracle. Set LABWIRED_CORTEX_M_JIT=1 to
    // retire hot Thumb blocks; WFI / MMIO / IT still fall back.
    let arm_jit = std::env::var("LABWIRED_CORTEX_M_JIT").as_deref() == Ok("1");
    machine.config.cortex_m_jit_enabled = arm_jit;
    machine.bus.config.cortex_m_jit_enabled = arm_jit;
    // Loop traces ride on top of the JIT and are opt-in too: the differential
    // in `crates/cli/tests/cortex_m_loop_trace_lab.rs` runs both sides of
    // LABWIRED_CORTEX_M_JIT_TRACES. Without the JIT armed they are inert.
    let arm_traces = arm_jit && std::env::var("LABWIRED_CORTEX_M_JIT_TRACES").as_deref() == Ok("1");
    machine.config.cortex_m_jit_loop_traces = arm_traces;
    machine.bus.config.cortex_m_jit_loop_traces = arm_traces;
    // Only say so when the setting can actually do something, so the line is
    // never a claim the build cannot honour.
    if cfg!(feature = "event-scheduler") {
        crate::log_ts::eventln!(
            "labwired-cli test: idle_ff={} (event_scheduler=on{})",
            if opted_out { "off" } else { "on" },
            if opted_out {
                ", LABWIRED_IDLE_FAST_FORWARD=0"
            } else {
                ""
            },
        );
    }
}

/// Apply the script's faults to the built bus before the run, logging any that
/// could not be applied. Returns the provisional evidence; runtime-observed
/// outcomes (and the require_fault_fired gate) are finalised after the run in
/// execute_test_loop.
fn handle_faults(
    bus: &mut labwired_core::bus::SystemBus,
    faults: &[labwired_config::FaultSpec],
) -> Vec<labwired_cli::faults::FaultEvidence> {
    if faults.is_empty() {
        return Vec::new();
    }
    let evidence = labwired_cli::faults::apply_faults(bus, faults);
    for e in &evidence {
        if let Some(err) = &e.error {
            error!(
                "fault '{}' ({}) could not be applied: {}",
                e.id, e.kind, err
            );
        }
    }
    evidence
}

/// Encode the public CLI exit contract for best-effort API metering.
fn metering_exit_status(exit_code: &ExitCode) -> i32 {
    if *exit_code == ExitCode::from(EXIT_PASS) {
        0
    } else if *exit_code == ExitCode::from(EXIT_ASSERT_FAIL) {
        1
    } else if *exit_code == ExitCode::from(EXIT_RUNTIME_ERROR) {
        3
    } else {
        2
    }
}

use super::esp32_boot_state::{esp_appdesc_page_offset, resolve_esp_partitions_bin};

/// True when the system manifest at `sys_path` targets the ESP32-C3. Reads the
/// manifest and its referenced chip descriptor; any load failure → false (fall
/// back to requiring firmware). Mirrors the C3 detection used on the fast-boot
/// path.
fn system_is_esp32c3(
    system: &labwired_config::ResolvedSystem,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> bool {
    system
        .chip_with_plugins(&crate::plugin_chip_yaml(plugins))
        .map(|c| c.name == "esp32c3")
        .unwrap_or(false)
}

/// True when the system targets an ESP32-S3 die. `is_esp32s3` (not `== "esp32s3"`)
/// so shipped board variants — `esp32s3-zero` &c. — resolve to the same silicon,
/// exactly as the ELF-bearing rom-boot arm selects its machine.
fn system_is_esp32s3(
    system: &labwired_config::ResolvedSystem,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> bool {
    system
        .chip_with_plugins(&crate::plugin_chip_yaml(plugins))
        .map(|c| c.is_esp32s3())
        .unwrap_or(false)
}

/// Which chip family's ELF-less faithful rom-boot machine a firmware-less
/// request selects. Every other missing-firmware case is still a config error:
/// only these two families have a mask-ROM machine that can boot with the flash
/// image alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoElfRomBootChip {
    Esp32c3,
    Esp32s3,
}

/// Select the ELF-less rom-boot family for this request, or `None` to fall
/// through to the normal "firmware required" contract.
///
/// Both arms need the SAME two things: the chip's flash-image env pin set (the
/// flash image is the program the mask ROM loads) and a manifest that resolves
/// to that silicon. They differ in what a bare `--resume-snapshot` means:
/// the C3 has a snapshot resume path, the S3 does not (see the Xtensa guard in
/// `run_test`), so an S3 request must actually carry `--rom-boot`.
fn no_elf_rom_boot_chip(
    args: &TestArgs,
    system: Option<&labwired_config::ResolvedSystem>,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> Option<NoElfRomBootChip> {
    let system = system?;
    if (args.rom_boot || args.resume_snapshot.is_some())
        && std::env::var("LABWIRED_ESP32C3_FLASH").is_ok()
        && system_is_esp32c3(system, plugins)
    {
        return Some(NoElfRomBootChip::Esp32c3);
    }
    if args.rom_boot
        && std::env::var("LABWIRED_ESP32S3_FLASH").is_ok()
        && system_is_esp32s3(system, plugins)
    {
        return Some(NoElfRomBootChip::Esp32s3);
    }
    None
}

/// Faithful ESP32-S3 (Xtensa LX7) rom-boot with NO debug ELF — the S3 twin of
/// [`run_c3_rom_boot_no_elf`], and for the same production reason: the hosted
/// compile ships flash images but no `firmware_ref` for rom-boot chips (a
/// multi-MB debug ELF overflows the D1 blob row → SQLITE_TOOBIG), so the builder
/// sends `labwired test --rom-boot` with `LABWIRED_ESP32S3_FLASH` and no ELF.
///
/// Nothing in the S3 machine needs the app ELF. This mirrors the `is_esp32s3 &&
/// args.rom_boot` arm of `run_test` line for line: `configure_xtensa_esp32s3`
/// with `real_reset_boot`, the manifest's external devices, the Faithful
/// boot-mode check, faithful windowed registers. The mask ROM comes from
/// `esp32s3_rom::provision_rom_images()` (explicit `LABWIRED_ESP32S3_ROM`/`_DROM`
/// bins, else the toolchain's ROM ELF — the vendor's mask-ROM dump, not the
/// firmware — else the vendored images embedded at build time), and the
/// application comes out of the flash image through the SPI-flash controller.
/// The ELF arm only ever used `firmware_bytes` for symbol/diagnostic context;
/// here `execute_test_loop` gets an empty slice and those diagnostics degrade
/// gracefully, exactly as on the C3 ELF-less path.
fn esp32s3_rom_boot_flash_size(system: &labwired_config::ResolvedSystem) -> u32 {
    system
        .chip()
        .ok()
        .and_then(|chip| u32::try_from(chip.flash.size).ok())
        .filter(|size| *size > 0)
        .unwrap_or_else(|| labwired_core::system::xtensa::Esp32s3Opts::default().flash_size)
}

/// ROM boot has the same hardware whether an ELF is present for symbols or not.
fn try_esp32s3_rom_boot_opts(
    system: Option<&labwired_config::ResolvedSystem>,
) -> anyhow::Result<labwired_core::system::xtensa::Esp32s3Opts> {
    use labwired_core::system::xtensa::Esp32s3Opts;
    let mut opts = Esp32s3Opts {
        real_reset_boot: true,
        ..Esp32s3Opts::default()
    };
    if let Some(system) = system {
        opts.flash_size = esp32s3_rom_boot_flash_size(system);
        opts = opts.try_with_system(system.chip().ok().as_ref(), &system.manifest)?;
    }
    Ok(opts)
}

#[cfg(test)]
fn esp32s3_rom_boot_opts(
    system: Option<&labwired_config::ResolvedSystem>,
) -> labwired_core::system::xtensa::Esp32s3Opts {
    try_esp32s3_rom_boot_opts(system).expect("valid ESP32-S3 ROM boot opts")
}

/// Keep APP_CPU held at its real reset vector until firmware releases it through
/// SYSTEM_CORE_1_CONTROL_0. Machine owns that edge and schedules both cores.
fn esp32s3_rom_boot_machine(
    mut cpu: labwired_core::cpu::xtensa_lx7::XtensaLx7,
    bus: labwired_core::bus::SystemBus,
) -> labwired_core::Machine<labwired_core::cpu::xtensa_lx7::XtensaLx7> {
    cpu.faithful_windows = true;
    let mut app_cpu = labwired_core::cpu::xtensa_lx7::XtensaLx7::new_app_cpu();
    app_cpu.faithful_windows = true;
    labwired_core::Machine::new(cpu, bus).with_secondary_cpu(app_cpu)
}

#[allow(clippy::too_many_arguments)]
fn run_s3_rom_boot_no_elf(
    args: &TestArgs,
    resolved_limits: &TestLimits,
    system_path: Option<&std::path::PathBuf>,
    system: Option<&labwired_config::ResolvedSystem>,
    assertions: &[TestAssertion],
    faults: &[labwired_config::FaultSpec],
    require_fault_fired: bool,
    stimuli: &[labwired_config::StimulusSpec],
    uart_injections: &[labwired_config::UartInjectionSpec],
    stack_paint: bool,
    chip_mem: Option<crate::resource_report::ChipMemoryMap>,
    semihost_capture: bool,
    itm_flag: bool,
) -> ExitCode {
    use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3BootMode};

    let fail = |msg: String| -> ExitCode {
        error!("{}", msg);
        write_config_error_outputs(args, None, system_path, None, Some(resolved_limits), msg);
        ExitCode::from(EXIT_CONFIG_ERROR)
    };

    // Same guard the ELF Xtensa path carries: the S3 faithful machine populates
    // app regions via bootloader copies during the cold boot, so resuming it
    // needs cache re-derivation work that is deferred. Fail loudly rather than
    // silently restore a partial state.
    if args.resume_snapshot.is_some() {
        return fail(
            "--resume-snapshot is not yet supported for ESP32-S3 (Xtensa); \
             cold-boot with --rom-boot instead"
                .to_string(),
        );
    }

    let Some(system) = system else {
        return fail(
            "ELF-less ESP32-S3 rom-boot needs a resolved system (set inputs.system or \
             inputs.chip)"
                .to_string(),
        );
    };
    let manifest = system.manifest.clone();

    let uart_tx = Arc::new(Mutex::new(Vec::new()));
    // ELF-less rom-boot: RTT is not attached here, so `rtt_contains` on this
    // path reads an empty stream and fails closed rather than silently passing.
    let rtt_tx = Arc::new(Mutex::new(Vec::new()));
    let itm_enabled = itm_capture_enabled(itm_flag, assertions);
    let itm_tx = Arc::new(Mutex::new(Vec::<u8>::new()));
    let metrics = std::sync::Arc::new(labwired_core::metrics::PerformanceMetrics::new());

    let mut bus = labwired_core::bus::SystemBus::new();
    let opts = match try_esp32s3_rom_boot_opts(Some(system)) {
        Ok(opts) => opts,
        Err(e) => return fail(format!("Invalid ESP32-S3 configuration: {e:#}")),
    };
    let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
    if let Ok(chip) = system.chip() {
        bus.attach_chip_io_levels(&chip);
        bus.attach_chip_analog_pins(&chip);
    }
    // Wire matrix kits (INA219, OLED, …) the same way the ELF arm does.
    if let Err(e) =
        labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, &manifest)
    {
        return fail(format!("ESP32-S3 external_devices attach: {e:#}"));
    }
    bus.refresh_peripheral_index();
    if wiring.boot_mode != Esp32s3BootMode::Faithful {
        return fail(
            "--rom-boot needs the real ESP32-S3 boot ROM, but none was found. \
             Install the ESP toolchain or set LABWIRED_ESP32S3_ROM_ELF \
             (or pin LABWIRED_ESP32S3_ROM/_DROM)."
                .to_string(),
        );
    }
    bus.attach_uart_tx_sink(uart_tx.clone(), !args.no_uart_stdout);
    // The ESP32-S3 is a DUAL-core chip and an Arduino sketch's setup()/loop()
    // run on core 1. Booting it single-core does not merely lose the second
    // core: ESP-IDF's `start_other_core` spins `while (!s_cpu_up[1])
    // ets_delay_us(100)` before it ever reaches app_main, so the whole run
    // stalls in the mask ROM's `ets_delay_us` and the console shows only the
    // boot banner. This is the ELF-less rom-boot arm; the `run` command's
    // rom-boot arm has always attached one, which is why the same flash image
    // printed there and stayed silent here.
    //
    // Halted at the ROM reset vector: PRO_CPU releases it by clearing
    // SYSTEM_CORE_1_RESETING, and `Machine` acts on that edge.
    let mut machine = esp32s3_rom_boot_machine(wiring.cpu, bus);
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    // BOTH consoles, because the boot and the sketch do not share one. The mask
    // ROM and the 2nd-stage bootloader talk on UART0 (attached above); an
    // Arduino sketch built with ARDUINO_USB_CDC_ON_BOOT=1 — which is every
    // native-USB S3 board we ship — talks on USB-Serial-JTAG. Tapping only
    // UART0 captures the boot banner and nothing the firmware ever prints, so
    // an assertion on the sketch's own output can only time out. `run` looked
    // fine here only because the USB-Serial-JTAG block echoes to stdout on its
    // own; a sink is what assertions read, and it had none.
    machine.bus.attach_usb_serial_jtag_sink(uart_tx.clone());
    machine.add_observer(metrics.clone());

    let fault_evidence = handle_faults(&mut machine.bus, faults);

    if itm_enabled {
        machine.bus.attach_itm_output(Some(itm_tx.clone()), false);
    }
    // No ELF: keep symbolization bytes empty, but bind result provenance to the exact
    // flash image the S3 machine consumes. Read it before execution and fail closed if
    // the configured image cannot be read.
    let flash_path = match std::env::var("LABWIRED_ESP32S3_FLASH") {
        Ok(path) => std::path::PathBuf::from(path),
        Err(_) => {
            return fail("ELF-less ESP32-S3 rom-boot needs LABWIRED_ESP32S3_FLASH".to_string())
        }
    };
    let flash_bytes = match std::fs::read(&flash_path) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        Ok(_) => {
            return fail(format!(
                "ESP32-S3 flash image is empty: {}",
                flash_path.display()
            ))
        }
        Err(e) => {
            return fail(format!(
                "cannot read ESP32-S3 flash image {}: {e}",
                flash_path.display()
            ))
        }
    };
    let placeholder = std::path::PathBuf::from("<flash-image>");
    let exit_code = execute_test_loop(&mut TestExecutionContext {
        args,
        machine: &mut machine,
        resolved_limits,
        assertions,
        firmware_bytes: &[],
        provenance_firmware_bytes: &flash_bytes,
        uart_tx: &uart_tx,
        rtt_tx: &rtt_tx,
        itm_tx: &itm_tx,
        itm_enabled,
        metrics: &metrics,
        firmware_path: &placeholder,
        system_path,
        faults,
        require_fault_fired,
        fault_evidence,
        stimuli,
        uart_injections,
        // Xtensa is never JIT-eligible (the JIT is RISC-V only).
        jit_eligible: false,
        counter_metrics: false,
        machine_metrics: false,
        arch: labwired_core::Arch::XtensaLx7,
        stack_paint,
        chip_mem,
        system: Some(system),
        semihost_capture,
    });
    // Same readout the ELF-bearing S3 arm emits — a panel wired to this machine
    // must report identically whether or not an ELF came with the request.
    emit_device_block_readout(&machine.bus);
    exit_code
}

/// Device-block render readout. Surfaces the attached panel block's REAL render
/// state — refresh_gen AND black-plane ink — so a generic verify (e.g.
/// proto.cat's device loop) can judge whether the device-block actually PAINTED,
/// not merely refreshed. A refresh with a blank plane is a false positive (the
/// DC-latch class of bug; see FIDELITY.md §E2). Emitted to stderr alongside the
/// boot logs.
///
/// ONE home: both S3 rom-boot arms (ELF-bearing and ELF-less) call this, so the
/// two cannot drift into reporting different things about the same panel.
fn emit_device_block_readout(bus: &labwired_core::bus::SystemBus) {
    use labwired_core::peripherals::components::GenericDisplay;
    use labwired_core::peripherals::esp32::spi::Esp32Spi;
    let Some(idx) = bus.find_peripheral_index_by_name("spi3") else {
        return;
    };
    let Some(any) = bus.peripherals[idx].dev.as_any() else {
        return;
    };
    let Some(spi3) = any.downcast_ref::<Esp32Spi>() else {
        return;
    };
    // ONE arm, keyed on what the descriptor DECLARES rather than on a concrete
    // Rust type: a panel with named 1-bpp planes is an e-paper, whichever
    // controller it is. The two per-panel arms this replaces were the reason a
    // second e-paper controller meant an edit here.
    for dev in &spi3.attached_devices {
        let Some(panel) = dev
            .as_any()
            .and_then(|a| a.downcast_ref::<GenericDisplay>())
        else {
            continue;
        };
        let planes = panel.planes();
        let Some(ink) = planes.ink_bytes("black") else {
            continue;
        };
        eprintln!(
            "[device-block] {} refresh_gen={} black_ink={}",
            labwired_core::peripherals::spi::SpiDevice::component_id(panel).unwrap_or("e-paper"),
            panel.refresh_generation(),
            ink
        );
    }
}

/// Faithful ESP32-C3 (RISC-V) rom-boot with NO debug ELF. The flash image
/// (LABWIRED_ESP32C3_FLASH) IS the program the real mask ROM loads, so no ELF is
/// needed — the hosted compile deliberately ships flash images but no
/// firmware_ref for rom-boot chips (a multi-MB ELF overflows the D1 blob row).
///
/// This mirrors the ELF `Arch::RiscV` rom-boot / resume arms in `run_test`, but
/// builds the bus + machine directly instead of dispatching on `program.arch`
/// (there is no ELF to read the arch from). Symbol-dependent diagnostics degrade
/// gracefully: `execute_test_loop` is handed an empty firmware slice, so
/// `resolve_symbol_in_elf` returns `None` and `--capture-app-entry` falls back
/// to the XIP app-window detector. Snapshot-invalid resume errors deliberately
/// write NO result.json so the builder falls back to a cold `--rom-boot` (the
/// same fallback contract the ELF resume arm relies on).
#[allow(clippy::too_many_arguments)]
fn run_c3_rom_boot_no_elf(
    args: &TestArgs,
    resolved_limits: &TestLimits,
    system_path: Option<&std::path::PathBuf>,
    system: Option<&labwired_config::ResolvedSystem>,
    assertions: &[TestAssertion],
    faults: &[labwired_config::FaultSpec],
    require_fault_fired: bool,
    stimuli: &[labwired_config::StimulusSpec],
    uart_injections: &[labwired_config::UartInjectionSpec],
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
    stack_paint: bool,
    chip_mem: Option<crate::resource_report::ChipMemoryMap>,
    semihost_capture: bool,
    itm_flag: bool,
) -> ExitCode {
    // Build the from_config bus (peripherals + external devices) exactly as the
    // ELF rom-boot path does before build_c3_rom_boot_machine.
    let mut bus =
        match labwired_core::system::builder::build_system_bus_with_plugins(system, plugins) {
            Ok(bus) => bus,
            Err(e) => {
                let msg = format!("{:#}", e);
                error!("{}", msg);
                write_config_error_outputs(
                    args,
                    None,
                    system_path,
                    None,
                    Some(resolved_limits),
                    msg,
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };

    // Load the manifest once: it drives both the UART sink selection (debug_uart)
    // and — the universal WiFi adapter — the `wifi_ap` attach below.
    let manifest_opt = system.map(|s| s.manifest.clone());
    let console = manifest_opt
        .as_ref()
        .map(labwired_core::console::HostConsole::from_manifest)
        .unwrap_or(labwired_core::console::HostConsole::Undeclared);

    // Console capture, mirroring the main flow: honour debug_uart, else all
    // UARTs, plus the IO-Link master log sink.
    //
    // Parse through HostConsole so `usb_serial_jtag` / `usb-serial-jtag` are
    // the USB block, not a UART name that fails to resolve and silently falls
    // back. USB-Serial-JTAG itself is attached AFTER the rom-boot machine is
    // built — the pre-boot bus has no such block yet.
    //
    // That is the ELF-less rom-boot path — the one the hosted builder takes for
    // every ESP32-C3 Arduino build, which PlatformIO compiles with
    // -DARDUINO_USB_CDC_ON_BOOT=1 so `Serial` IS the USB-Serial-JTAG block and
    // HardwareSerial is not even linked. Measured 2026-08-15 on hosted prod: a
    // bare `Serial.println("BARE_OK")` sketch returned the ROM banner and
    // nothing else at 20M, 200M and 500M steps. The sibling ELF-bearing rom-boot
    // branch below already taps the CDC block; only this one did not.
    let uart_tx = Arc::new(Mutex::new(Vec::new()));
    // ELF-less rom-boot: RTT is not attached here, so `rtt_contains` on this
    // path reads an empty stream and fails closed rather than silently passing.
    let rtt_tx = Arc::new(Mutex::new(Vec::new()));
    let itm_enabled = itm_capture_enabled(itm_flag, assertions);
    let itm_tx = Arc::new(Mutex::new(Vec::<u8>::new()));
    // The console itself is attached once the rom-boot machine exists (below).
    bus.attach_iolink_master_log_sink(uart_tx.clone());

    // Resume from a captured app-entry snapshot when requested (the cache-hit
    // path), else cold rom-boot. The ELF is never needed: the snapshot self-key
    // is keyed on the chip + flash SHA-256, not the ELF.
    let mut machine = if let Some(snap_path) = &args.resume_snapshot {
        let snap_bytes = match std::fs::read(snap_path) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("cannot read resume snapshot {snap_path:?}: {e}");
                error!("{}", msg);
                write_config_error_outputs(
                    args,
                    None,
                    system_path,
                    None,
                    Some(resolved_limits),
                    msg,
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
        let snap = match labwired_core::runtime_snapshot::MachineRuntimeSnapshot::from_bytes(
            &snap_bytes,
        ) {
            Ok(s) => s,
            Err(e) => {
                // Corrupt/version-mismatched blob → write NO result.json so the
                // caller cold-boots and refreshes the cache.
                error!("invalid resume snapshot {snap_path:?}: {e}; cold-boot required");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
        let (chip, fw_sha) = match crate::rom_boot_flash_self_key() {
            Some(v) => v,
            None => {
                let msg = "--resume-snapshot needs LABWIRED_ESP32C3_FLASH set (the same flash \
                           image the snapshot was captured against)"
                    .to_string();
                error!("{}", msg);
                write_config_error_outputs(
                    args,
                    None,
                    system_path,
                    None,
                    Some(resolved_limits),
                    msg,
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
        if let Err(e) = snap.validate_self_key(chip, &fw_sha) {
            // Stale/foreign snapshot → write NO result.json (cold-boot fallback).
            error!("resume snapshot self-key mismatch ({e}); cold-boot required");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        let mut machine = match crate::build_c3_rom_boot_machine(bus, None) {
            Ok(m) => m,
            Err(code) => return code,
        };
        if let Err(e) = machine.apply_runtime_snapshot(&snap) {
            // Structurally incompatible snapshot → write NO result.json so the
            // caller cold-boots and refreshes the cache with a compatible capture.
            error!(
                "resume snapshot incompatible with this machine ({e}); \
                 cold-boot required (stale/foreign snapshot)"
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        eprintln!(
            "labwired-riscv: resumed from app-entry snapshot {snap_path:?} (chip {chip}); \
             mask-ROM replay skipped (ELF-less)"
        );
        machine
    } else {
        // Cold faithful rom-boot. --capture-app-entry (the cache-miss path) is
        // handled inside execute_test_loop; with no ELF the app-entry PC falls
        // back to the XIP app-window detector.
        match crate::build_c3_rom_boot_machine(bus, None) {
            Ok(m) => m,
            Err(code) => return code,
        }
    };
    crate::log_ts::set_hz(machine.bus.cpu_hz);

    // Universal WiFi adapter: if the diagram carries a `wifi_ap`, attach every
    // real WiFi MAC to a per-lab virtual-WiFi medium so the device associates →
    // DHCP → HTTP under the hosted `test` path exactly like the CLI solo path and
    // the browser. No-op when there is no `wifi_ap`.
    if let Some(manifest) = manifest_opt.as_ref() {
        labwired_core::system::wifi::attach_configured_wifi_ap(&mut machine.bus, manifest);
    }

    // The console, now that the rom-boot machine exists. `esp32c3_rom` constructs
    // the USB-Serial-JTAG block (with its interrupt source) while building this
    // machine, so this is the first point at which the block can be tapped —
    // the pre-boot bus above has none.
    //
    // Tap CDC when it is the declared console, AND when the console is
    // undeclared. The ELF-bearing `test` path always mirrors CDC into uart_tx
    // so `uart_contains` sees Arduino Serial; this arm now does the same when
    // the yaml omitted `debug_uart` (the hosted playground shape that shipped
    // silent C3 serial while GPIO still toggled). Undeclared folds UART0 and
    // CDC through one `ConsoleMerge`: the mask ROM prints its banner to both,
    // and a plain shared buffer rendered every ROM line twice, interleaved.
    // Do not copy this mix onto wasm `attach_c3_flash_console`, which keeps
    // one heard stream on purpose (undeclared = UART0 heard, CDC unheard).
    // An explicit UART `debug_uart` stays UART-only so a bridge-chip board
    // does not mix CDC into the assertion buffer.
    //
    // The rule is `SystemBus::attach_run_console`, shared with world nodes so a
    // flash-image node captures what this run captures.
    for note in machine.bus.attach_run_console(
        &console,
        labwired_core::console::ConsoleBootPath::RomBoot,
        uart_tx.clone(),
        !args.no_uart_stdout,
    ) {
        warn!("{note}");
    }

    let metrics = std::sync::Arc::new(labwired_core::metrics::PerformanceMetrics::new());
    apply_run_speed_opts(&mut machine);
    machine.add_observer(metrics.clone());
    let fault_evidence = handle_faults(&mut machine.bus, faults);

    if itm_enabled {
        machine.bus.attach_itm_output(Some(itm_tx.clone()), false);
    }
    // No ELF: keep symbolization bytes empty, but bind result provenance to the exact
    // flash image the C3 machine consumes. Read the C3 pin specifically so an S3 image
    // present in the same environment can never become the recorded identity.
    let flash_path = match std::env::var("LABWIRED_ESP32C3_FLASH") {
        Ok(path) => std::path::PathBuf::from(path),
        Err(_) => {
            let msg = "ELF-less ESP32-C3 rom-boot needs LABWIRED_ESP32C3_FLASH".to_string();
            error!("{}", msg);
            write_config_error_outputs(args, None, system_path, None, Some(resolved_limits), msg);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let flash_bytes = match std::fs::read(&flash_path) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        Ok(_) => {
            let msg = format!("ESP32-C3 flash image is empty: {}", flash_path.display());
            error!("{}", msg);
            write_config_error_outputs(args, None, system_path, None, Some(resolved_limits), msg);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        Err(e) => {
            let msg = format!(
                "cannot read ESP32-C3 flash image {}: {e}",
                flash_path.display()
            );
            error!("{}", msg);
            write_config_error_outputs(args, None, system_path, None, Some(resolved_limits), msg);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let placeholder = std::path::PathBuf::from("<flash-image>");
    execute_test_loop(&mut TestExecutionContext {
        args,
        machine: &mut machine,
        resolved_limits,
        assertions,
        firmware_bytes: &[],
        provenance_firmware_bytes: &flash_bytes,
        uart_tx: &uart_tx,
        rtt_tx: &rtt_tx,
        itm_tx: &itm_tx,
        itm_enabled,
        metrics: &metrics,
        firmware_path: &placeholder,
        system_path,
        faults,
        require_fault_fired,
        fault_evidence,
        stimuli,
        uart_injections,
        // rom-boot is never JIT-eligible (it forces cycle-accurate stepping).
        jit_eligible: false,
        counter_metrics: false,
        machine_metrics: false,
        arch: labwired_core::Arch::RiscV,
        stack_paint,
        chip_mem,
        system,
        semihost_capture,
    })
}

pub(crate) fn run_test(
    args: TestArgs,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
    part_packs: &labwired_core::plugin::PartPackRegistry,
    rtt_flag: bool,
    semihost_flag: bool,
    itm_flag: bool,
) -> ExitCode {
    // ── API key validation (Pro tier gate) ──────────────────────────────
    // If LABWIRED_API_KEY is set and --no-key is not passed, validate before
    // starting the simulation so we fail fast with a clear message.
    let api_key_opt: Option<String> = if args.no_key {
        None
    } else {
        std::env::var("LABWIRED_API_KEY").ok()
    };

    let run_start = std::time::Instant::now();

    if let Some(ref key) = api_key_opt {
        match api_client::validate_key(key) {
            api_client::ValidateOutcome::Valid {
                workspace_id,
                plan,
                cycles_quota,
                cycles_used_mtd,
            } => {
                info!(
                    "LabWired Pro — workspace={} plan={} cycles_used={}/{} this month",
                    workspace_id, plan, cycles_used_mtd, cycles_quota
                );
            }
            api_client::ValidateOutcome::Invalid => {
                eprintln!(
                    "❌ LABWIRED_API_KEY is invalid. Check your dashboard or unset to use the free tier."
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            api_client::ValidateOutcome::QuotaExceeded => {
                eprintln!(
                    "⚠️  Monthly cycle quota exceeded. Upgrade your plan or wait until next billing period."
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            api_client::ValidateOutcome::NetworkError(e) => {
                // Network errors are non-fatal — fall through to run in free-tier mode
                // to avoid blocking CI when the API is temporarily unreachable.
                tracing::warn!(
                    "LabWired API unreachable ({}); continuing in free-tier mode",
                    e
                );
            }
        }
    }

    let loaded = match load_test_script(&args.script) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("{:#}", e);
            error!("{}", msg);
            if super::environment_test::try_write_load_error_outputs(&args, msg.clone()) {
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            write_config_error_outputs(&args, None, args.system.as_ref(), None, None, msg);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // `inputs.chip` names a built-in chip for firmware with nothing wired to it.
    // It is read before the destructuring match because only the 1.0 schema has it.
    let script_chip = match &loaded {
        LoadedTestScript::V1_0(script) => script.inputs.chip.clone(),
        _ => None,
    };

    // Read before the destructuring match for the same reason as `chip`: only
    // the 1.0 schema carries it, and the machine build needs it much later.
    let script_profile = match &loaded {
        LoadedTestScript::V1_0(script) => script.inputs.profile.clone(),
        _ => None,
    };

    // Main-stack paint: schema_version 1.0 carries `stack_paint` (default true);
    // legacy scripts and environment runs default to enabled. Env kill switch
    // applied via `stack_paint_enabled_flag`.
    let stack_paint = match &loaded {
        LoadedTestScript::V1_0(script) => crate::resource_report::stack_paint_enabled(script),
        _ => crate::resource_report::stack_paint_enabled_flag(true),
    };

    let (
        script_firmware,
        script_system,
        script_max_steps,
        script_max_cycles,
        script_max_uart_bytes,
        script_no_progress_steps,
        script_wall_time_ms,
        script_max_vcd_bytes,
        script_stop_when_assertions_pass,
        script_stop_when_assertions_pass_settle_steps,
        script_stop_when_assertions_pass_min_steps,
        script_peripheral_tick_interval,
        assertions,
        faults,
        verdict,
        stimuli,
        uart_injections,
    ) = match loaded {
        LoadedTestScript::V1_0(script) => (
            Some(script.inputs.firmware),
            script.inputs.system,
            script.limits.max_steps,
            script.limits.max_cycles,
            script.limits.max_uart_bytes,
            script.limits.no_progress_steps,
            script.limits.wall_time_ms,
            script.limits.max_vcd_bytes,
            script.limits.stop_when_assertions_pass,
            script.limits.stop_when_assertions_pass_settle_steps,
            script.limits.stop_when_assertions_pass_min_steps,
            script.limits.peripheral_tick_interval,
            script.assertions,
            script.faults,
            script.verdict,
            script.stimuli,
            script.uart_injections,
        ),
        LoadedTestScript::LegacyV1(script) => {
            tracing::warn!(
                "Deprecated test script format detected (schema_version: 1). Please migrate to schema_version: \"1.0\" with inputs/limits nesting."
            );
            (
                script.firmware,
                script.system,
                script.max_steps,
                None,
                None,
                None,
                script.wall_time_ms,
                None,
                false,
                100_000,
                0,
                None,
                script.assertions,
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
            )
        }
        LoadedTestScript::Env(script) => {
            let outcome =
                super::environment_test::run_environment_test(&args, script, plugins, part_packs);
            if let Some(ref key) = api_key_opt {
                let duration_ms = run_start.elapsed().as_millis() as u64;
                api_client::record_run(
                    key,
                    &outcome.world_firmware_hash,
                    outcome.cycles,
                    duration_ms,
                    metering_exit_status(&outcome.exit_code),
                );
            }
            return outcome.exit_code;
        }
    };

    if !args.world_gpio.is_empty() || args.graph_revision.is_some() {
        eprintln!("error: --world-gpio and --graph-revision require an environment test script");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // Fault injection (schema_version 1.1): the verdict's safe_when entries are
    // evaluated as ordinary assertions; require_fault_fired gates the run on the
    // faults actually taking effect.
    let require_fault_fired = verdict
        .as_ref()
        .map(|v| v.require_fault_fired)
        .unwrap_or(false);
    let mut assertions = assertions;
    if let Some(v) = &verdict {
        assertions.extend(v.safe_when.iter().cloned());
    }

    let max_steps = args.max_steps.unwrap_or(script_max_steps);
    let max_cycles = args.max_cycles.or(script_max_cycles);
    let max_uart_bytes = args.max_uart_bytes.or(script_max_uart_bytes);
    let max_vcd_bytes = args.max_vcd_bytes.or(script_max_vcd_bytes);
    let detect_stuck = args.detect_stuck.or(script_no_progress_steps);
    let resolved_limits = TestLimits {
        max_steps,
        max_cycles,
        max_uart_bytes,
        no_progress_steps: detect_stuck,
        wall_time_ms: script_wall_time_ms,
        max_vcd_bytes,
        stop_when_assertions_pass: script_stop_when_assertions_pass,
        stop_when_assertions_pass_settle_steps: script_stop_when_assertions_pass_settle_steps,
        stop_when_assertions_pass_min_steps: script_stop_when_assertions_pass_min_steps,
        peripheral_tick_interval: script_peripheral_tick_interval,
    };

    // Guard against accidentally huge runs from CI misconfiguration. The
    // faithful --rom-boot path spends ~150M steps in the real mask ROM +
    // 2nd-stage bootloader BEFORE the app runs a single instruction, so it
    // gets a proportionally higher ceiling (wall-clock caps still apply).
    const MAX_ALLOWED_STEPS: u64 = 50_000_000;
    const MAX_ALLOWED_STEPS_ROM_BOOT: u64 = 500_000_000;
    // An Arduino fast boot running a POLLING sketch is the most step-hungry
    // shape we support: bring-up alone is tens of millions, and every poll
    // costs four I2C sensor reads with a ready-spin. Ryan's rig reaches only
    // ~126M cycles inside the 500M rom-boot ceiling — one status line, far too
    // early to assert on anything a stimulus caused. The ceiling exists to
    // catch CI misconfiguration, not to cap a legitimately long run, and the
    // wall-clock caps still bound a runaway sim.
    const MAX_ALLOWED_STEPS_ARDUINO_FAST_BOOT: u64 = 4_000_000_000;
    // Ceiling for a script that sets `limits.wall_time_ms` (see below).
    const MAX_ALLOWED_STEPS_WALL_BOUNDED: u64 = 20_000_000_000;
    // A run boots the real ROM (and needs the higher ceiling) not only when
    // --rom-boot is set, but whenever it captures/resumes an app-entry snapshot
    // OR a flash-image env is present: the compiled-source ESP32-C3/S3 path
    // supplies the merged flash image via LABWIRED_ESP32{C3,S3}_FLASH and boots
    // the ROM from it, yet did not always carry the --rom-boot flag — so it
    // wrongly got the 50M ceiling. `--capture-app-entry` and `--resume-snapshot`
    // are rom-boot runs too (same predicate the machine build uses). Key the
    // ceiling off EFFECTIVE rom-boot so headless device proving has the budget
    // it needs (acceptance markers still halt early; wall-clock caps still
    // bound runaway sims).
    let flash_env_present = |k: &str| std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false);
    let rom_boot_effective = args.rom_boot
        || args.capture_app_entry.is_some()
        || args.resume_snapshot.is_some()
        || flash_env_present("LABWIRED_ESP32C3_FLASH")
        || flash_env_present("LABWIRED_ESP32S3_FLASH");
    // An Arduino-ESP32 fast boot spends tens of millions of steps in
    // initArduino + FreeRTOS bring-up before the sketch's setup() runs, and a
    // sketch that then POLLS (Ryan's bay-occupancy rig reads four sensors
    // through an I2C switch) needs many more before it has produced enough
    // output to assert on. At the 50M ceiling such a run stopped with ~47
    // bytes of UART and stop_reason=max_steps, which reads like a broken
    // firmware rather than a budget the runner refused to grant. Give it the
    // same headroom rom-boot already gets — acceptance markers still halt
    // early, and the wall-clock caps still bound a runaway sim.
    let arduino_fast_boot = script_profile.as_deref() == Some("arduino-esp32");
    // A script that bounds its own wall clock (`limits.wall_time_ms`) has
    // already said how long it may run, so the misconfiguration guard does not
    // need to second-guess its step budget: a stock vendor image that formats
    // its storage before it brings up a UART needs billions of steps, whatever
    // the chip. The wall-clock cap still stops a runaway run.
    let wall_bounded = script_wall_time_ms.is_some();
    let max_allowed_steps = if wall_bounded {
        MAX_ALLOWED_STEPS_WALL_BOUNDED
    } else if arduino_fast_boot {
        MAX_ALLOWED_STEPS_ARDUINO_FAST_BOOT
    } else if rom_boot_effective {
        MAX_ALLOWED_STEPS_ROM_BOOT
    } else {
        MAX_ALLOWED_STEPS
    };
    if max_steps > max_allowed_steps {
        let msg = format!(
            "max_steps {} exceeds MAX_ALLOWED_STEPS {} (a script that sets \
             limits.wall_time_ms may use up to {})",
            max_steps, max_allowed_steps, MAX_ALLOWED_STEPS_WALL_BOUNDED
        );
        error!("{}", msg);
        write_config_error_outputs(
            &args,
            None,
            args.system.as_ref(),
            None,
            Some(&resolved_limits),
            msg,
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // system_path is resolved first: when no ELF is provided we must inspect the
    // manifest's chip to decide whether the ELF-less C3 rom-boot path applies.
    let system_path = args.system.clone().or_else(|| {
        script_system
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| resolve_script_path(&args.script, s))
    });

    // Resolve the system once, from either a manifest file or an `inputs.chip`
    // name. Every site below that needs the chip, the debug UART, or the wifi
    // AP reads it from here instead of re-parsing the manifest.
    let mut resolved_system = match (&system_path, &script_chip) {
        (Some(path), _) => match labwired_config::ResolvedSystem::from_manifest_file(path) {
            Ok(s) => Some(s),
            Err(e) => {
                let msg = format!("Failed to load system manifest {path:?}: {e:#}");
                error!("{}", msg);
                write_config_error_outputs(&args, None, Some(path), None, None, msg);
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        },
        (None, Some(chip)) => {
            match labwired_config::ResolvedSystem::from_builtin_chip_with_plugins(
                chip,
                &crate::plugin_chip_yaml(plugins),
            ) {
                Ok(s) => Some(s),
                Err(e) => {
                    let msg = format!("{e:#}");
                    error!("{}", msg);
                    write_config_error_outputs(&args, None, None, None, None, msg);
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            }
        }
        (None, None) => None,
    };
    if let Some(system) = &mut resolved_system {
        if let Err(error) = part_packs.add_to_system_manifest(&mut system.manifest) {
            let message = format!("invalid plugin part packs: {error:#}");
            error!("{}", message);
            write_config_error_outputs(&args, None, system_path.as_ref(), None, None, message);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    }

    // `--semihosting` or the assertion. Either one turns capture on; neither
    // leaves `result.json` without a `semihosting` object.
    let semihost_capture = semihost_flag
        || assertions
            .iter()
            .any(|a| matches!(a, TestAssertion::SemihostingContains(_)));

    // Chip flash/RAM totals + primary RAM region for footprint % and stack paint.
    let chip_mem = resolved_system.as_ref().and_then(|s| {
        s.chip_with_plugins(&crate::plugin_chip_yaml(plugins))
            .ok()
            .map(|c| crate::resource_report::ChipMemoryMap::from_chip(&c))
    });

    // Resolve the firmware source. Normally an ELF is required (via --firmware or
    // inputs.firmware). The exception is a faithful rom-boot chip: the flash
    // image (LABWIRED_ESP32C3_FLASH / LABWIRED_ESP32S3_FLASH) is the program the
    // real mask ROM loads, so no debug ELF is needed — the hosted compile
    // deliberately withholds it (a multi-MB ELF overflows the D1 blob row →
    // SQLITE_TOOBIG). See run_c3_rom_boot_no_elf / run_s3_rom_boot_no_elf.
    let firmware_path_opt: Option<std::path::PathBuf> = match args.firmware.clone() {
        Some(p) => Some(p),
        None => script_firmware
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| resolve_script_path(&args.script, s)),
    };

    // ELF-less rom-boot: no firmware given, a rom-boot requested, the chip's
    // flash image env pin set, and the manifest resolving to a chip that HAS a
    // mask-ROM machine. Every other missing-firmware case is still a config
    // error.
    let no_elf_rom_boot = if firmware_path_opt.is_none() {
        no_elf_rom_boot_chip(&args, resolved_system.as_ref(), plugins)
    } else {
        None
    };

    if let Some(chip) = no_elf_rom_boot {
        let exit_code = match chip {
            NoElfRomBootChip::Esp32c3 => {
                eprintln!(
                    "labwired-cli test: no --firmware provided; faithful ESP32-C3 rom-boot from \
                     LABWIRED_ESP32C3_FLASH (the flash image is the program; ELF-less)"
                );
                run_c3_rom_boot_no_elf(
                    &args,
                    &resolved_limits,
                    system_path.as_ref(),
                    resolved_system.as_ref(),
                    &assertions,
                    &faults,
                    require_fault_fired,
                    &stimuli,
                    &uart_injections,
                    plugins,
                    stack_paint,
                    chip_mem,
                    semihost_capture,
                    itm_flag,
                )
            }
            NoElfRomBootChip::Esp32s3 => {
                eprintln!(
                    "labwired-cli test: no --firmware provided; faithful ESP32-S3 rom-boot from \
                     LABWIRED_ESP32S3_FLASH (the flash image is the program; ELF-less)"
                );
                run_s3_rom_boot_no_elf(
                    &args,
                    &resolved_limits,
                    system_path.as_ref(),
                    resolved_system.as_ref(),
                    &assertions,
                    &faults,
                    require_fault_fired,
                    &stimuli,
                    &uart_injections,
                    stack_paint,
                    chip_mem,
                    semihost_capture,
                    itm_flag,
                )
            }
        };
        // Best-effort Pro-tier metering (no ELF → hash the empty program; the
        // no-key MCP path never meters). Mirrors the ELF paths' tail metering.
        if let Some(ref key) = api_key_opt {
            use sha2::{Digest, Sha256};
            let firmware_hash = format!("{:x}", Sha256::new().finalize());
            let duration_ms = run_start.elapsed().as_millis() as u64;
            api_client::record_run(
                key,
                &firmware_hash,
                0,
                duration_ms,
                metering_exit_status(&exit_code),
            );
        }
        return exit_code;
    }

    let firmware_path = match firmware_path_opt {
        Some(p) => p,
        None => {
            let msg = "Missing firmware path (provide --firmware or set inputs.firmware in script)"
                .to_string();
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                None,
                system_path.as_ref(),
                None,
                Some(&resolved_limits),
                msg,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    let firmware_bytes = match std::fs::read(&firmware_path) {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("Failed to read firmware {:?}: {}", firmware_path, e);
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                Some(&firmware_path),
                system_path.as_ref(),
                None,
                Some(&resolved_limits),
                msg,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // For Xtensa/ESP32 system manifests, `SystemBus::from_config` (called
    // inside `build_system_bus`) will fail: it tries to attach external devices
    // (e.g. the SSD1680 e-paper panel) to `spi3`, but `spi3` is not in the
    // chip YAML — it is installed in code by `configure_xtensa_esp32`. Detect
    // the Xtensa arch early by parsing the manifest once, and take the dedicated
    // `build_esp32_system_from_manifest` path that calls configure + attach
    // together, before falling through to `build_system_bus` for all other
    // architectures. The parsed manifest is reused so the file is read only once.
    // A non-Espressif Xtensa chip has its whole map in its YAML and takes the
    // generic path, which builds it through the Xtensa family builder.
    let esp32_manifest: Option<labwired_config::SystemManifest> = resolved_system
        .as_ref()
        .filter(|s| {
            s.chip_with_plugins(&crate::plugin_chip_yaml(plugins))
                .map(|c| c.is_espressif_xtensa() || c.is_esp8266())
                .unwrap_or(false)
        })
        .map(|s| s.manifest.clone());
    let is_xtensa = esp32_manifest.is_some();

    // For Xtensa, short-circuit: build bus + CPU together via build_esp32_system_from_manifest.
    if is_xtensa {
        // --resume-snapshot is not wired for Xtensa systems: the S3 faithful
        // machine populates app regions via bootloader copies, while the S2
        // and classic paths fast-boot ELF images. Fail loudly rather than
        // silently restore a partial state.
        if args.resume_snapshot.is_some() {
            let msg =
                "--resume-snapshot is not yet supported for Xtensa systems; cold-boot instead"
                    .to_string();
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                Some(&firmware_path),
                system_path.as_ref(),
                Some(&firmware_bytes),
                Some(&resolved_limits),
                msg,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        // `inputs.chip: esp32s3-zero` must reach this path exactly as a
        // `system:` manifest does. It used to require `system_path`, so a script
        // that only NAMED the chip fell through to the generic builder, which
        // loads none of an S3 image's segments — a memory violation ~20k steps
        // in, for a chip that runs perfectly under `labwired run`. There is no
        // manifest file in that case, so anchor relative paths at the resolved
        // system's base directory (`.` for a built-in chip), which is what a
        // manifest beside it would have resolved to anyway.
        let sys_anchor: Option<PathBuf> = resolved_system.as_ref().map(|r| {
            r.source_path()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| r.base_dir().join("system.yaml"))
        });
        if let (Some(sys_path), Some(manifest)) = (sys_anchor.as_ref(), esp32_manifest.as_ref()) {
            let uart_tx = Arc::new(Mutex::new(Vec::new()));
            // Attached below, once the machine exists. A missing symbol passes
            // `None` so the RAM scan still runs. No symbol and no ID in RAM
            // still fails `rtt_contains` closed.
            let rtt_tx = Arc::new(Mutex::new(Vec::new()));
            let itm_enabled = itm_capture_enabled(itm_flag, &assertions);
            let itm_tx = Arc::new(Mutex::new(Vec::<u8>::new()));
            // Load the ELF up front. The classic-Xtensa path fast-boots it into
            // memory and jumps to its entry; the faithful S3 ROM-boot path uses
            // it only for symbol/diagnostic context (the flash image is the
            // program the real ROM loads).
            let program = match labwired_loader::load_elf(&firmware_path) {
                Ok(program) => program,
                Err(e) => {
                    let msg = format!("{:#}", e);
                    error!("{}", msg);
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        msg,
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            };

            let metrics = std::sync::Arc::new(labwired_core::metrics::PerformanceMetrics::new());

            // Distinguish ESP32-S3 (Xtensa LX7) from classic ESP32 (LX6): both
            // parse to `Arch::Xtensa`, but only S3 has a faithful rom-boot
            // machine. `--rom-boot` on an S3 chip takes the real-ROM path;
            // classic ESP32 stays on the legacy fast-boot (its rom-boot is a
            // separate task).
            let resolved_xtensa_chip = {
                let chip_dir = sys_path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."));
                labwired_config::ChipDescriptor::resolve_with(
                    &manifest.chip,
                    chip_dir,
                    &crate::plugin_chip_yaml(plugins),
                )
                .ok()
            };
            let is_esp32s2 = resolved_xtensa_chip
                .as_ref()
                .is_some_and(|c| c.is_esp32s2());
            let is_esp32s3 = resolved_xtensa_chip
                .as_ref()
                .is_some_and(|c| c.is_esp32s3());

            let mut machine = if let Some(chip) =
                resolved_xtensa_chip.as_ref().filter(|c| c.is_esp8266())
            {
                let build = || -> anyhow::Result<_> {
                    anyhow::ensure!(!args.rom_boot, "ESP8266 supports ELF fast boot only");
                    let (mut bus, cpu) = labwired_core::boot::esp8266_arduino::boot_elf(
                        chip,
                        manifest,
                        &firmware_bytes,
                    )?;
                    bus.attach_host_console_echo(
                        &labwired_core::console::HostConsole::from_manifest(manifest),
                        uart_tx.clone(),
                        !args.no_uart_stdout,
                    )
                    .map_err(anyhow::Error::msg)?;
                    Ok(labwired_core::Machine::new(cpu, bus))
                };
                let mut machine = match build() {
                    Ok(m) => m,
                    Err(e) => {
                        let msg = format!("ESP8266 boot: {e:#}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                };
                crate::log_ts::set_hz(machine.bus.cpu_hz);
                apply_run_speed_opts(&mut machine);
                machine
            } else if is_esp32s2 {
                // The S2 is a single-core LX7 with a descriptor-defined memory
                // map. It must not fall through to the classic dual-core LX6
                // peripheral bank below.
                if args.rom_boot {
                    let msg = "ESP32-S2 ROM boot is not modelled; this profile supports direct ELF fast boot only".to_string();
                    error!("{}", msg);
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        msg,
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                let (mut s2_bus, s2_cpu, stack_top) =
                    match labwired_core::system::builder::build_esp32s2_system_from_manifest_with_plugins(
                        manifest,
                        sys_path,
                        &crate::plugin_chip_yaml(plugins),
                        plugins,
                    ) {
                        Ok(system) => system,
                        Err(e) => {
                            let msg = format!("{:#}", e);
                            error!("{}", msg);
                            write_config_error_outputs(
                                &args,
                                Some(&firmware_path),
                                system_path.as_ref(),
                                Some(&firmware_bytes),
                                Some(&resolved_limits),
                                msg,
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                    };
                s2_bus.attach_uart_tx_sink(uart_tx.clone(), !args.no_uart_stdout);
                // An ESP-IDF / Arduino app ships its partition table beside
                // the ELF; a freestanding smoke ELF does not. The app needs
                // the S2 external flash (MMU-translated cache windows + SPI1)
                // and a bootloader-equivalent layout; the smoke keeps the
                // descriptor's identity flash window.
                let partitions = resolve_esp_partitions_bin(std::path::Path::new(&firmware_path))
                    .and_then(|p| std::fs::read(p).ok());
                let mut machine = if let Some(table) = partitions {
                    let flash_size = resolved_system
                        .as_ref()
                        .and_then(|s| s.chip().ok())
                        .map(|c| c.flash.size as usize)
                        .unwrap_or(4 * 1024 * 1024);
                    let flash = labwired_core::system::xtensa::attach_esp32s2_flash(
                        &mut s2_bus,
                        flash_size,
                    );
                    let mut s2_cpu = s2_cpu;
                    if let Err(e) = labwired_core::boot::esp32s2::fast_boot(
                        &firmware_bytes,
                        &mut s2_bus,
                        &mut s2_cpu,
                        &flash,
                        Some(&table),
                    ) {
                        let msg = format!("ESP32-S2 fast_boot: {e:#}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    eprintln!(
                        "labwired-cli test: ESP32-S2 app fast-boot (partition table + MMU-mapped app @ flash 0x10000)"
                    );
                    labwired_core::Machine::new(s2_cpu, s2_bus)
                } else {
                    let mut machine = labwired_core::Machine::new(s2_cpu, s2_bus);
                    if let Err(e) = machine.load_firmware(&program) {
                        return handle_load_error(
                            &args,
                            &metrics,
                            &resolved_limits,
                            &firmware_bytes,
                            &uart_tx,
                            &rtt_tx,
                            &itm_tx,
                            &machine.cpu,
                            &firmware_path,
                            system_path.as_ref(),
                            e,
                        );
                    }
                    machine.cpu.set_pc(program.entry_point as u32);
                    machine.cpu.set_sp(stack_top);
                    machine
                };
                crate::log_ts::set_hz(machine.bus.cpu_hz);
                apply_run_speed_opts(&mut machine);
                machine.add_observer(metrics.clone());
                machine
            } else if is_esp32s3 {
                // ── ESP32-S3 (LX7): S3 memmap + XIP, NOT classic ESP32 map ──
                // Classic `build_esp32_system_from_manifest` uses LX6 IRAM/DROM
                // bases — Arduino-S3 ELF segments (0x3C00_xxxx DROM, 0x3FC8_xxxx
                // DRAM, 0x4200_xxxx IROM, 0x4037_xxxx IRAM) never load.
                use labwired_core::boot::esp32s3::{fast_boot, BootOpts};
                use labwired_core::system::xtensa::{
                    configure_xtensa_esp32s3, Esp32s3BootMode, Esp32s3Opts,
                };
                if args.rom_boot {
                    // Faithful BROM path (mirrors `run`): needs flash image.
                    if std::env::var("LABWIRED_ESP32S3_FLASH").is_err() {
                        let msg =
                            "--rom-boot needs LABWIRED_ESP32S3_FLASH set (the firmware flash image)"
                                .to_string();
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    let mut bus = labwired_core::bus::SystemBus::new();
                    let opts = match try_esp32s3_rom_boot_opts(resolved_system.as_ref()) {
                        Ok(opts) => opts,
                        Err(e) => {
                            let msg = format!("Invalid ESP32-S3 configuration: {e:#}");
                            error!("{}", msg);
                            write_config_error_outputs(
                                &args,
                                Some(&firmware_path),
                                system_path.as_ref(),
                                Some(&firmware_bytes),
                                Some(&resolved_limits),
                                msg,
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                    };
                    let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
                    if let Some(chip) = resolved_xtensa_chip.as_ref() {
                        bus.attach_chip_io_levels(chip);
                    }
                    // Wire matrix kits (INA219, OLED, …) the same way classic ESP32 does.
                    if let Err(e) = labwired_core::system::xtensa::attach_esp32_external_devices(
                        &mut bus, manifest,
                    ) {
                        let msg = format!("ESP32-S3 external_devices attach: {e:#}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    bus.refresh_peripheral_index();
                    if wiring.boot_mode != Esp32s3BootMode::Faithful {
                        let msg =
                            "--rom-boot needs the real ESP32-S3 boot ROM, but none was found. \
                             Install the ESP toolchain or set LABWIRED_ESP32S3_ROM_ELF \
                             (or pin LABWIRED_ESP32S3_ROM/_DROM)."
                                .to_string();
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    bus.attach_uart_tx_sink(uart_tx.clone(), !args.no_uart_stdout);
                    // Supplying symbols must not turn a dual-core ROM boot into
                    // a single-core run that stalls at `cpu_start: Multicore app`.
                    let mut machine = esp32s3_rom_boot_machine(wiring.cpu, bus);
                    machine.bus.attach_usb_serial_jtag_sink(uart_tx.clone());
                    crate::log_ts::set_hz(machine.bus.cpu_hz);
                    machine.add_observer(metrics.clone());
                    machine
                } else {
                    // Matrix / plain `labwired test`: fast-boot — configure S3
                    // map, load ELF into IRAM/DRAM + identity FlashXip, jump to
                    // app entry. Force harness ROM thunks: full faithful ROM
                    // busy-waits in unmodelled analog/cache/delay paths during
                    // Arduino `system_early_init`, while harness
                    // `ets_set_appcpu_boot_addr` + dual APP_CPU release the
                    // `s_cpu_up` spin (honest dual-core, not a firmware patch).
                    let mut bus = labwired_core::bus::SystemBus::new();
                    // Which flash layout this image needs.
                    //
                    // A factory-partition app (Arduino / ESP-IDF, built by the
                    // matrix) is linked to run from `app0` at flash 0x10000 and
                    // calls `spi_flash_mmap` / `cache2phys`, so its XIP segments
                    // must sit at factory offsets with the flash MMU seeded to
                    // map them. A bare-metal image has no partition table and is
                    // linked for the identity XIP windows — seeding the MMU for
                    // it maps every DROM read to the wrong page, so a jump table
                    // in `.rodata` reads back as zero and the firmware jumps to
                    // 0x0. That is what `esp32s3-zero` did here while the same
                    // ELF ran to completion under `labwired run`, which fast-boots
                    // on identity XIP.
                    //
                    // The partition table beside the firmware is the honest
                    // discriminator: an app that boots from a partition has one
                    // (the same file this path seeds into the D-cache below), and
                    // a bare fixture never does.
                    let factory_layout =
                        resolve_esp_partitions_bin(std::path::Path::new(&firmware_path)).is_some();
                    let opts_res = Esp32s3Opts::default()
                        .try_with_system(resolved_xtensa_chip.as_ref(), manifest);
                    let opts = match opts_res {
                        Ok(opts) => opts,
                        Err(e) => {
                            let msg = format!("Invalid ESP32-S3 configuration: {e:#}");
                            error!("{}", msg);
                            write_config_error_outputs(
                                &args,
                                Some(&firmware_path),
                                system_path.as_ref(),
                                Some(&firmware_bytes),
                                Some(&resolved_limits),
                                msg,
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                    };
                    // Scoped: provision_rom_images checks this once.
                    let _fast = std::env::var_os("LABWIRED_ESP32S3_FASTBOOT");
                    std::env::set_var("LABWIRED_ESP32S3_FASTBOOT", "1");
                    // A factory-partition app loads at `factory_flash_base`
                    // below and seeds the flash MMU via
                    // `seed_factory_mmu_for_cache2phys` so `spi_flash_mmap` /
                    // `cache2phys` resolve — that requires the MMU-XIP window, so
                    // request it explicitly (FASTBOOT alone does not imply it,
                    // which is what keeps bare fixtures on identity XIP).
                    let _mmu_xip = std::env::var_os("LABWIRED_ESP32S3_MMU_XIP");
                    if factory_layout {
                        std::env::set_var("LABWIRED_ESP32S3_MMU_XIP", "1");
                    }
                    let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
                    if let Some(chip) = resolved_xtensa_chip.as_ref() {
                        bus.attach_chip_io_levels(chip);
                    }
                    if _fast.is_none() {
                        std::env::remove_var("LABWIRED_ESP32S3_FASTBOOT");
                    }
                    if _mmu_xip.is_none() {
                        std::env::remove_var("LABWIRED_ESP32S3_MMU_XIP");
                    }
                    // Matrix L3 kits live in system.yaml external_devices — attach
                    // after the SoC bank is registered (classic path does this in
                    // build_esp32_system_from_manifest; S3 must do it here too).
                    if let Err(e) = labwired_core::system::xtensa::attach_esp32_external_devices(
                        &mut bus, manifest,
                    ) {
                        let msg = format!("ESP32-S3 external_devices attach: {e:#}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    // Debugger register NAMES come from the chip YAML even
                    // though the S3 bank above is programmatic; without this
                    // every `debug_schema:` the chip declares is inert. Never
                    // fatal — a debugger convenience must not fail a run.
                    let chip_dir = sys_path
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new("."));
                    if let Ok(chip) = labwired_config::ChipDescriptor::resolve_with(
                        &manifest.chip,
                        chip_dir,
                        &crate::plugin_chip_yaml(plugins),
                    ) {
                        bus.attach_debug_schemas(
                            &chip,
                            &labwired_core::system::builder::anchor_chip_path(manifest, chip_dir),
                        );
                    }
                    bus.refresh_peripheral_index();
                    // Seed partition table + app image magic into D-cache
                    // identity window (VA 0x3C00_0000 → dcache[off]).
                    {
                        if let Ok(mut d) = wiring.dcache_backing.lock() {
                            if let Some(p) =
                                resolve_esp_partitions_bin(std::path::Path::new(&firmware_path))
                            {
                                if let Ok(pt) = std::fs::read(&p) {
                                    let n = pt.len().min(0xC00);
                                    if d.len() >= 0x8000 + n {
                                        d[0x8000..0x8000 + n].copy_from_slice(&pt[..n]);
                                        eprintln!(
                                            "labwired-cli test: seeded S3 dcache partitions ({} bytes) from {}",
                                            n,
                                            p.display()
                                        );
                                    }
                                }
                            } else {
                                // No table → esp_partition's load_partitions finds
                                // no MD5 entry and calls panic_abort BEFORE the
                                // console is up, so the run looks like a silent
                                // hang (~86k steps, zero UART) with nothing to go
                                // on. Name the cause instead of leaving the
                                // caller to bisect a firmware image.
                                eprintln!(
                                    "labwired-cli test: no partitions.bin beside {} — booting on \
                                     identity XIP (bare-metal layout). An Arduino/ESP-IDF app \
                                     needs its partition table (flash 0x8000) next to the ELF or \
                                     it aborts in esp_partition (\"No MD5 found in partition \
                                     table\") before printing anything.",
                                    firmware_path.display()
                                );
                            }
                            // App magic 0xE9: identity used off 0x30000; factory
                            // MMU maps VA 0x3C03_0000 → phys page 4 (0x40000).
                            // `system_early_init` reads it at the DROM page of
                            // `.flash.appdesc`, which moves with the text size:
                            // 0x3C04_0000 once the text passes 192 KiB (the
                            // XIAO ESP32S3 Wire sketch), so seed that page too,
                            // at its identity and factory (+0x10000) offsets.
                            // fast_boot below places `.flash.appdesc` 0x20 past
                            // the page base, so it never overwrites the magic.
                            let appdesc = esp_appdesc_page_offset(
                                std::path::Path::new(&firmware_path),
                                0x3C00_0000,
                            );
                            let appdesc_offs = appdesc.into_iter().flat_map(|p| [p, 0x10000 + p]);
                            for off in [0x30000usize, 0x40000, 0x10000]
                                .into_iter()
                                .chain(appdesc_offs)
                            {
                                if d.len() > off {
                                    d[off] = 0xE9;
                                }
                            }
                        }
                    }
                    bus.attach_uart_tx_sink(uart_tx.clone(), !args.no_uart_stdout);
                    // Arduino may also print via USB-Serial-JTAG.
                    {
                        use labwired_core::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag;
                        for p in bus.peripherals.iter_mut() {
                            if p.name == "usb_serial_jtag" {
                                if let Some(any) = p.dev.as_any_mut() {
                                    if let Some(jtag) = any.downcast_mut::<UsbSerialJtag>() {
                                        jtag.set_sink(Some(uart_tx.clone()), !args.no_uart_stdout);
                                    }
                                }
                            }
                        }
                    }
                    let mut pro_cpu = wiring.cpu;
                    if let Err(e) = fast_boot(
                        &firmware_bytes,
                        &mut bus,
                        &mut pro_cpu,
                        &BootOpts {
                            stack_top_fallback: 0x3FCD_FFF0,
                            icache_backing: Some(wiring.icache_backing.clone()),
                            dcache_backing: Some(wiring.dcache_backing.clone()),
                            factory_flash_base: factory_layout.then_some(0x1_0000),
                        },
                    ) {
                        let msg = format!("ESP32-S3 fast_boot: {e:#}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                    // Bootloader-equivalent MMU: factory app @ flash 0x10000 so
                    // `spi_flash_cache2phys` / OTA running-partition succeed
                    // (fast-boot never programs DR_REG_MMU_TABLE).
                    if factory_layout {
                        labwired_core::boot::esp32s3::seed_factory_mmu_for_cache2phys(
                            &mut bus, 4, // IROM ~0x22 KiB → 2 pages; pad
                            8, // DROM window pages used by .flash.rodata @ 0x3C03_xxxx
                        );
                        eprintln!(
                            "labwired-cli test: seeded S3 factory MMU for cache2phys (app0 @ 0x10000)"
                        );
                    }
                    // Post-BROM flash-attach state: the ROM's flash-attach fills
                    // `rom_spiflash_legacy_data->chip.chip_size`; fast-boot skips
                    // it, so `spi_flash_mmap` (partition-table load) rejects every
                    // mmap with ESP_ERR_INVALID_ARG (0x102) and `load_partitions`
                    // aborts. Seed the descriptor with the configured flash size.
                    labwired_core::boot::esp32s3::seed_esp32s3_rom_flashchip(
                        &mut bus,
                        opts.flash_size,
                    );
                    // Arduino dual-core: `system_early_init` calls
                    // `ets_set_appcpu_boot_addr(call_start_cpu1)` then spins on
                    // `s_cpu_up[0] & s_cpu_up[1]`. Without APP_CPU the wait is
                    // forever. Same model as classic: halted APP until PRO
                    // releases via the silicon boot path.
                    use labwired_core::cpu::xtensa_lx7::XtensaLx7;
                    use labwired_core::peripherals::esp_xtensa_common::rom_thunks;
                    // Dual-core handshake: PRO waits on both s_cpu_up[0]&[1]
                    // and s_cpu_inited[0]&[1] (2-byte arrays). ets_set_appcpu_boot_addr
                    // thunk marks these when APP is "released".
                    let mut app_flags = Vec::new();
                    for sym in ["s_cpu_up", "s_cpu_inited"] {
                        if let Some(a) =
                            labwired_loader::resolve_symbol_in_elf(&firmware_bytes, sym)
                        {
                            app_flags.push(a);
                            app_flags.push(a.wrapping_add(1));
                        }
                    }
                    if !app_flags.is_empty() {
                        eprintln!(
                            "labwired-cli test: S3 APP handshake flags @ {:#010x?}",
                            app_flags
                        );
                        rom_thunks::set_appcpu_up_flags(app_flags);
                    }
                    // Hybrid window preserve parks under FreeRTOS TCB via
                    // pxCurrentTCBs[core]. S3 BSS is not the classic address.
                    for sym in ["pxCurrentTCBs", "pxCurrentTCB"] {
                        if let Some(a) =
                            labwired_loader::resolve_symbol_in_elf(&firmware_bytes, sym)
                        {
                            rom_thunks::PX_CURRENT_TCB_ADDR.with(|s| s.set(Some(a)));
                            eprintln!(
                                "labwired-cli test: pxCurrentTCBs @0x{a:08x} (hybrid preserve key)"
                            );
                            break;
                        }
                    }
                    // No `xthal_window_spill_nw` thunk here: it spills only
                    // the shadow stack. Both cores run faithful windows (below), so the
                    // firmware's own spill routine is the correct one.
                    // Real APP_CPU: start_cpu0 waits on s_system_inited[0]&[1];
                    // APP sets [1] in do_system_init_fn after s_resume_cores.
                    // ets_set_appcpu_boot_addr still raises s_cpu_up/s_cpu_inited
                    // via set_appcpu_up_flags (early PRO wait) and stashes
                    // APPCPU_BOOT_ADDR so Machine unhalts core 1 at call_start_cpu1.
                    let mut app_cpu = XtensaLx7::new_app_cpu();
                    // DRAM below PRO stack (fast_boot ~0x3FCD_FFF0); 16B aligned.
                    app_cpu.set_sp(0x3FCD_8000);
                    // Real window overflow/underflow on both cores, as the
                    // rom-boot and flash-boot paths run. The shadow-window
                    // mode keyed saved registers by FreeRTOS TCB; an
                    // interrupt-exit task switch on core 1 (TinyUSB event on
                    // the Arduino Nano ESP32) then ran `esp_event_loop_run`
                    // on the idle task's window chain and it asserted in
                    // `xQueueSemaphoreTake` with a NULL queue.
                    labwired_core::boot::esp32s3::prime_faithful_windows(&mut pro_cpu);
                    labwired_core::boot::esp32s3::prime_faithful_windows(&mut app_cpu);
                    let mut machine =
                        labwired_core::Machine::new(pro_cpu, bus).with_secondary_cpu(app_cpu);
                    crate::log_ts::set_hz(machine.bus.cpu_hz);
                    // Fast boot: the mask ROM is a thunk harness, so core 1's
                    // reset vector holds no startup code. Wait for
                    // `ets_set_appcpu_boot_addr`.
                    machine.secondary_awaits_boot_addr = true;
                    machine.add_observer(metrics.clone());
                    eprintln!(
                        "labwired-cli test: ESP32-S3 fast-boot entry=0x{:08x} (dual-core APP_CPU)",
                        program.entry_point
                    );
                    machine
                }
            } else {
                let (mut esp_bus, pro_cpu, app_cpu) =
                    match labwired_core::system::builder::build_esp32_system_from_manifest_with_plugins(
                        manifest,
                        sys_path,
                        &crate::plugin_chip_yaml(plugins),
                    ) {
                        Ok(triple) => triple,
                        Err(e) => {
                            let msg = format!("{:#}", e);
                            error!("{}", msg);
                            write_config_error_outputs(
                                &args,
                                Some(&firmware_path),
                                system_path.as_ref(),
                                Some(&firmware_bytes),
                                Some(&resolved_limits),
                                msg,
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                    };
                // This branch returns before the generic ELF console setup.
                // Select the board's declared UART here too; tapping every
                // UART lets a wrong-channel assertion pass on UART0 output.
                if let Err(msg) = esp_bus.attach_host_console_echo(
                    &labwired_core::console::HostConsole::from_manifest(manifest),
                    uart_tx.clone(),
                    !args.no_uart_stdout,
                ) {
                    error!("{}", msg);
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        msg,
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                // Real partition table at flash 0x8000 when the PIO matrix
                // build left partitions.bin beside the firmware (or under
                // the usual _pio_work path). Enables esp_ota_get_running_partition
                // without a product-path OTA firmware thunk.
                if let Some(path) = resolve_esp_partitions_bin(std::path::Path::new(&firmware_path))
                {
                    match std::fs::read(&path) {
                        Ok(bytes) => {
                            if let Err(e) =
                                labwired_core::peripherals::esp32::flash_mmu::seed_esp32_flash_image(
                                    &mut esp_bus,
                                    Some(&bytes),
                                )
                            {
                                eprintln!(
                                    "labwired-cli test: warn: seed partitions from {}: {e}",
                                    path.display()
                                );
                            } else {
                                eprintln!(
                                    "labwired-cli test: seeded {} ({} bytes) @ flash 0x8000",
                                    path.display(),
                                    bytes.len()
                                );
                            }
                        }
                        Err(e) => eprintln!(
                            "labwired-cli test: warn: read partitions {}: {e}",
                            path.display()
                        ),
                    }
                }
                // Dual-core die: APP_CPU starts halted; PRO releases it through
                // the real boot path (ROM `ets_set_appcpu_boot_addr` →
                // Machine::release_secondary_cpu_if_requested). No firmware
                // flash-thunks, no forged s_cpu_up — APP_CPU runs call_start_cpu1.
                let mut machine =
                    labwired_core::Machine::new(pro_cpu, esp_bus).with_secondary_cpu(app_cpu);
                crate::log_ts::set_hz(machine.bus.cpu_hz);
                // Idle and CCOUNT poll-loop skips, as every other `test` path
                // (opt out with LABWIRED_IDLE_FAST_FORWARD=0). No per-step
                // observer: `counter_metrics` below.
                apply_run_speed_opts(&mut machine);
                if let Err(e) = machine.load_firmware(&program) {
                    return handle_load_error(
                        &args,
                        &metrics,
                        &resolved_limits,
                        &firmware_bytes,
                        &uart_tx,
                        &rtt_tx,
                        &itm_tx,
                        &machine.cpu,
                        &firmware_path,
                        system_path.as_ref(),
                        e,
                    );
                }
                // ESP32 manifest path: skip BROM emulation and jump directly to
                // the ELF entry point — matches the wasm/playground path
                // (`new_from_config_xtensa_esp32`) and the e2e test
                // (`e2e_labwired_ereader`). The BROM reset vector (0x4000_0400)
                // is fine for firmware compiled to boot from BROM, but playground
                // ELFs are pre-linked to start at the app entry.
                //
                // Seed both cores' stacks the way BROM would before
                // call_start_cpu0 / call_start_cpu1 (PRO high DRAM, APP separate
                // region below). See FIDELITY.md §C.
                machine.cpu.set_pc(program.entry_point as u32);
                machine.cpu.set_sp(0x3FFE_0000);
                if let Some(cpu1) = machine.cpu_secondary.as_mut() {
                    cpu1.set_sp(0x3FFD_8000);
                }
                // Post-BROM DRAM: flash chip descriptor + CCOUNT tick rates
                // that the skipped boot ROM would have left (no firmware patches).
                super::esp32_boot_state::seed_esp32_post_brom_dram(
                    &mut machine.bus,
                    &firmware_bytes,
                );
                // Real window overflow/underflow on both cores, as the S3
                // branch above runs. Shadow-window mode keeps displaced frames
                // off the stack, so an interrupt that walked the stack on
                // APP_CPU read garbage: the task watchdog's cross-core "print
                // backtrace" request raised an exception there and halted the
                // core. The firmware's own `xthal_window_spill` is correct
                // under faithful windows, so no spill thunk is installed. The
                // `arduino-esp32` profile below keeps shadow mode: it installs
                // its own shadow-only `xthal_window_spill_nw` thunk.
                if script_profile.as_deref() != Some("arduino-esp32") {
                    labwired_core::boot::esp32s3::prime_faithful_windows(&mut machine.cpu);
                    if let Some(cpu1) = machine.cpu_secondary.as_mut() {
                        labwired_core::boot::esp32s3::prime_faithful_windows(cpu1);
                    }
                }
                // `inputs.profile: arduino-esp32` opts into the FAST BOOT — the
                // same profile `snapshot capture` installs, from the one shared
                // home in core. Without it an Arduino-ESP32 sketch never
                // reaches setup() here, so the runner that owns `stimuli:` and
                // assertions could not exercise one at all.
                //
                // Installed AFTER the seeds above so its flash thunks are the
                // last writes into flash — seeding order clobbers otherwise.
                if script_profile.as_deref() == Some("arduino-esp32") {
                    let symbols = labwired_loader::extract_arduino_esp32_thunks(&firmware_bytes);
                    match labwired_core::system::xtensa::install_arduino_esp32_profile(
                        &mut machine,
                        symbols,
                        program.entry_point as u32,
                    ) {
                        Ok(p) => eprintln!(
                            "labwired-cli test: arduino-esp32 fast boot — {} thunks ({} symbols)",
                            p.thunks_installed,
                            p.symbols.len()
                        ),
                        Err(e) => {
                            eprintln!("error: arduino-esp32 profile: {e}");
                            return ExitCode::from(EXIT_RUNTIME_ERROR);
                        }
                    }
                }
                // What a deep-sleep wake-up reboots into: the image as set up
                // above (the bootloader reloads IRAM/DRAM, not RTC memory).
                machine.capture_esp32_deep_sleep_boot(
                    program.entry_point as u32,
                    0x3FFE_0000,
                    0x3FFD_8000,
                );
                machine
            };
            // Same pair as the generic ELF path. `None` keeps the scan; wasm
            // stays `Some` only and does not reach this arm.
            let rtt_enabled = rtt_flag
                || assertions
                    .iter()
                    .any(|a| matches!(a, TestAssertion::RttContains(_)));
            if rtt_enabled {
                let control_block =
                    labwired_loader::resolve_symbol_in_elf(&firmware_bytes, "_SEGGER_RTT");
                machine.bus.attach_segger_rtt(control_block);
                machine.bus.attach_rtt_sink(Some(rtt_tx.clone()), false);
            }
            if itm_enabled {
                machine.bus.attach_itm_output(Some(itm_tx.clone()), false);
            }
            let fault_evidence = handle_faults(&mut machine.bus, &faults);
            let exit_code = execute_test_loop(&mut TestExecutionContext {
                args: &args,
                machine: &mut machine,
                resolved_limits: &resolved_limits,
                assertions: &assertions,
                firmware_bytes: &firmware_bytes,
                provenance_firmware_bytes: &firmware_bytes,
                uart_tx: &uart_tx,
                rtt_tx: &rtt_tx,
                itm_tx: &itm_tx,
                itm_enabled,
                metrics: &metrics,
                firmware_path: &firmware_path,
                system_path: system_path.as_ref(),
                faults: &faults,
                require_fault_fired,
                fault_evidence,
                stimuli: &stimuli,
                uart_injections: &uart_injections,
                // Xtensa (ESP32) path: never JIT-eligible (the RV32IMC JIT is
                // RISC-V only). Metrics come from the machine's counters: a
                // per-step observer would count the skipped iterations it
                // never sees, and its presence costs every instruction.
                jit_eligible: false,
                counter_metrics: true,
                machine_metrics: false,
                arch: labwired_core::Arch::XtensaLx7,
                stack_paint,
                chip_mem,
                system: resolved_system.as_ref(),
                semihost_capture,
            });
            // Device-block render readout (see `emit_device_block_readout` —
            // shared with the ELF-less S3 rom-boot arm).
            emit_device_block_readout(&machine.bus);
            if let Some(ref key) = api_key_opt {
                use sha2::{Digest, Sha256};
                let mut hasher = Sha256::new();
                hasher.update(&firmware_bytes);
                let firmware_hash = format!("{:x}", hasher.finalize());
                let duration_ms = run_start.elapsed().as_millis() as u64;
                let cycles = metrics.get_cycles();
                let exit_val: i32 = if exit_code == ExitCode::from(EXIT_PASS) {
                    0
                } else if exit_code == ExitCode::from(EXIT_ASSERT_FAIL) {
                    1
                } else if exit_code == ExitCode::from(EXIT_RUNTIME_ERROR) {
                    3
                } else {
                    2
                };
                api_client::record_run(key, &firmware_hash, cycles, duration_ms, exit_val);
            }
            return exit_code;
        }
    }

    let mut bus = match labwired_core::system::builder::build_system_bus_with_plugins(
        resolved_system.as_ref(),
        plugins,
    ) {
        Ok(bus) => bus,
        Err(e) => {
            let msg = format!("{:#}", e);
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                Some(&firmware_path),
                system_path.as_ref(),
                Some(&firmware_bytes),
                Some(&resolved_limits),
                msg,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // ESP32-C3 fast-boot (ELF app entry): behavioral models the declarative
    // stubs can't supply — same set `build_rom_boot_machine` / wasm C3 path
    // install. Without them, ROM clock bring-up faults on unmapped ANA_I2C
    // (0x6000_E000) and cache invalidate busy-polls forever.
    //
    // These stubs are the ELF-app-entry ALTERNATIVE to the faithful rom-boot
    // machine: `build_c3_rom_boot_machine` (below) installs the same set,
    // including the real 512-entry MMU table. On the rom-boot / capture /
    // resume paths that machine is built on THIS bus, so installing the
    // fast-boot stubs here would double-register `mmu_table` (a 128-entry
    // ELF-app-entry stub + the 512-entry rom-boot table). A resume snapshot
    // then carries two `mmu_table` blobs, and `apply_runtime_snapshot` — which
    // resolves peripherals by name to the FIRST match — misroutes the 512-entry
    // blob onto the 128-entry stub and fails ("snapshot has 512 entries, table
    // has 128"). Only install the fast-boot stubs on the plain ELF path.
    // Cortex-R5F: the RPU platform (GIC, UARTs, TTC) must be on the bus before
    // the console sink attaches below; the prepared CPU is consumed by the ARM
    // arm of the run dispatch.
    #[cfg(feature = "qemu-arm-system")]
    let mut cortex_r_cpu = None;
    if let Some(chip) = resolved_system
        .as_ref()
        .and_then(|s| s.chip_with_plugins(&crate::plugin_chip_yaml(plugins)).ok())
        .filter(|chip| {
            labwired_core::system::arch_policy::machine_family(chip).ok()
                == Some(labwired_core::system::arch_policy::MachineFamily::CortexR)
        })
    {
        #[cfg(feature = "qemu-arm-system")]
        match labwired_core::system::cortex_r::attach(&mut bus, &chip) {
            Ok(cpu) => cortex_r_cpu = Some(cpu),
            Err(error) => {
                write_config_error_outputs(
                    &args,
                    Some(&firmware_path),
                    system_path.as_ref(),
                    Some(&firmware_bytes),
                    Some(&resolved_limits),
                    format!("{error:#}"),
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        }
        #[cfg(not(feature = "qemu-arm-system"))]
        let _ = chip;
    }
    #[cfg(feature = "qemu-arm-system")]
    let mut arm7_cpu = None;
    if let Some(chip) = resolved_system
        .as_ref()
        .and_then(|s| s.chip_with_plugins(&crate::plugin_chip_yaml(plugins)).ok())
        .filter(|chip| {
            labwired_core::system::arch_policy::machine_family(chip).ok()
                == Some(labwired_core::system::arch_policy::MachineFamily::Arm7Tdmi)
        })
    {
        #[cfg(feature = "qemu-arm-system")]
        match labwired_core::system::arm7::attach(&mut bus, &chip) {
            Ok(cpu) => arm7_cpu = Some(cpu),
            Err(error) => {
                write_config_error_outputs(
                    &args,
                    Some(&firmware_path),
                    system_path.as_ref(),
                    Some(&firmware_bytes),
                    Some(&resolved_limits),
                    format!("{error:#}"),
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        }
        #[cfg(not(feature = "qemu-arm-system"))]
        let _ = chip;
    }

    let rom_boot_path =
        args.rom_boot || args.capture_app_entry.is_some() || args.resume_snapshot.is_some();
    if !rom_boot_path {
        let fast_boot_chip = system_path.as_ref().and_then(|sys_path| {
            labwired_config::SystemManifest::from_file(sys_path)
                .ok()
                .and_then(|m| {
                    let chip_dir = sys_path
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new("."));
                    labwired_config::ChipDescriptor::resolve_with(
                        &m.chip,
                        chip_dir,
                        &crate::plugin_chip_yaml(plugins),
                    )
                    .ok()
                    .map(|c| c.name)
                })
        });
        if fast_boot_chip.as_deref() == Some("esp32c3") {
            // SPIMEM / ANA I2C / cache / SYSTIMER / SAR / RMT / MMU+XIP /
            // irq routing — see esp32_boot_state::install_esp32c3_fast_boot.
            super::esp32_boot_state::install_esp32c3_fast_boot(
                &mut bus,
                std::path::Path::new(&firmware_path),
            );
        }
        // ESP32-C2: interrupt routing through the matrix and the ROM's
        // UART0 console rate, as the shared builder's fast boot sets them
        // (`boot::esp32c2_rom`).
        if fast_boot_chip
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("esp32c2"))
        {
            labwired_core::boot::esp32c2_rom::arm_interrupt_matrix(&mut bus);
            labwired_core::boot::esp32c2_rom::seed_console_uart(&mut bus);
        }
        // ESP32-C6: SPI_MEM + partition seed + ROM .data pointers (CLI RISC-V
        // path does not go through builder/riscv.rs).
        if let Some(sys_path) = system_path.as_ref() {
            if let Ok(manifest) = labwired_config::SystemManifest::from_file(sys_path) {
                let chip_dir = sys_path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."));
                if let Ok(chip) = labwired_config::ChipDescriptor::resolve_with(
                    &manifest.chip,
                    chip_dir,
                    &crate::plugin_chip_yaml(plugins),
                ) {
                    labwired_core::boot::esp32c6_rom::maybe_install_arduino_flash(&mut bus, &chip);
                }
            }
        }
    }

    let uart_tx = Arc::new(Mutex::new(Vec::new()));
    let console = system_path
        .as_ref()
        .and_then(|path| labwired_config::SystemManifest::from_file(path).ok())
        .map(|manifest| labwired_core::console::HostConsole::from_manifest(&manifest))
        .unwrap_or(labwired_core::console::HostConsole::Undeclared);
    // The declared UART (else every UART), plus ESP32-C3 / S3 Arduino USB-CDC
    // `Serial` on USB_SERIAL_JTAG so uart_contains works for stock sketches;
    // undeclared folds UART0 and USB-Serial-JTAG through one `ConsoleMerge` so
    // output the ROM mirrors onto both appears once. The rule is
    // `SystemBus::attach_run_console`, shared with world ELF nodes.
    for note in bus.attach_run_console(
        &console,
        labwired_core::console::ConsoleBootPath::Elf,
        uart_tx.clone(),
        !args.no_uart_stdout,
    ) {
        warn!("{note}");
    }
    // Let any attached IO-Link master record what it received over IO-Link into
    // the same captured buffer, so `uart_contains` can assert on the MASTER
    // side (MASTER PD= / MASTER VERDICT / MASTER EVENT), not just the device
    // console. No-op when no IO-Link master is attached.
    bus.attach_iolink_master_log_sink(uart_tx.clone());

    // Dedicated RTT stream. Enabled by `--rtt` or by the presence of an
    // `rtt_contains` assertion. The capture buffer never mixes with UART,
    // semihosting, or ITM.
    let rtt_enabled = rtt_flag
        || assertions
            .iter()
            .any(|a| matches!(a, TestAssertion::RttContains(_)));
    let rtt_tx = Arc::new(Mutex::new(Vec::<u8>::new()));
    let itm_enabled = itm_capture_enabled(itm_flag, &assertions);
    let itm_tx = Arc::new(Mutex::new(Vec::<u8>::new()));
    if rtt_enabled {
        let control_block = labwired_loader::resolve_symbol_in_elf(&firmware_bytes, "_SEGGER_RTT");
        bus.attach_segger_rtt(control_block);
        bus.attach_rtt_sink(Some(rtt_tx.clone()), false);
    }

    let program = match labwired_loader::load_elf(&firmware_path) {
        Ok(program) => program,
        Err(e) => {
            let msg = format!("{:#}", e);
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                Some(&firmware_path),
                system_path.as_ref(),
                Some(&firmware_bytes),
                Some(&resolved_limits),
                msg,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    if let Some(system) = &resolved_system {
        let declaration = system
            .chip_with_plugins(&crate::plugin_chip_yaml(plugins))
            .and_then(|chip| labwired_core::system::arch_policy::machine_family(&chip));
        match declaration {
            Ok(
                labwired_core::system::arch_policy::MachineFamily::CortexA
                | labwired_core::system::arch_policy::MachineFamily::CortexR
                | labwired_core::system::arch_policy::MachineFamily::Arm7Tdmi,
            ) if program.arch != labwired_core::Arch::Arm => {
                write_config_error_outputs(
                    &args,
                    Some(&firmware_path),
                    system_path.as_ref(),
                    Some(&firmware_bytes),
                    Some(&resolved_limits),
                    "Cortex-A7 requires a 32-bit ARM ELF; firmware architecture does not match the declared chip".into(),
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            Err(error) => {
                write_config_error_outputs(
                    &args,
                    Some(&firmware_path),
                    system_path.as_ref(),
                    Some(&firmware_bytes),
                    Some(&resolved_limits),
                    error.to_string(),
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            _ => {}
        }
    }

    let metrics = std::sync::Arc::new(labwired_core::metrics::PerformanceMetrics::new());

    // The RV64 hart has no per-instruction observer of its own to feed and
    // no JIT, so it takes the same counter-metrics / exact-window path as a
    // Cortex-M bare-ELF run (`hosted_fast` below).
    let rv64_chip = resolved_system
        .as_ref()
        .and_then(|s| {
            s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                .ok()
        })
        .is_some_and(|c| labwired_core::cpu::riscv64::is_rv64_chip(&c));
    macro_rules! run_machine {
        ($machine:expr) => {{
            let mut machine = $machine;
            apply_run_speed_opts(&mut machine);
            // JIT-eligible RISC-V runs source cycles/instructions from the
            // machine's own counters (see `execute_test_loop`), so the metrics
            // step observer must NOT be installed — its presence would gate the
            // RV32IMC JIT's correctness check shut. Every other run keeps the
            // exact current behavior: metrics is the live per-step observer.
            // Gate on the `jit-core` build feature, which enables ONLY the core
            // `jit` feature (NOT `event-scheduler` — see crates/cli/Cargo.toml
            // for why the scheduler is deliberately left out). The C3
            // tick-widening path is byte-identical without the scheduler; that
            // is proven empirically by the differential tests
            // (riscv_jit_c3_oled_test_differential: JIT on vs off, and
            // riscv_tick_interval_fidelity_differential: tick interval 1 vs 64),
            // not by the scheduler. In a plain build `cfg!` is false, so every
            // run keeps the exact current observer-based, single-step behavior.
            let jit_eligible = cfg!(feature = "jit-core")
                && riscv_jit_test_eligible(
                    &args,
                    &resolved_limits,
                    &assertions,
                    &machine,
                    program.arch,
                );
            // Cortex-M bare-ELF runs (the hosted labwired_run path for every
            // STM32/nRF/RP/EFR board): metrics from the machine's counters
            // instead of a per-step observer (which costs every instruction
            // and disables the core's fast batch paths), and CPU windows
            // planned at the bus's max-safe interval with exact boundaries
            // (`Machine::exact_batch_boundaries`). Machine and bus intervals
            // stay in sync; exact boundaries keep peripheral event cadence
            // identical to interval-1. Outputs match the per-instruction run;
            // only `cycles` in result.json changes, to the machine clock. AVR
            // joins under the same widen gate as Arm (walk-free bus, no
            // gpio_device needing per-cycle service). Opt out with
            // LABWIRED_HOSTED_FAST=0.
            let hosted_fast = !jit_eligible
                && (program.arch == labwired_core::Arch::Arm
                    || program.arch == labwired_core::Arch::Avr
                    || program.arch == labwired_core::Arch::Rx
                    || program.arch == labwired_core::Arch::Mips
                    || program.arch == labwired_core::Arch::Aarch64
                    || rv64_chip)
                && std::env::var("LABWIRED_HOSTED_FAST").as_deref() != Ok("0");
            if !jit_eligible && !hosted_fast {
                machine.add_observer(metrics.clone());
            }
            if hosted_fast {
                // Only where the per-cycle tick has no work of its own (no CAN
                // tester or bridge, no GPIO device needing service): those are
                // serviced per tick and would see the wide window.
                let wide = machine.max_safe_tick_interval();
                if wide > 1 && machine.bus.per_cycle_tick_is_trivial() {
                    machine.config.peripheral_tick_interval = wide;
                    machine.bus.config.peripheral_tick_interval = wide;
                    machine.exact_batch_boundaries = true;
                    crate::log_ts::eventln!(
                        "labwired-cli test: hosted fast path (exact windows up to {wide} cycles)"
                    );
                }
            }
            if itm_enabled {
                machine.bus.attach_itm_output(Some(itm_tx.clone()), false);
            }
            let fault_evidence = handle_faults(&mut machine.bus, &faults);
            let exit = execute_test_loop(&mut TestExecutionContext {
                args: &args,
                machine: &mut machine,
                resolved_limits: &resolved_limits,
                assertions: &assertions,
                firmware_bytes: &firmware_bytes,
                provenance_firmware_bytes: &firmware_bytes,
                uart_tx: &uart_tx,
                rtt_tx: &rtt_tx,
                itm_tx: &itm_tx,
                itm_enabled,
                metrics: &metrics,
                firmware_path: &firmware_path,
                system_path: system_path.as_ref(),
                faults: &faults,
                require_fault_fired,
                fault_evidence,
                stimuli: &stimuli,
                uart_injections: &uart_injections,
                jit_eligible,
                counter_metrics: false,
                machine_metrics: hosted_fast,
                arch: program.arch,
                stack_paint,
                chip_mem,
                system: resolved_system.as_ref(),
                semihost_capture,
            });
            // Test and Run must expose the same engine-owned bus trace.
            // Emit after execution, from the actual machine that produced
            // result.json, so the hosted lab cannot display canned SPI bytes.
            super::run::export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
            exit
        }};
    }

    // Set by the generic (non-Espressif) Xtensa arm below; read inside the macro.
    #[allow(unused_mut)]
    let mut xtensa_entry: Option<u32> = None;
    macro_rules! setup_and_run {
        ($cpu:expr) => {{
            setup_and_run!(@machine labwired_core::Machine::new($cpu, bus))
        }};
        (@machine $machine:expr) => {{
            let mut machine = $machine;
            crate::log_ts::set_hz(machine.bus.cpu_hz);
            // FreeRTOS on ESP32-C3 is interrupt-driven (yield + SYSTIMER tick).
            // Instruction batching freezes peripheral tick / IRQ delivery
            // across large step batches and strands the scheduler — same
            // reason rom-boot forces cycle-accurate stepping.
            if machine.bus.irq_fabric.esp32c3.routing {
                machine.config.batch_mode_enabled = false;
            }
            if let Err(e) = machine.load_firmware(&program) {
                return handle_load_error(
                    &args,
                    &metrics,
                    &resolved_limits,
                    &firmware_bytes,
                    &uart_tx,
                    &rtt_tx,
                    &itm_tx,
                    &machine.cpu,
                    &firmware_path,
                    system_path.as_ref(),
                    e,
                );
            }
            // RX starts at the fixed reset vector, as the silicon does.
            if matches!(program.arch, labwired_core::Arch::Rx) {
                match labwired_core::system::rx::reset_pc(&machine.bus) {
                    Ok(pc) => machine.cpu.set_pc(pc),
                    Err(e) => error!("{e:#}"),
                }
            }
            if let Some(pc) = xtensa_entry {
                machine.cpu.set_pc(pc);
            }
            // MIPS starts at the reset vector 0xBFC00000 once the image's
            // boot ISA has been checked.
            if matches!(program.arch, labwired_core::Arch::Mips) {
                use labwired_core::Cpu as _;
                match machine.cpu.reset(&mut machine.bus) {
                    Ok(()) => machine.cpu.set_pc(labwired_core::cpu::mips::RESET_VECTOR),
                    Err(e) => error!("{e:#}"),
                }
            }
            // MSP430 starts at the address in the reset vector (0xFFFE).
            if matches!(program.arch, labwired_core::Arch::Msp430) {
                use labwired_core::Cpu as _;
                if let Err(e) = machine.cpu.reset(&mut machine.bus) {
                    error!("MSP430 reset vector: {e:#}");
                }
            }
            // RISC-V Arduino-ESP32 images enter at `call_start_cpu0`, which
            // assumes the second-stage bootloader already left a DRAM stack.
            // Cortex-M gets SP from the vector table in `load_firmware`; RISC-V
            // does not — seed SP at the top of chip RAM (16B aligned) and force
            // PC to the ELF entry so we don't start at SP=0 → fault @ 0xfffffffc.
            if matches!(program.arch, labwired_core::Arch::RiscV) {
                // C6: re-seed ROM interface pointers after ELF load. Mask-ROM
                // unpack never ran; without this multi_heap_register_impl
                // jalrs through garbage at heap_tlsf_table_ptr. No-op on
                // non-C6 (writes are to C6 HP-SRAM interface addresses).
                if let Some(sys_path) = system_path.as_ref() {
                    if let Ok(manifest) = labwired_config::SystemManifest::from_file(sys_path) {
                        let chip_dir = sys_path
                            .parent()
                            .unwrap_or_else(|| std::path::Path::new("."));
                        if let Ok(chip) = labwired_config::ChipDescriptor::resolve_with(
                            &manifest.chip,
                            chip_dir,
                            &crate::plugin_chip_yaml(plugins),
                        ) {
                            if labwired_core::boot::esp32c6_rom::is_esp32c6(&chip) {
                                labwired_core::boot::esp32c6_rom::seed_rom_data(&mut machine.bus);
                            }
                        }
                    }
                }
                // Fast-boot skips mask-ROM reset's `.data` unpack into high
                // DRAM (`ets_ops_table_ptr` / `rom_spiflash_legacy_*` /
                // `g_flash_guard_ops` @ 0x3FCD_FFxx). Without that copy, ROM
                // helpers jalr through garbage (fault @ 0x451c8082). Mirror the
                // wasm / e2e C3 fast-start path.
                {
                    use labwired_core::boot::esp32c3_rom::{c3_rom_data_init_writes, IROM_BASE};
                    let irom = machine
                        .bus
                        .extra_mem
                        .iter()
                        .find(|m| m.base_addr == IROM_BASE as u64)
                        .map(|m| m.data.clone());
                    if let Some(irom) = irom {
                        // Only apply when IROM looks real (not all-zero).
                        if irom.iter().any(|&b| b != 0) {
                            for (dst, bytes) in c3_rom_data_init_writes(&irom) {
                                for (i, b) in bytes.iter().enumerate() {
                                    let _ = machine.bus.write_u8(dst as u64 + i as u64, *b);
                                }
                            }
                        }
                    }
                }
                if let Some(sys_path) = system_path.as_ref() {
                    if let Ok(manifest) = labwired_config::SystemManifest::from_file(sys_path) {
                        let chip_dir = sys_path
                            .parent()
                            .unwrap_or_else(|| std::path::Path::new("."))
                            ;
                        if let Ok(chip) = labwired_config::ChipDescriptor::resolve_with(&manifest.chip, chip_dir, &crate::plugin_chip_yaml(plugins)) {
                            {
                                if chip.name.eq_ignore_ascii_case("esp32s31") {
                                    if let Err(e) = labwired_core::boot::esp32s31_rom::map_sibling_header(&mut machine.bus, &firmware_bytes, &firmware_path) {
                                        return handle_load_error(&args,&metrics,&resolved_limits,&firmware_bytes,&uart_tx,&rtt_tx,&itm_tx,&machine.cpu,&firmware_path,system_path.as_ref(),labwired_core::SimulationError::Other(format!("{e:#}")));
                                    }
                                }
                                let mut sp_top = labwired_core::boot::esp32s31_rom::stack_or_ram_top(&chip);
                                // ESP32-C3 boot stack placement:
                                // - IDF `SOC_DRAM_HIGH` = 0x3FCE_0000; SP must
                                //   be < that for `s_task_stack_is_sane_when_cache_frozen`.
                                // - BROM `.data` occupies ~0x3FCD_E710..0x3FCE_0000
                                //   (ets_ops / flash_guard tables). SP must sit
                                //   below that so the boot stack does not stomp
                                //   ROM globals (was: SP@0x3FCD_FFF0 → wild jalr).
                                if chip.name == "esp32c3" {
                                    const C3_BOOT_STACK_TOP: u32 = 0x3FCD_C000;
                                    sp_top = C3_BOOT_STACK_TOP;
                                }
                                // C6: stay below ROM-reserved HP SRAM so the
                                // boot stack cannot smash heap_tlsf_table_ptr
                                // @ 0x4087_ffd8 (and friends).
                                if chip.name.to_ascii_lowercase().contains("esp32c6") {
                                    sp_top = labwired_core::boot::esp32c6_rom::app_stack_top();
                                }
                                machine.cpu.set_sp(sp_top & !0xF);
                            }
                            // ROM `g_uart_print`, which the ROM's own print
                            // init sets and the `.data` replay above leaves
                            // zero: without it ROM `uart_tx_one_char` (the
                            // esp-println `uart` path) drops every byte.
                            if chip.name == "esp32c3" {
                                labwired_core::boot::esp32c3_rom::seed_rom_console(
                                    &mut machine.bus,
                                );
                            }
                            // Arduino-ESP32 `system_early_init` validates the
                            // ESP app image magic (0xE9) at the DROM-mapped
                            // flash header (`0x3C03_0000` on this C3 link).
                            // ELF load leaves `.flash_rodata_dummy` (NOBITS)
                            // as zeros — on silicon that VA maps the on-flash
                            // image header. Seed the magic only (honest XIP
                            // content, not a firmware patch).
                            if chip.name == "esp32c3" {
                                // After ELF load: FlashXip serves flash via MMU.
                                // ELF landed in DROM extra_mem first — copy into
                                // the shared NOR image so rodata/appdesc remain
                                // visible through XIP; keep partitions @ 0x8000
                                // and the image magic at the rodata page base.
                                //
                                // Then program MMU entries only for pages that
                                // hold ELF DROM content (bootloader-equivalent
                                // DROM map). Leave other entries invalid so
                                // `spi_flash_mmap` can allocate free pages for
                                // the partition table at flash 0x8000.
                                let flash_arc = machine
                                    .bus
                                    .find_peripheral_index_by_name("spimem1_flash")
                                    .and_then(|idx| {
                                        machine.bus.peripherals[idx].dev.as_any().and_then(
                                            |a| {
                                                a.downcast_ref::<
                                                    labwired_core::peripherals::esp32s3::spi_mem_flash::SpiMemFlash,
                                                >()
                                                .map(|spi| spi.flash_backing())
                                            },
                                        )
                                    });
                                // Bootloader-equivalent MMU + flash image layout.
                                //
                                // C3 IROM/DROM share one table: entry =
                                // (vaddr>>16)&0x7F. `esp_ota_get_running_partition`
                                // does cache2phys(code) and requires the phys
                                // address to fall inside the factory app
                                // partition (default 0x10000). Identity map to
                                // flash 0 maps code to 0x3df8 — outside factory
                                // → abort(). Place the app image at the factory
                                // base and map virt page P → phys page
                                // (factory/PAGE + P).
                                //
                                // Leave unused entries invalid so spi_flash_mmap
                                // can allocate free pages for the partition
                                // table at flash 0x8000.
                                // C3 MMU entry_id = (vaddr >> 16) & 0x7F — IROM
                                // (0x4200_xxxx) and DROM (0x3C00_xxxx) share the
                                // same 128-entry table (0x4200&0x7F == 0, not
                                // 0x20). Factory app partition @ flash 0x10000.
                                // cache2phys(IROM code) must land inside app0 or
                                // esp_ota_get_running_partition aborts.
                                const PAGE: usize = 64 * 1024;
                                const FACTORY_OFF: usize = 0x1_0000;
                                const FACTORY_PAGE: u32 = (FACTORY_OFF / PAGE) as u32; // 1
                                // Flash pages start either zero-filled (legacy) or
                                // NOR-erased 0xFF (`LinearMemory::new_erased`, #777).
                                // Occupancy must treat BOTH pads as blank — otherwise
                                // every 64 KiB page looks "used", the MMU table fills
                                // (62 entries), spi_flash_mmap has no free slots for
                                // partitions @ 0x8000, and Arduino C3 hangs with no
                                // UART (matrix boot_fail since secure-boot-lab).
                                let flash_page_has_payload = |page: &[u8]| -> bool {
                                    !(page.iter().all(|&b| b == 0)
                                        || page.iter().all(|&b| b == 0xFF))
                                };
                                // virt_page index within the 8 MiB window
                                let mut virt_pages: Vec<u32> = Vec::new();
                                let irom_len = machine.bus.flash.data.len();
                                for page in 0..irom_len.div_ceil(PAGE) {
                                    if page >= 128 {
                                        break;
                                    }
                                    let start = page * PAGE;
                                    let end = (start + PAGE).min(irom_len);
                                    if flash_page_has_payload(
                                        &machine.bus.flash.data[start..end],
                                    ) {
                                        virt_pages.push(page as u32);
                                    }
                                }
                                if let Some(flash) = flash_arc {
                                    let mut f = flash.lock().unwrap();
                                    let drom_snapshot: Option<Vec<u8>> = machine
                                        .bus
                                        .extra_mem
                                        .iter()
                                        .find(|m| m.base_addr == 0x3C00_0000)
                                        .map(|m| m.data.clone());
                                    if let Some(drom) = drom_snapshot {
                                        for page in 0..drom.len().div_ceil(PAGE)
                                        {
                                            if page >= 128 {
                                                break;
                                            }
                                            let start = page * PAGE;
                                            let end = (start + PAGE).min(drom.len());
                                            // DROM extra_mem is still zero-filled.
                                            if !drom[start..end].iter().any(|&b| b != 0)
                                            {
                                                continue;
                                            }
                                            if !virt_pages.contains(&(page as u32)) {
                                                virt_pages.push(page as u32);
                                            }
                                            let dst = FACTORY_OFF + start;
                                            if dst + (end - start) <= f.len() {
                                                f[dst..dst + (end - start)]
                                                    .copy_from_slice(&drom[start..end]);
                                            }
                                        }
                                    }
                                    // Mirror IROM into factory pages (cache2phys);
                                    // execute still uses bus.flash at 0x4200_0000.
                                    // Skip NOR-erased 0xFF pad (and legacy 0x00) so
                                    // we do not clobber DROM bytes already seeded.
                                    for page in virt_pages.clone() {
                                        let start = page as usize * PAGE;
                                        let end = (start + PAGE).min(irom_len);
                                        let dst = FACTORY_OFF + start;
                                        if start >= irom_len || dst >= f.len() {
                                            continue;
                                        }
                                        let n = (end - start).min(f.len() - dst);
                                        for i in 0..n {
                                            let b = machine.bus.flash.data[start + i];
                                            if b != 0 && b != 0xFF {
                                                f[dst + i] = b;
                                            }
                                        }
                                    }
                                    if let Some(p) = resolve_esp_partitions_bin(
                                        std::path::Path::new(&firmware_path),
                                    ) {
                                        if let Ok(pt) = std::fs::read(&p) {
                                            let n = pt.len().min(0xC00);
                                            f[0x8000..0x8000 + n]
                                                .copy_from_slice(&pt[..n]);
                                        }
                                    }
                                    // App image magic at the DROM page base of
                                    // `_rodata_reserved_start`: IDF 5 links
                                    // rodata after the text, so the page moves
                                    // with the text size (VA 0x3C03_0000 on a
                                    // small sketch, 0x3C04_0000 once the text
                                    // passes 192 KiB). Keep 0x30000 for an ELF
                                    // without `.flash.appdesc`.
                                    let magic_off = FACTORY_OFF
                                        + esp_appdesc_page_offset(
                                            std::path::Path::new(&firmware_path),
                                            0x3C00_0000,
                                        )
                                        .unwrap_or(0x30000);
                                    if f.len() > magic_off {
                                        f[magic_off] = 0xE9;
                                    }
                                }
                                virt_pages.sort_unstable();
                                virt_pages.dedup();
                                for vp in &virt_pages {
                                    let phys = FACTORY_PAGE + *vp;
                                    let mmu_addr = 0x600C_5000u64 + (*vp as u64) * 4;
                                    let _ = machine.bus.write_u32(mmu_addr, phys);
                                }
                                if !virt_pages.is_empty() {
                                    eprintln!(
                                        "labwired-cli test: C3 MMU factory@{:#x} mapped {} virt page(s) {:?} → phys+{}; free entries for mmap",
                                        FACTORY_OFF,
                                        virt_pages.len(),
                                        virt_pages,
                                        FACTORY_PAGE
                                    );
                                }
                            }
                            // C6: bootloader-equivalent factory layout + SPI_MEM MMU
                            // + FlashXip. IROM/DROM share 0x4200_0000; MMU lives in
                            // SPI0 MMU_ITEM_INDEX/CONTENT (VALID=BIT(9), 256×64KiB).
                            // Leave unused entries invalid so spi_flash_mmap can
                            // allocate free pages for the partition table @ 0x8000.
                            if labwired_core::boot::esp32c6_rom::is_esp32c6(&chip) {
                                use labwired_core::boot::esp32c6_rom::{
                                    map_factory_app, FACTORY_APP_OFFSET, MMU_VALID,
                                };
                                let partitions = resolve_esp_partitions_bin(
                                    std::path::Path::new(&firmware_path),
                                )
                                .and_then(|p| std::fs::read(p).ok());
                                let virt_pages = map_factory_app(
                                    &mut machine.bus,
                                    &firmware_bytes,
                                    partitions.as_deref(),
                                );
                                if !virt_pages.is_empty() {
                                    eprintln!(
                                        "labwired-cli test: C6 MMU factory@{:#x} mapped {} virt page(s) {:?} → phys+{}; VALID={:#x}; free entries for PT mmap",
                                        FACTORY_APP_OFFSET,
                                        virt_pages.len(),
                                        virt_pages,
                                        FACTORY_APP_OFFSET / 0x1_0000,
                                        MMU_VALID
                                    );
                                }
                            }
                        }
                    }
                }
                machine.cpu.set_pc(program.entry_point as u32);
            }
            run_machine!(machine)
        }};
    }

    // EM_MCHP_PIC images read as PIC18 until the chip names PIC16.
    let program_arch = resolved_system
        .as_ref()
        .and_then(|s| {
            s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                .ok()
        })
        .map(|c| labwired_core::system::arch_policy::image_arch_for_chip(program.arch, c.arch))
        .unwrap_or(program.arch);
    let exit_code = match program_arch {
        labwired_core::Arch::Arm => {
            use labwired_core::system::arch_policy::MachineFamily;
            let family = match arm_test_family(resolved_system.as_ref(), plugins) {
                Ok(family) => family,
                Err(error) => {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        error.to_string(),
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            };
            if family == MachineFamily::CortexR {
                if args.rom_boot || args.resume_snapshot.is_some() {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "Cortex-R5F boot ROM/FSBL boot and snapshot resume are not implemented; use an initialized-memory ELF without --rom-boot or --resume-snapshot".into(),
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                #[cfg(feature = "qemu-arm-system")]
                {
                    let cpu = cortex_r_cpu
                        .take()
                        .expect("Cortex-R5F CPU is prepared with the bus");
                    setup_and_run!(cpu)
                }
                #[cfg(not(feature = "qemu-arm-system"))]
                {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "Cortex-R5F needs a native build with --features qemu-arm-system".into(),
                    );
                    ExitCode::from(EXIT_CONFIG_ERROR)
                }
            } else if family == MachineFamily::Arm7Tdmi {
                if args.rom_boot || args.resume_snapshot.is_some() {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "ARM7TDMI boot ROM and snapshot resume are not implemented; use a bare-metal ELF without --rom-boot or --resume-snapshot".into(),
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                #[cfg(feature = "qemu-arm-system")]
                {
                    let cpu = arm7_cpu
                        .take()
                        .expect("ARM7TDMI CPU is prepared with the bus");
                    setup_and_run!(cpu)
                }
                #[cfg(not(feature = "qemu-arm-system"))]
                {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "ARM7TDMI needs a native build with --features qemu-arm-system".into(),
                    );
                    ExitCode::from(EXIT_CONFIG_ERROR)
                }
            } else if family == MachineFamily::CortexA {
                if args.rom_boot || args.resume_snapshot.is_some() {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "Cortex-A7 ROM/Linux boot and snapshot resume are not implemented; use an initialized-memory ELF without --rom-boot or --resume-snapshot".into(),
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                #[cfg(feature = "qemu-arm")]
                {
                    let cpu = match arm_test_cortex_a_core(resolved_system.as_ref(), plugins)
                        .and_then(|core| Ok(labwired_core::cpu::CortexA7::with_core(core)?))
                    {
                        Ok(cpu) => cpu,
                        Err(error) => {
                            write_config_error_outputs(
                                &args,
                                Some(&firmware_path),
                                system_path.as_ref(),
                                Some(&firmware_bytes),
                                Some(&resolved_limits),
                                error.to_string(),
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                    };
                    setup_and_run!(cpu)
                }
                #[cfg(not(feature = "qemu-arm"))]
                {
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        "Cortex-A7 needs a native build with --features qemu-arm".into(),
                    );
                    ExitCode::from(EXIT_CONFIG_ERROR)
                }
            } else {
                let (cpu, _nvic) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
                setup_and_run!(cpu)
            }
        }
        labwired_core::Arch::RiscV => {
            if let Some(snap_path) = &args.resume_snapshot {
                // ── Resume from a captured app-entry snapshot (no cold boot) ──
                // Build the SAME faithful rom-boot machine (which loads the real
                // boot ROM + flash image and wires every peripheral), then stamp
                // the snapshot on top. take_runtime_snapshot skips the flash/rom
                // mirrors — they are re-derived here from the freshly-loaded
                // flash — so restoring REQUIRES the identical firmware, enforced
                // by the self-key gate below. The snapshot overwrites the CPU's
                // PC to app-entry, so the mask ROM is never replayed: execution
                // starts in the application immediately.
                let snap_bytes = match std::fs::read(snap_path) {
                    Ok(b) => b,
                    Err(e) => {
                        let msg = format!("cannot read resume snapshot {snap_path:?}: {e}");
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                };
                let snap = match labwired_core::runtime_snapshot::MachineRuntimeSnapshot::from_bytes(
                    &snap_bytes,
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        // Corrupt or version-mismatched blob. Snapshot-invalid:
                        // write NO result.json so the caller cold-boots and
                        // refreshes the cache.
                        error!("invalid resume snapshot {snap_path:?}: {e}; cold-boot required");
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                };
                let (chip, fw_sha) = match crate::rom_boot_flash_self_key() {
                    Some(v) => v,
                    None => {
                        let msg = "--resume-snapshot needs LABWIRED_ESP32C3_FLASH set (the same \
                                   flash image the snapshot was captured against)"
                            .to_string();
                        error!("{}", msg);
                        write_config_error_outputs(
                            &args,
                            Some(&firmware_path),
                            system_path.as_ref(),
                            Some(&firmware_bytes),
                            Some(&resolved_limits),
                            msg,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                };
                if let Err(e) = snap.validate_self_key(chip, &fw_sha) {
                    // Stale/foreign snapshot (captured against a different chip or
                    // firmware). Write NO result.json so a cache-backed caller
                    // treats it as "resume did not run" and cold-boots to refresh
                    // the cache — the snapshot-invalid contract the resume-error
                    // fallback in the run service depends on.
                    error!("resume snapshot self-key mismatch ({e}); cold-boot required");
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                let mut machine = match crate::build_c3_rom_boot_machine(bus, None) {
                    Ok(m) => m,
                    Err(code) => return code,
                };
                crate::log_ts::set_hz(machine.bus.cpu_hz);
                if let Err(e) = machine.apply_runtime_snapshot(&snap) {
                    // The snapshot self-keyed clean (same chip + firmware) but is
                    // structurally incompatible with the freshly-built machine —
                    // e.g. a stale blob captured by an older, buggy core whose bus
                    // topology differs (the C3 double-`mmu_table` window). This is
                    // a snapshot-invalid signal, NOT a firmware fault: deliberately
                    // write NO result.json so the caller (which resumes from a
                    // cache) sees the resume did not run and falls back to a cold
                    // `--rom-boot`, refreshing the cache with a compatible capture.
                    // Same contract as a self-key mismatch above.
                    error!(
                        "resume snapshot incompatible with this machine ({e}); \
                         cold-boot required (stale/foreign snapshot)"
                    );
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
                eprintln!(
                    "labwired-riscv: resumed from app-entry snapshot {snap_path:?} (chip {chip}); \
                     mask-ROM replay skipped"
                );
                run_machine!(machine)
            } else if args.rom_boot {
                // Faithful boot: real mask ROM → 2nd-stage bootloader → app,
                // loading from the flash image (LABWIRED_ESP32C3_FLASH), on
                // the SAME from_config bus — external devices and assertions
                // work exactly as on the fast-boot path. The ELF is NOT
                // loaded into memory (the flash image is the program; the
                // ELF still feeds symbols/diagnostics).
                let machine = match crate::build_c3_rom_boot_machine(bus, None) {
                    Ok(m) => m,
                    Err(code) => return code,
                };
                crate::log_ts::set_hz(machine.bus.cpu_hz);
                run_machine!(machine)
            } else if let Some(chip) = resolved_system
                .as_ref()
                .and_then(|s| {
                    s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                        .ok()
                })
                .filter(labwired_core::cpu::riscv64::is_rv64_chip)
            {
                // `core: rv64…` runs the 64-bit hart, not the RV32 core.
                setup_and_run!(labwired_core::cpu::RiscV64::for_chip(&chip))
            } else {
                let mut cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
                // C3 has no standard CLINT (line 7 is an ESP matrix line).
                // Default mtimecmp=0 self-pends MTIP and breaks FreeRTOS first
                // yield via FROM_CPU — same disable as rom-boot.
                if bus.irq_fabric.esp32c3.routing {
                    cpu.mtimecmp = u64::MAX;
                }
                let chip_name = resolved_system
                    .as_ref()
                    .and_then(|s| s.chip_with_plugins(&crate::plugin_chip_yaml(plugins)).ok())
                    .map(|chip| chip.name);
                match chip_name.as_deref() {
                    Some(name) if name.eq_ignore_ascii_case("esp32c2") => {
                        labwired_core::boot::esp32c2_rom::prepare_fast_boot_cpu(&mut cpu);
                    }
                    // Same chip test as the C3 fast-boot install above.
                    Some("esp32c3") if bus.irq_fabric.esp32c3.routing => {
                        labwired_core::boot::esp32c3_rom::prepare_fast_boot_cpu(&mut cpu);
                    }
                    _ => {}
                }
                setup_and_run!(@machine labwired_core::system::riscv_smp::machine_for_chip(cpu, bus, chip_name.as_deref().unwrap_or_default(), std::convert::identity))
            }
        }
        labwired_core::Arch::XtensaLx7 => {
            let generic_xtensa = resolved_system
                .as_ref()
                .and_then(|s| {
                    s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                        .ok()
                })
                .is_some_and(|c| {
                    c.arch == labwired_config::Arch::Xtensa
                        && !c.is_espressif_xtensa()
                        && !c.is_esp8266()
                });
            if generic_xtensa {
                // A non-Espressif Xtensa core (the Renode sample controller):
                // its whole map is the from_config bus; it starts at the ELF
                // entry, which `load_firmware` does not set for Xtensa.
                xtensa_entry = Some(program.entry_point as u32);
                setup_and_run!(labwired_core::cpu::XtensaLx7::new())
            } else {
                // No system manifest present: plain configure path (no external devices).
                let cpu = labwired_core::system::xtensa::configure_xtensa(&mut bus);
                setup_and_run!(cpu)
            }
        }
        labwired_core::Arch::Avr => {
            // AVR is Harvard: code lives in the CPU flash image, not bus.flash.
            // Machine::load_firmware only walks bus memory maps, so seed the
            // interpreter with load_program_image (same as build_avr_node).
            // The chip names the part (ATmega328P by default, ATmega2560).
            let chip = resolved_system.as_ref().and_then(|system| {
                system
                    .chip_with_plugins(&crate::plugin_chip_yaml(plugins))
                    .ok()
            });
            let name = chip.as_ref().map_or("", |chip| chip.name.as_str());
            let mut cpu = labwired_core::cpu::Avr::for_chip_name(name);
            cpu.load_program_image(&program);
            // A named AVR UART with cpu_console: false already captures TX on
            // the bus. Adding the CPU sink would splice USART0 into that tap.
            let bus_only = match (&console, &resolved_system, &chip) {
                (labwired_core::console::HostConsole::Uart(tap), Some(system), Some(chip)) => {
                    labwired_core::bus::merged_peripheral_configs(chip, &system.manifest)
                        .iter()
                        .any(|p| {
                            p.id == *tap
                                && p.config.get("cpu_console").and_then(|v| v.as_bool())
                                    == Some(false)
                        })
                }
                _ => false,
            };
            if !bus_only {
                cpu.set_serial_sink(uart_tx.clone());
            }
            // SPI kits stay on the bus parking controller (SPDR clocks via
            // SystemBus::clock_parking_spi) so inspect can see the panel.
            // I²C slaves still move onto the CPU TWI model.
            cpu.take_bus_i2c_slaves(&mut bus);
            let machine = labwired_core::Machine::new(cpu, bus);
            crate::log_ts::set_hz(machine.bus.cpu_hz);
            run_machine!(machine)
        }
        labwired_core::Arch::Pic24 => {
            // PIC24 is Harvard: code lives in the CPU flash image.
            // UART1 TX is on the CPU, not a bus UART peripheral.
            let mut cpu = labwired_core::cpu::Pic24::new();
            cpu.load_program_image(&program);
            cpu.set_serial_sink(uart_tx.clone());
            let machine = labwired_core::Machine::new(cpu, bus);
            run_machine!(machine)
        }
        labwired_core::Arch::Pic18 => {
            // PIC18 is Harvard too: program memory is CPU-local and sized
            // from the chip; the EUSART TX register is on the CPU.
            let pic18_chip_name = resolved_system
                .as_ref()
                .and_then(|s| {
                    s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                        .ok()
                })
                .map(|c| c.name)
                .unwrap_or_else(|| {
                    // `for_chip_name("")` falls back to the 0x60 Access Bank
                    // split and the default flash size; say so rather than
                    // run a PIC18F4520 image on the wrong geometry silently.
                    warn!(
                        "PIC18: could not resolve the chip from the system manifest; \
                         using the default PIC18 geometry"
                    );
                    String::new()
                });
            let mut cpu = labwired_core::cpu::Pic18::for_chip_name(&pic18_chip_name);
            cpu.load_program_image(&program);
            cpu.set_serial_sink(uart_tx.clone());
            let machine = labwired_core::Machine::new(cpu, bus);
            run_machine!(machine)
        }
        labwired_core::Arch::Rx => {
            // RX is von Neumann: code flash and RAM are on the bus, and the
            // ICU is part of the core.
            setup_and_run!(labwired_core::cpu::Rx::new())
        }
        labwired_core::Arch::Mips => {
            // PIC32MZ: physical bus (RAM, program and boot flash, SFRs); the
            // EVIC is part of the core.
            setup_and_run!(labwired_core::cpu::Mips32::new())
        }
        labwired_core::Arch::Msp430 => {
            // The chip selects the 16-bit CPU or the CPUX; the core shares
            // the interrupt sources with the modules on the bus.
            let chip = resolved_system.as_ref().and_then(|s| {
                s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                    .ok()
            });
            let cpu = labwired_core::system::msp430::cpu_for(&mut bus, chip.as_ref());
            setup_and_run!(cpu)
        }
        labwired_core::Arch::Aarch64 => {
            // The PE's GICv3 and generic timer are part of the core; its
            // per-chip parameters (MPIDR, GIC bases, counter rate) come from
            // the chip name. Entry is the ELF entry, at EL3.
            let chip = resolved_system.as_ref().and_then(|s| {
                s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                    .ok()
            });
            let cpu = match &chip {
                Some(c) => labwired_core::cpu::Aarch64::for_chip(c),
                None => {
                    warn!("AArch64: could not resolve the chip; running without a GIC");
                    labwired_core::cpu::Aarch64::default()
                }
            };
            setup_and_run!(cpu)
        }
        labwired_core::Arch::Pic16 => {
            // PIC16 is Harvard as well: word-addressed program memory sized
            // from the chip, USART TX on the CPU. Reaching this arm means the
            // chip resolved (that is what retargeted the image).
            let pic16_chip_name = resolved_system
                .as_ref()
                .and_then(|s| {
                    s.chip_with_plugins(&|name| plugins.iter().find_map(|p| p.chip_yaml(name)))
                        .ok()
                })
                .map(|c| c.name)
                .unwrap_or_default();
            let mut cpu = labwired_core::cpu::Pic16::for_chip_name(&pic16_chip_name);
            match cpu.load_program_image(&program) {
                Ok(()) => {
                    cpu.set_serial_sink(uart_tx.clone());
                    let machine = labwired_core::Machine::new(cpu, bus);
                    run_machine!(machine)
                }
                // Bytes the part has no home for (e.g. an enhanced mid-range
                // image on a classic part) are a firmware/config mismatch.
                Err(msg) => {
                    error!("{}", msg);
                    write_config_error_outputs(
                        &args,
                        Some(&firmware_path),
                        system_path.as_ref(),
                        Some(&firmware_bytes),
                        Some(&resolved_limits),
                        msg,
                    );
                    ExitCode::from(EXIT_CONFIG_ERROR)
                }
            }
        }
        _ => {
            let msg = format!("Unsupported architecture: {:?}", program_arch);
            error!("{}", msg);
            write_config_error_outputs(
                &args,
                Some(&firmware_path),
                system_path.as_ref(),
                Some(&firmware_bytes),
                Some(&resolved_limits),
                msg,
            );
            ExitCode::from(EXIT_CONFIG_ERROR)
        }
    };

    // ── Best-effort run metering (Pro tier) ──────────────────────────────
    if let Some(ref key) = api_key_opt {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&firmware_bytes);
        let firmware_hash = format!("{:x}", hasher.finalize());

        let duration_ms = run_start.elapsed().as_millis() as u64;
        let cycles = metrics.get_cycles();
        // Encode exit code as an integer for the API payload.
        // EXIT_PASS=0, EXIT_ASSERT_FAIL=1, EXIT_CONFIG_ERROR=2, EXIT_RUNTIME_ERROR=3
        let exit_val: i32 = if exit_code == ExitCode::from(EXIT_PASS) {
            0
        } else if exit_code == ExitCode::from(EXIT_ASSERT_FAIL) {
            1
        } else if exit_code == ExitCode::from(EXIT_RUNTIME_ERROR) {
            3
        } else {
            2
        };

        // best-effort — don't block on failure
        api_client::record_run(key, &firmware_hash, cycles, duration_ms, exit_val);
    }

    exit_code
}

#[cfg(test)]
mod esp32s3_rom_boot_tests {
    use super::*;

    #[test]
    fn s3_module_memory_matches_flash_and_cs1_probes() {
        use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3Opts};
        use labwired_core::Bus;

        for (name, fast_mib, rom_mib, vendor) in [
            ("esp32s3", 4, 16, 0x0d),
            ("esp32-s3-wroom-1-n8", 8, 8, 0),
            ("esp32-s3-devkitc-1-n16r8-adc", 16, 16, 0x0d),
            ("esp32s3-devkitc-1-n16r8-bme280", 16, 16, 0x0d),
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("../../configs/systems/{name}.yaml"));
            let system = labwired_config::ResolvedSystem::from_manifest_file(&path).unwrap();
            let fast =
                Esp32s3Opts::try_for_system(&system.chip().unwrap(), &system.manifest).unwrap();
            let rom = esp32s3_rom_boot_opts(Some(&system));
            for (opts, mib) in [(fast, fast_mib), (rom, rom_mib)] {
                let mut bus = labwired_core::bus::SystemBus::new();
                let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
                let bytes: usize = mib << 20;
                assert_eq!(wiring.icache_backing.lock().unwrap().len(), bytes, "{name}");
                assert_eq!(wiring.dcache_backing.lock().unwrap().len(), bytes);

                if !opts.real_reset_boot {
                    labwired_core::boot::esp32s3::seed_esp32s3_rom_flashchip(
                        &mut bus,
                        opts.flash_size,
                    );
                    let chip = u64::from(bus.read_u32(0x3fce_ffe4).unwrap());
                    assert_eq!(bus.read_u32(chip + 4).unwrap(), bytes as u32);
                    assert_eq!(bus.read_u32(chip).unwrap() >> 16, bytes.ilog2());
                }

                // SPIMEM1 CS0 JEDEC RDID, then CS1 octal MR0/MR1 vendor probe.
                const SPI: u64 = 0x6000_2000;
                bus.write_u32(SPI + 0x34, 2).unwrap();
                bus.write_u32(SPI + 0x20, 0x7000_009f).unwrap();
                bus.write_u32(SPI + 0x28, 23).unwrap();
                bus.write_u32(SPI, 1 << 18).unwrap();
                assert_eq!(bus.read_u32(SPI + 0x58).unwrap() >> 16, bytes.ilog2());
                bus.write_u32(SPI + 0x34, 1).unwrap();
                bus.write_u32(SPI + 0x20, 0xf000_4040).unwrap();
                bus.write_u32(SPI + 0x28, 15).unwrap();
                bus.write_u32(SPI, 1 << 18).unwrap();
                assert_eq!((bus.read_u32(SPI + 0x58).unwrap() >> 8) & 0xff, vendor);
            }
        }
    }

    #[test]
    fn s3_rom_boot_releases_and_executes_app_cpu_on_the_hardware_edge() {
        use labwired_core::system::xtensa::configure_xtensa_esp32s3;
        use labwired_core::{Bus, Cpu};

        let system = labwired_config::ResolvedSystem::from_builtin_chip("esp32s3")
            .expect("built-in ESP32-S3 descriptor");
        let mut bus = labwired_core::bus::SystemBus::new();
        let wiring = configure_xtensa_esp32s3(&mut bus, &esp32s3_rom_boot_opts(Some(&system)));
        let mut machine = esp32s3_rom_boot_machine(wiring.cpu, bus);
        let reset_pc = machine.cpu_secondary.as_ref().expect("APP_CPU").get_pc();
        assert!(machine.cpu_secondary.as_ref().unwrap().halted);
        machine.step().expect("primary boot instruction");
        assert_eq!(machine.cpu_secondary.as_ref().unwrap().get_pc(), reset_pc);
        assert!(machine.cpu_secondary.as_ref().unwrap().halted);

        // The same real MMIO sequence used by ESP-IDF, not a host-side unhalt.
        machine.bus.write_u32(0x600c_0000, 0x6).unwrap();
        machine.bus.write_u32(0x600c_0000, 0x2).unwrap();
        for _ in 0..8 {
            machine.step().expect("dual-core ROM instruction");
        }
        let app_cpu = machine.cpu_secondary.as_ref().unwrap();
        assert!(
            !app_cpu.halted,
            "the reset falling edge must release APP_CPU"
        );
        assert_ne!(app_cpu.get_pc(), reset_pc, "APP_CPU must execute ROM code");
        assert!(app_cpu.faithful_windows);
        assert!(machine.cpu.faithful_windows);
    }

    #[test]
    fn s3_rom_boot_uses_the_descriptor_flash_capacity() {
        let system = labwired_config::ResolvedSystem::from_builtin_chip("esp32s3")
            .expect("built-in ESP32-S3 descriptor");
        let opts = esp32s3_rom_boot_opts(Some(&system));
        assert_eq!(opts.flash_size, 16 * 1024 * 1024);
        assert_eq!(opts.cpu_clock_hz as u64, system.chip().unwrap().cpu_hz);
        assert!(opts.real_reset_boot);
        assert_ne!(
            esp32s3_rom_boot_flash_size(&system),
            labwired_core::system::xtensa::Esp32s3Opts::default().flash_size,
            "the hosted ELF-less path must not collapse every S3 module to 4 MiB",
        );
    }
}
