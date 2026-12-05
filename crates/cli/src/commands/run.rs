// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! `labwired run` + interactive (gdb/dap) drivers across ARM / RISC-V / Xtensa.

use crate::artifacts::{write_interactive_snapshot, InteractiveSnapshotInputs};
use crate::*;

/// Export every attached parallel-panel framebuffer, if `--display-out <path>`
/// was given: a binary PPM per panel (`<path>` for the first, `<path>.<id>`
/// for any others) plus a luma ASCII map on stderr.
///
/// Evidence, not decoration: a lit-pixel count alone cannot tell "the panel
/// painted the frame" from "the panel painted noise", so the run prints
/// something a human can compare against the firmware's own thumbnail.
/// Non-fatal — a write error never changes the run's exit code.
pub(crate) fn export_display_if_requested(
    display_out: &Option<PathBuf>,
    bus: &labwired_core::bus::SystemBus,
) {
    let Some(path) = display_out else {
        return;
    };
    // ⚠️ Asked by FORMAT, not by concrete type. `observed_of::<Ili9341Parallel>()`
    // used to stand here; it answers an empty list for any other panel — the
    // same panel included, once it is a descriptor — so `--display-out` would
    // have started printing "no parallel panel is attached" for a panel that
    // was painting perfectly. Every line below comes off the artifact's `meta`
    // or its payload.
    let opts = labwired_core::inspect::InspectOpts {
        include_bytes: true,
        peripheral: None,
    };
    let panels = bus
        .display_artifacts_of_format(&[labwired_core::inspect::artifact_format::RGB565_BE], &opts);
    if panels.is_empty() {
        eprintln!("labwired-cli run: --display-out given but no parallel panel is attached");
        return;
    }
    for (n, panel) in panels.iter().enumerate() {
        let usize_of = |k: &str| {
            panel
                .meta
                .get(k)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize
        };
        let (w, h) = (usize_of("w"), usize_of("h"));
        let Some(fb) = panel.bytes.as_ref() else {
            eprintln!(
                "labwired-cli run: panel '{}' reported no pixels; nothing to export",
                panel.id
            );
            continue;
        };
        if w == 0 || h == 0 || fb.len() < w * h * 2 {
            eprintln!(
                "labwired-cli run: panel '{}' reports {w}x{h} but {} payload bytes; \
                 refusing to export a mis-sized image",
                panel.id,
                fb.len()
            );
            continue;
        }
        let ink = fb.iter().filter(|&&b| b != 0).count();
        eprintln!(
            "labwired-cli run: panel '{}' {w}x{h} display_on={} ink_bytes={ink}/{}",
            panel.id,
            panel
                .meta
                .get("display_on")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            fb.len(),
        );

        // Luma ASCII map, 64 columns wide, aspect-corrected for a terminal.
        const COLS: usize = 64;
        const ROWS: usize = 24;
        const RAMP: &[u8] = b" .:-=+*#%@";
        for r in 0..ROWS {
            let sy = r * h / ROWS;
            let mut line = String::with_capacity(COLS);
            for c in 0..COLS {
                let sx = c * w / COLS;
                let i = (sy * w + sx) * 2;
                let px = u16::from_be_bytes([fb[i], fb[i + 1]]);
                let (red, green, blue) = (
                    ((px >> 11) & 0x1F) as u32 * 255 / 31,
                    ((px >> 5) & 0x3F) as u32 * 255 / 63,
                    (px & 0x1F) as u32 * 255 / 31,
                );
                let luma = (red * 77 + green * 150 + blue * 29) >> 8;
                line.push(RAMP[(luma as usize * (RAMP.len() - 1)) / 255] as char);
            }
            eprintln!("|{line}|");
        }

        // RGB888 binary PPM.
        let out_path = if n == 0 {
            path.clone()
        } else {
            let mut p = path.clone().into_os_string();
            p.push(format!(".{}", panel.id));
            PathBuf::from(p)
        };
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for px in fb.chunks_exact(2) {
            let v = u16::from_be_bytes([px[0], px[1]]);
            ppm.push((((v >> 11) & 0x1F) as u32 * 255 / 31) as u8);
            ppm.push((((v >> 5) & 0x3F) as u32 * 255 / 63) as u8);
            ppm.push(((v & 0x1F) as u32 * 255 / 31) as u8);
        }
        match std::fs::write(&out_path, &ppm) {
            Ok(()) => eprintln!("labwired-cli run: panel image -> {out_path:?}"),
            Err(e) => eprintln!("error: cannot write --display-out {out_path:?}: {e}"),
        }
    }
}

/// Export the bus trace (logic analyzer) captured by `bus`, if
/// `--bus-trace-out <path>` was given. Dispatches by extension: `.json`
/// writes the raw event list, anything else writes VCD (GTKWave / PulseView
/// / sigrok). Non-fatal: a write error is reported on stderr but
/// does not change the run's exit code, since the simulation itself already
/// completed.
pub(crate) fn export_bus_trace_if_requested(
    bus_trace_out: &Option<PathBuf>,
    bus: &labwired_core::bus::SystemBus,
) {
    let Some(path) = bus_trace_out else {
        return;
    };
    let events = bus.bus_trace_snapshot();
    let file = match std::fs::File::create(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: cannot create bus-trace-out file {path:?}: {e}");
            return;
        }
    };
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("json"))
        .unwrap_or(false);
    let result = if is_json {
        labwired_cli::bus_vcd::write_bus_trace_json(&events, file)
    } else {
        labwired_cli::bus_vcd::write_bus_trace_vcd(&events, file)
    };
    match result {
        Ok(()) => eprintln!(
            "labwired-cli run: bus trace ({} events) -> {path:?}",
            events.len()
        ),
        Err(e) => eprintln!("error: failed to write bus-trace-out {path:?}: {e}"),
    }
}

pub(crate) fn run_firmware_riscv(
    args: RunArgs,
    _chip_yaml: String,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> ExitCode {
    use labwired_core::bus::SystemBus;

    let chip = match labwired_config::ChipDescriptor::from_file(args.chip_path()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: cannot parse chip YAML {:?}: {e}", args.chip_path());
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // Minimal system manifest: no external devices, no extra peripherals.
    // All peripherals come from the chip descriptor.
    let manifest = labwired_config::SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        schema_version: "1.0".to_string(),
        name: chip.name.clone(),
        chip: args.chip_path().to_string_lossy().into_owned(),
        cpu_hz: None,
        memory_overrides: Default::default(),
        external_devices: vec![],
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        board_io: vec![],
        debug_uart: None,
        wifi_ap: None,
        peripherals: vec![],
        walk_deleted: Some(false),
    };

    // Two-station WiFi run (env LABWIRED_WIFI_DUAL): boot two C3 instances with
    // distinct MACs onto the shared VirtualWifi medium so they associate, get
    // distinct DHCP leases, and exchange traffic over one virtual AP.
    if args.rom_boot && std::env::var("LABWIRED_WIFI_DUAL").is_ok() {
        return run_two_c3_wifi(&args, &chip, &manifest, plugins);
    }

    // Two-node BLE run (env LABWIRED_BLE_DUAL): boot two C3 instances with
    // different firmware onto the shared BLE air, so one advertises while the
    // other scans and the scanner's stack sees the advertiser's PDU.
    if args.rom_boot && std::env::var("LABWIRED_BLE_DUAL").is_ok() {
        return crate::run_two_c3_ble(&args, &chip, &manifest, plugins);
    }

    // Single-station WiFi run (env LABWIRED_WIFI_SOLO): one C3 on the shared
    // VirtualWifi medium — associates, gets a DHCP lease, and reaches the AP's
    // DHCP + HTTP servers (the LBC3.1 stats-device demo). Uses its own minimal
    // step loop like the dual path; bolting medium mode onto the standard run
    // loop below does not keep the MAC resident (auth never completes).
    if args.rom_boot && std::env::var("LABWIRED_WIFI_SOLO").is_ok() {
        return crate::run_one_c3_wifi(&args, &chip, &manifest, plugins);
    }

    let mut bus = match SystemBus::from_config_with_plugins(&chip, &manifest, plugins) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: failed to build system bus: {e:#}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    let program = match labwired_loader::load_elf(&args.firmware) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: cannot load ELF {:?}: {e}", args.firmware);
            return ExitCode::from(EXIT_RUNTIME_ERROR);
        }
    };

    let mut machine = if args.rom_boot {
        match build_c3_rom_boot_machine(bus, None) {
            Ok(m) => m,
            Err(code) => return code,
        }
    } else {
        let cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
        let mut machine = labwired_core::Machine::new(cpu, bus);
        if let Err(e) = machine.load_firmware(&program) {
            eprintln!("error: firmware load failed: {e}");
            return ExitCode::from(EXIT_RUNTIME_ERROR);
        }

        // Fast-boot skips the ROM/2nd-stage bootloader that normally sets the
        // stack pointer before jumping to the app, so SP=0 and the app's first
        // prologue store faults near 0xffffffff. Seed SP at the top of DRAM
        // (16-byte aligned, RISC-V ABI) so real IDF apps can boot.
        let sp_top = (chip.ram.base + chip.ram.size) as u32;
        machine.cpu.set_sp(sp_top & !0xF);
        machine
    };
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    machine.config.host_time_mode = args.time_mode;

    // Keep the RISC-V fast-boot path observable through the same UART capture
    // mechanism as ARM/Xtensa. This is an output transport, not a timing or
    // CPU-model shortcut: the C3 UART peripheral still produces every byte.
    let uart_sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    machine.bus.attach_uart_tx_sink(uart_sink, true);

    let break_at: Vec<u32> = args
        .break_at
        .iter()
        .filter_map(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        .collect();
    let mut break_hit = vec![false; break_at.len()];
    let limit = args.max_steps.unwrap_or(u64::MAX);
    // Recent-PC trail for boot debugging — only maintained when --break-at is in
    // use, so the normal hot loop pays nothing.
    let debug = !break_at.is_empty();
    // Executable address windows for C3 (ROM, IRAM, flash IROM XIP). A PC
    // outside all of these means a bad jump (truncated pointer, garbage return
    // address); trap it immediately so the trail still shows the jumper instead
    // of 64 instructions of slide through unmapped memory.
    let is_exec = |pc: u32| -> bool {
        (0x4000_0000..0x4006_0000).contains(&pc)      // mask ROM
            || (0x4037_0000..0x403E_0000).contains(&pc) // IRAM
            || (0x4200_0000..0x4400_0000).contains(&pc) // flash IROM (XIP)
    };
    let trail_cap = 600;
    let mut recent = std::collections::VecDeque::with_capacity(trail_cap + 1);
    // WiFi bridge (env-gated LABWIRED_WIFI_BRIDGE): inject an OPEN beacon for
    // "labwired-ap" into the real MAC's RX ring periodically after the MAC is
    // up, so the driver's scan finds the AP and proceeds to auth/assoc — the
    // first comms milestone over the real MAC. Repeated injection covers the
    // scan's channel hopping. A frame-level VirtualAp will subsume this.
    let bridge = std::env::var("LABWIRED_WIFI_BRIDGE").is_ok()
        || std::env::var("LABWIRED_WIFI_BRIDGE_RE").is_ok();
    let dhcp_trace = std::env::var("LABWIRED_DHCP_TRACE").is_ok();

    // ── Non-instrumented hot path: batch through Machine::run ────────────────
    // When nothing needs per-instruction visibility (no --break-at, no WiFi
    // bridge, no DHCP trace), run in batches through `Machine::run` so the
    // RV32IMC wasm-JIT can engage (it only compiles multi-instruction batches,
    // and its correctness gate refuses to run when observers/breakpoints/etc.
    // are present). The debug / bridge / dhcp paths below keep single-stepping
    // via `machine.step()`, which pins the batch to one instruction and so keeps
    // the JIT correctly OFF — preserving every existing break/halt-trail/inject
    // behavior. Byte-identity of the batched (JIT-on) path to the single-step
    // interpreter is proven by tests/riscv_jit_c3_oled_differential.rs.
    if !debug && !bridge && !dhcp_trace {
        return run_firmware_riscv_batched(machine, &args, limit);
    }

    // `--batched` is an assertion that the run took the batched path, and the
    // instrumentation below deliberately does not. Failing here is the point:
    // the alternative is a caller measuring the single-step interpreter while
    // believing it measured the batched orchestration.
    if args.batched {
        eprintln!(
            "error: --batched cannot be honoured together with per-instruction \
             instrumentation (--break-at / LABWIRED_WIFI_BRIDGE / \
             LABWIRED_DHCP_TRACE), which pins the CPU quantum to one instruction",
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // Find the behavioral wifi_mac model by type (the declarative chip-yaml
    // "wifi_mac" shares the name; routing uses ours via greatest-start-wins, but
    // name lookup would return the declarative one).
    let wifi_mac_idx = machine.bus.peripherals.iter().position(|p| {
        p.dev
            .as_any()
            .and_then(|a| {
                a.downcast_ref::<labwired_core::peripherals::esp32c3::wifi_mac::Esp32c3WifiMac>()
            })
            .is_some()
    });
    let mut next_beacon_at: u64 = 14_000_000;
    // 802.11 sequence counter for AP→STA frames: real APs increment it, and the
    // receiver dedups by (transmitter, seq) — without it, every frame after the
    // first (all seq 0) is dropped as a retransmission.
    let mut ap_seq: u16 = 0;
    // Stamp the next sequence number into a frame's seq-control field (bytes
    // 22..23 = seq<<4 | frag) and queue it for RX injection.
    macro_rules! stamp_seq {
        ($fr:expr) => {{
            if $fr.len() >= 24 {
                let sc = (ap_seq & 0xFFF) << 4;
                $fr[22] = sc as u8;
                $fr[23] = (sc >> 8) as u8;
                ap_seq = ap_seq.wrapping_add(1);
            }
        }};
    }
    // Beacons go on the back of the RX queue (best-effort, droppable).
    macro_rules! inject {
        ($mac:expr, $frame:expr) => {{
            let mut fr = $frame;
            stamp_seq!(fr);
            $mac.queue_rx_frame(fr);
        }};
    }
    // Unicast responses jump to the FRONT so they reach the driver inside its
    // per-state timeout window rather than queuing behind backlogged beacons.
    macro_rules! inject_priority {
        ($mac:expr, $frame:expr) => {{
            let mut fr = $frame;
            stamp_seq!(fr);
            $mac.queue_rx_priority(fr);
        }};
    }
    if bridge {
        crate::log_ts::eventln!("[bridge] on; wifi_mac_idx={wifi_mac_idx:?}");
    }

    // Set when the run ends because the simulation raised an error rather than
    // because it ran out of steps. Read once, below the loop. See the policy
    // note on `riscv_run_exit_code`.
    let mut faulted = false;

    for i in 0..limit {
        crate::log_ts::refresh_cycles(machine.total_cycles);
        // Periodic beacon so the STA's scan finds the AP (real APs beacon ~always).
        if bridge && i >= next_beacon_at {
            next_beacon_at = i + 2_000_000;
            if let Some(idx) = wifi_mac_idx {
                if let Some(any) = machine.bus.peripherals[idx].dev.as_any_mut() {
                    if let Some(mac) = any
                        .downcast_mut::<labwired_core::peripherals::esp32c3::wifi_mac::Esp32c3WifiMac>(
                        )
                    {
                        // Only beacon when the RX backlog is drained, so periodic
                        // beacons never delay a pending unicast response.
                        if mac.pending_rx_len() == 0 {
                            for ch in [1u8, 6, 11] {
                                inject!(mac, build_open_beacon("labwired-ap", ch));
                            }
                        }
                    }
                }
            }
        }
        // Event-driven virtual AP: drain everything the STA transmits and answer
        // each frame by type (probe/auth/assoc → mgmt resp, DHCP → DORA, ARP →
        // reply for the gateway). Responding to the STA's actual TX — rather than
        // blind-injecting on a timer — keeps association + DHCP deterministic and
        // lets a connected STA re-auth cleanly. Drained often so responses land
        // inside the driver's per-state timeout windows.
        if bridge && i % 20_000 == 0 {
            if let Some(idx) = wifi_mac_idx {
                if let Some(any) = machine.bus.peripherals[idx].dev.as_any_mut() {
                    if let Some(mac) = any
                        .downcast_mut::<labwired_core::peripherals::esp32c3::wifi_mac::Esp32c3WifiMac>(
                        )
                    {
                        let txs = mac.take_tx_frames();
                        for tx in txs {
                            if std::env::var("LABWIRED_BRIDGE_TRACE").is_ok() {
                                crate::log_ts::eventln!("[bridge] STA TX {} at step {i}", tx_kind(&tx));
                            }
                            for (reply, label) in ap_respond(&tx) {
                                inject_priority!(mac, reply);
                                crate::log_ts::eventln!("[bridge] {label} at step {i}");
                            }
                        }
                    }
                }
            }
        }
        let pc = machine.cpu.get_pc();
        // DHCP function-entry watch (env LABWIRED_DHCP_TRACE): logs each time the
        // CPU enters a key lwIP DHCP routine, to see whether the 500ms fine timer
        // fires (dhcp_fine_tmr/dhcp_timeout) and whether dhcp_bind is reached.
        if dhcp_trace {
            let name = match pc {
                0x42059298 => Some("dhcp_check"),
                0x420592fc => Some("dhcp_bind"),
                0x4205a186 => Some("dhcp_timeout"),
                0x4205a216 => Some("dhcp_fine_tmr"),
                0x420598c8 => Some("dhcp_handle_ack"),
                0x42059a04 => Some("dhcp_recv"),
                _ => None,
            };
            if let Some(n) = name {
                crate::log_ts::eventln!("[dhcp] {n} at step {i}");
            }
        }
        if debug {
            if recent.len() == trail_cap {
                recent.pop_front();
            }
            recent.push_back(pc);
            if i > 0 && !is_exec(pc) {
                let c = &machine.cpu;
                crate::log_ts::eventln!(
                    "[badjump] step {i}: PC entered non-exec region {pc:#010x} \
                     ra={:#010x} sp={:#010x} a0={:#010x}",
                    c.x[1],
                    c.x[2],
                    c.x[10]
                );
                let trail: Vec<String> = recent.iter().map(|p| format!("{p:#010x}")).collect();
                crate::log_ts::eventln!("[trail] {}", trail.join(" -> "));
                break;
            }
        }
        if let Some(bi) = break_at.iter().position(|&b| b == pc) {
            if !break_hit[bi] {
                break_hit[bi] = true;
                let c = &machine.cpu;
                crate::log_ts::eventln!(
                    "[break] step {i} pc={pc:#010x} ra={:#010x} sp={:#010x} a0={:#010x}",
                    c.x[1],
                    c.x[2],
                    c.x[10]
                );
            }
        }
        if debug && i > 0 && i % 20_000_000 == 0 {
            crate::log_ts::eventln!("[progress] step {i} pc={pc:#010x}");
        }
        // `advance` rather than `step`: `step` throws away the AdvanceReport,
        // and a firmware-authored verdict lives only in that report. The
        // request is the one `step` issues, so stepping is unchanged.
        match machine.advance(labwired_core::AdvanceRequest::single()) {
            Ok(report) => {
                if let labwired_core::AdvanceStop::FirmwareExit { code } = report.stop {
                    crate::log_ts::eventln!(
                        "[firmware] {} (step {i})",
                        crate::firmware_exit_message(code)
                    );
                    break;
                }
            }
            Err(e) => {
                // A fault, reported as one. This used to be a `tracing::debug!`
                // — invisible at the default log level, invisible with logging
                // off — and the run then returned EXIT_PASS regardless, so a
                // `MemoryViolation` or a `DecodeError` at instruction 12 of a
                // hundred million produced no stderr and exit 0.
                crate::log_ts::eventln!(
                    "labwired run (riscv): simulation error at pc={pc:#010x} (step {i}): {e}"
                );
                if !break_at.is_empty() {
                    let trail: Vec<String> = recent.iter().map(|p| format!("{p:#010x}")).collect();
                    crate::log_ts::eventln!("[trail] {}", trail.join(" -> "));
                }
                faulted = true;
                break;
            }
        }
    }

    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
    export_display_if_requested(&args.display_out, &machine.bus);
    riscv_run_exit_code(faulted, args.allow_sim_error)
}

/// The one place a RISC-V `labwired run` turns "did the simulation fault?" into
/// a process exit status. Both loops end here so they cannot drift apart again.
///
/// # Which errors are faults
///
/// All of them. `Machine::advance` returns `Ok` for every way a run ends
/// normally — the fuel limit, `AdvanceStop::NoProgress`, a firmware-authored
/// `FirmwareExit` — so an `Err` is never "the fixture finished". The comment
/// this replaces ("a halt is the normal end of a fixture run") had it backwards:
/// `SimulationError::Halt` is the firmware-reachable abort trap (a Cortex-M
/// `bkpt`, which is what a Rust `panic!`/`abort` lowers to), and
/// `crates/cli/tests/stop_conditions.rs::test_stop_when_assertions_pass_does_not_mask_crash`
/// exists precisely to require that a run ending that way does NOT report
/// `status: "pass"`. On RISC-V the question is moot in any case: the RV32IMC
/// core constructs only `MemoryViolation`, `DecodeError` and `NotImplemented`,
/// and nothing on its bus path constructs `Halt` or `BreakpointHit` at all.
///
/// So the policy here is the one `execute_test_loop` already applies for
/// `labwired test` — every `SimulationError` sets `RunFacts`'
/// `unrescued_runtime_error`, whose verdict is `Verdict::RuntimeError` and
/// whose exit code is `EXIT_RUNTIME_ERROR` — and the one the ARM and Xtensa
/// arms of this same file already apply for `labwired run`. Not a third one.
///
/// # What is deliberately NOT a fault here
///
/// `AdvanceStop::FirmwareExit` is the firmware stating its own result, not the
/// simulator failing. It ends the run and is reported, and the exit status
/// stays 0 — the same as the ARM loops. Translating a non-zero firmware code
/// into a non-zero process status is `labwired test`'s job
/// (`RunFacts::firmware_declared_failure` → `Verdict::AssertionFail` → exit 1);
/// adopting that one fact of the verdict machinery here, on one architecture,
/// would recreate exactly the per-architecture divergence this function exists
/// to remove.
///
/// `--allow-sim-error` restores exit 0 for a caller that owns the verdict and
/// reads it from the output rather than from `$?` — the TIER1 matrix takes the
/// protocol lines on stdout as the result. The fault is still printed.
fn riscv_run_exit_code(faulted: bool, allow_sim_error: bool) -> ExitCode {
    if faulted && !allow_sim_error {
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    ExitCode::from(EXIT_PASS)
}

/// The RISC-V (ESP32-C3) non-instrumented hot path: run in batches through
/// `Machine::run` so the RV32IMC wasm-JIT (core feature `jit`, CLI feature
/// `jit-core`) can engage on multi-instruction batches. Only reached when no
/// per-instruction instrumentation (--break-at / WiFi bridge / DHCP trace) is
/// active, so the JIT's correctness gate (no observers, no push tap, not
/// cycle-accurate) is satisfied and compiled blocks retire atomically.
///
/// The JIT is byte-identical to the single-step interpreter — proven on the
/// real C3 OLED lab by tests/riscv_jit_c3_oled_differential.rs. It is default-ON
/// here; set `LABWIRED_RISCV_JIT=0` to force the interpreter (the escape hatch).
/// Shares the single-step path's verdict: both end at
/// [`riscv_run_exit_code`], so which loop a run took cannot change whether a
/// fault is reported. The bus trace is exported either way.
fn run_firmware_riscv_batched(
    mut machine: labwired_core::Machine<labwired_core::cpu::RiscV>,
    args: &RunArgs,
    limit: u64,
) -> ExitCode {
    use labwired_core::bus::RECOMMENDED_TICK_INTERVAL;
    use labwired_core::DebugControl;

    // Escape hatch: LABWIRED_RISCV_JIT=0 forces the interpreter (default on).
    let jit_on = std::env::var("LABWIRED_RISCV_JIT").as_deref() != Ok("0");

    // The C3 is walk-deletable at rom-boot: its peripherals are scheduler-driven,
    // so batching at RECOMMENDED_TICK_INTERVAL is byte-identical to
    // interval-1 while giving the JIT a batch window wide enough to retire whole
    // basic blocks between peripheral ticks (see the differential gate). Set on
    // BOTH machine.config and machine.bus.config, exactly as the gate does.
    machine.set_peripheral_tick_interval(RECOMMENDED_TICK_INTERVAL);
    machine.config.riscv_jit_enabled = jit_on;
    machine.bus.config.riscv_jit_enabled = jit_on;

    // Chunk the run so a u64::MAX `limit` (no --max-steps) stays bounded per
    // `Machine::run` call. `Machine::run` batches internally at the tick
    // interval; we only cap the total instruction budget here.
    const CHUNK: u32 = 4_000_000;
    let mut ran: u64 = 0;
    let mut faulted = false;
    while ran < limit {
        let n = if limit == u64::MAX {
            CHUNK
        } else {
            CHUNK.min((limit - ran) as u32)
        };
        let before = machine.step_profile().cpu_instructions;
        let result = machine.run(Some(n));
        crate::log_ts::refresh_cycles(machine.total_cycles);
        match result {
            // The firmware stated its own result. `DebugControl::run` is the
            // only reader of that stop, and this loop used to drop it on the
            // floor and keep issuing chunks — the single-step loop above breaks
            // on it, so the two disagreed. Unreachable today (no RISC-V chip
            // descriptor declares a `simctl` device, and this path synthesises
            // its own manifest), which is why it is wired up rather than left
            // to be discovered by the first board that does declare one.
            Ok(labwired_core::StopReason::FirmwareExit(code)) => {
                crate::log_ts::eventln!("[firmware] {}", crate::firmware_exit_message(code));
                break;
            }
            Ok(_) => {}
            Err(e) => {
                // Was `tracing::debug!("… halt: {e}")` under a comment claiming
                // a halt is the normal end of a fixture run. It is not: a
                // normal end arrives as `Ok`. See `riscv_run_exit_code`.
                crate::log_ts::eventln!(
                    "labwired run (riscv, batched): simulation error at pc={:#010x}: {e}",
                    machine.cpu.get_pc(),
                );
                faulted = true;
                break;
            }
        }
        let delta = machine.step_profile().cpu_instructions - before;
        ran += delta;
        // No forward progress (idle with no fast-forward budget): stop rather
        // than spin re-issuing empty batches up to `limit`.
        if delta == 0 {
            break;
        }
    }

    // Opt-in non-vacuity / diagnostic: prove the JIT actually compiled and ran
    // hot blocks on this run (LABWIRED_JIT_STATS=1). Only meaningful in a
    // `jit-core` build; the accessor does not exist otherwise.
    #[cfg(feature = "jit-core")]
    if std::env::var("LABWIRED_JIT_STATS").is_ok() {
        match machine.cpu.jit_stats() {
            Some(s) => crate::log_ts::eventln!(
                "[jit-stats] compiled={} block_runs={} block_instrs={} interpreted={}",
                s.compiled,
                s.block_runs,
                s.block_instrs,
                s.interpreted
            ),
            None => crate::log_ts::eventln!(
                "[jit-stats] JIT engine never created (interpreter-only run)"
            ),
        }
    }

    // Same proof-of-path line the ARM batched loop prints, and for the same
    // reason: `--batched` on RISC-V is an assertion about which loop ran, so it
    // has to leave evidence. Only under the flag, so no default run's stderr
    // changes.
    if args.batched {
        // No `jit=` suffix here: the RISC-V path prints `[jit-stats]` above and
        // decides JIT eligibility per chip, not from an env var.
        print_batched_summary(
            machine.step_profile(),
            machine.config.peripheral_tick_interval,
            "",
        );
    }

    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
    export_display_if_requested(&args.display_out, &machine.bus);
    riscv_run_exit_code(faulted, args.allow_sim_error)
}

/// Fast-boot an ESP32-classic (LX6) ELF and run the step loop.
///
/// Mirrors the pattern in `crates/core/tests/e2e_esp32_epaper.rs`:
/// `configure_xtensa_esp32` + ELF load + set_pc(entry) + set_sp + step loop.
/// UART0 (0x3FF4_0000, STM32F1 layout, echo_stdout=true) carries the TIER1
/// protocol lines to the tier1 harness via stdout.
pub(crate) fn run_firmware_esp32(
    args: &RunArgs,
    part_packs: &labwired_core::plugin::PartPackRegistry,
) -> ExitCode {
    use labwired_core::bus::SystemBus;
    use labwired_core::system::xtensa::configure_xtensa_esp32;
    use labwired_core::SimulationError;

    // Read the firmware ELF.
    let elf_bytes = match std::fs::read(&args.firmware) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "error: cannot read firmware ELF at {:?}: {e}",
                args.firmware
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    let image = match labwired_loader::load_elf_bytes(&elf_bytes) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("error: failed to parse ELF: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    let mut bus = SystemBus::new();
    if let Ok(chip_desc) = labwired_config::ChipDescriptor::from_file(args.chip_path()) {
        if chip_desc.cpu_hz > 0 {
            bus.cpu_hz = chip_desc.cpu_hz;
        }
    }
    let mut cpu = configure_xtensa_esp32(&mut bus);

    // Manifest-declared board devices (`--system`), attached through the same
    // resolver as the ESP32-S3 path. Without this the LX6 path dropped the
    // manifest silently and `--display-out` found no panel.
    if let Some(sys_path) = &args.system {
        let mut manifest = match labwired_config::SystemManifest::from_file(sys_path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("error: cannot read system manifest {sys_path:?}: {e}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
        if let Err(e) = part_packs.add_to_system_manifest(&mut manifest) {
            eprintln!("error: invalid plugin part packs: {e:#}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        if let Err(e) =
            labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, &manifest)
        {
            eprintln!("error: cannot attach external devices from {sys_path:?}: {e:#}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        eprintln!(
            "labwired-cli run: attached {} external device(s) from {:?}",
            manifest.external_devices.len(),
            sys_path
        );
    }

    // Load ELF segments into bus memory (IRAM/DRAM/flash windows).
    for segment in &image.segments {
        for (i, &byte) in segment.data.iter().enumerate() {
            let addr = segment.start_addr + i as u64;
            let _ = bus.write_u8(addr, byte);
        }
    }

    // Set PC to ELF entry and seed SP at top of SRAM1 (post-BROM default on
    // real silicon; see e2e_external_arduino_esp32_in_sim for the rationale).
    // CHEAT(SKIP): bypasses the boot ROM and hand-seeds PC/SP — real: the boot
    // ROM executes and leaves PC/SP where it puts them. See FIDELITY.md §C.
    cpu.set_pc(image.entry_point as u32);
    cpu.set_sp(0x3FFE_0000);
    // Post-bootloader PS state: WOE=1 (windowed ABI), INTLEVEL=0, EXCM=0.
    cpu.ps = labwired_core::cpu::xtensa_regs::Ps::from_raw(1 << 18);

    let limit = args.max_steps.unwrap_or(u64::MAX);
    let mut steps = 0u64;

    // Drive the authoritative `Machine` lifecycle, not a hand-rolled
    // `cpu.step` + `bus.tick_peripherals_*` pair. See the note on
    // `run_firmware`'s loop: the hand-rolled shape never published the bus
    // cycle clock, which freezes every `uses_scheduler()` peripheral under
    // `--features event-scheduler`.
    let mut machine = labwired_core::Machine::new(cpu, bus);
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    machine.config.host_time_mode = args.time_mode;

    if args.batched {
        return run_firmware_xtensa_batched(machine, args, limit, "esp32");
    }

    while steps < limit {
        crate::log_ts::refresh_cycles(machine.total_cycles);
        match machine.step() {
            Ok(()) => {}
            Err(SimulationError::BreakpointHit(_)) => break,
            Err(SimulationError::ExceptionRaised { cause, pc }) => {
                crate::log_ts::eventln!(
                    "labwired-cli run (esp32): ExceptionRaised cause={cause} at 0x{pc:08x}"
                );
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
            Err(e) => {
                crate::log_ts::eventln!(
                    "labwired-cli run (esp32): simulator error at pc=0x{:08x}: {e}",
                    machine.cpu.get_pc(),
                );
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        }
        steps += 1;
    }
    crate::log_ts::refresh_cycles(machine.total_cycles);
    crate::log_ts::eventln!(
        "labwired-cli run (esp32): reached --max-steps {limit}; pc=0x{:08x}",
        machine.cpu.get_pc(),
    );
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
    export_display_if_requested(&args.display_out, &machine.bus);
    ExitCode::from(EXIT_PASS)
}

/// Classic ESP32's non-instrumented hot path. The CPU still uses the reference
/// interpreter for unsupported/JIT-cold code, but multiple instructions retire
/// inside one `Machine` boundary and peripherals tick at their declared safe
/// interval. This is the same batching contract used by the browser-facing ARM
/// and RISC-V paths.
fn run_firmware_xtensa_batched(
    mut machine: labwired_core::Machine<labwired_core::cpu::XtensaLx7>,
    args: &RunArgs,
    limit: u64,
    chip: &str,
) -> ExitCode {
    use labwired_core::{AdvanceRequest, AdvanceStop};

    let interval = machine.bus.max_safe_tick_interval();
    machine.set_peripheral_tick_interval(interval);

    const CHUNK: u64 = 4_000_000;
    let mut ran = 0u64;
    while ran < limit {
        let fuel = CHUNK.min(limit - ran);
        let before = machine.step_profile().cpu_instructions;
        let result = machine.advance(AdvanceRequest::run(Some(fuel)));
        crate::log_ts::refresh_cycles(machine.total_cycles);
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                crate::log_ts::eventln!(
                    "labwired run ({chip}, batched): simulator error at pc=0x{:08x}: {e}",
                    machine.cpu.get_pc(),
                );
                export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
                export_display_if_requested(&args.display_out, &machine.bus);
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        };
        let delta = machine.step_profile().cpu_instructions - before;
        ran += delta;
        match report.stop {
            AdvanceStop::NoProgress => break,
            AdvanceStop::FirmwareExit { code } => {
                crate::log_ts::eventln!("[firmware] {}", crate::firmware_exit_message(code));
                break;
            }
            _ if delta == 0 => break,
            _ => {}
        }
    }

    print_batched_summary(machine.step_profile(), interval, "");
    crate::log_ts::eventln!(
        "labwired-cli run ({chip}, batched): reached --max-steps {limit}; pc=0x{:08x}",
        machine.cpu.get_pc(),
    );
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    export_display_if_requested(&args.display_out, &machine.bus);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_firmware(
    args: RunArgs,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
    part_packs: &labwired_core::plugin::PartPackRegistry,
    json: bool,
) -> ExitCode {
    use labwired_core::boot::esp32s3::{fast_boot, BootOpts};
    use labwired_core::bus::SystemBus;
    use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3BootMode, Esp32s3Opts};
    use labwired_core::SimulationError;

    // The system-aware driver is selected by omitting --chip (clap then
    // guarantees --system). With --chip present, `--system` keeps its
    // attach-the-manifest meaning for the chip paths (ESP32-S3).
    if args.chip.is_none() {
        return super::run_system::run_firmware_with_system(&args, plugins, part_packs, json);
    }

    if !args.stimulus.is_empty() {
        crate::emit_error(
            json,
            "ConfigError",
            "--stimulus needs the system-aware driver: pass --system <manifest> and omit --chip"
                .to_string(),
            None,
            crate::EXIT_CONFIG_ERROR,
        );
        return ExitCode::from(crate::EXIT_CONFIG_ERROR);
    }

    let chip_path = args.chip_path().to_path_buf();

    // Read the chip YAML to validate the chip family.
    let chip_yaml = match std::fs::read_to_string(&chip_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read chip YAML at {:?}: {e}", chip_path);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // ARM fast-boot path: parse the chip YAML, build the bus, run the firmware
    // through a Cortex-M machine, and stream UART bytes to stdout so the
    // TIER1 protocol lines are visible to the caller.
    if chip_yaml.contains("arch: \"arm\"") || chip_yaml.contains("arch: arm") {
        return run_firmware_arm(&args, &chip_yaml, plugins);
    }

    if chip_yaml.contains("arch: \"avr\"") || chip_yaml.contains("arch: avr") {
        return run_firmware_avr(&args, &chip_yaml, plugins);
    }

    if chip_yaml.contains("arch: \"pic24\"") || chip_yaml.contains("arch: pic24") {
        return run_firmware_pic24(&args, &chip_yaml, plugins);
    }

    // RISC-V fast-boot path: load peripherals from the chip YAML and run the
    // RV32I core. This is the path used by Tier-1 fixtures for RISC-V chips
    // (e.g. ESP32-C3) which cannot go through the Xtensa boot sequence.
    if chip_yaml.contains("arch: \"riscv\"") || chip_yaml.contains("arch: riscv") {
        return run_firmware_riscv(args, chip_yaml, plugins);
    }

    // Everything below here is Xtensa. The step loop runs through
    // `Machine::step` (== `advance(AdvanceRequest::single())`), so a batched
    // path is available via `advance(AdvanceRequest::run(..))` at a wider
    // tick interval — see docs/performance/2026-09-18-xtensa-batched.md.
    // `--batched` needs per-`advance`-call granularity; refuse it alongside
    // the debug affordances that need per-instruction granularity instead
    // (first-hit breakpoints/watch-mem dumps, `--stop-on` transcript
    // scanning), the same shape as the RISC-V `--stimulus` refusal above.
    if args.batched && (!args.break_at.is_empty() || !args.watch_mem.is_empty()) {
        eprintln!(
            "error: --batched cannot be combined with --break-at/--watch-mem: those need \
             per-instruction granularity the batched path does not provide"
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }
    if args.batched && args.stop_on.is_some() {
        eprintln!(
            "error: --batched cannot be combined with --stop-on: transcript scanning needs \
             per-instruction granularity the batched path does not provide"
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // Classic ESP32 (Xtensa LX6) fast-boot path. It now HAS a batched
    // orchestration — `run_firmware_esp32` hands off to
    // `run_firmware_xtensa_batched`, which drives `Machine::advance` at the
    // bus's declared safe tick interval, the same contract the ARM and RISC-V
    // paths use. The refusal that stood here was correct while that did not
    // exist: `--batched` is an ASSERTION about which loop ran, so accepting
    // the flag and quietly single-stepping would record a number for a path
    // that never executed. It is lifted only because the path is real, and
    // only for this chip.
    if chip_yaml.contains("xtensa-lx6") {
        return run_firmware_esp32(&args, part_packs);
    }

    if !chip_yaml.contains("xtensa-lx7") {
        eprintln!(
            "error: chip {:?} does not look like an Xtensa LX7 chip; \
             only ESP32-S3 is supported by `labwired run`",
            args.chip_path(),
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // Read the firmware ELF.
    let elf_bytes = match std::fs::read(&args.firmware) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "error: cannot read firmware ELF at {:?}: {e}",
                args.firmware
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // Parse `--system` before configuring the bus so a manifest-level `cpu_hz:`
    // override propagates into both `Esp32s3Opts` (SYSTIMER) and `bus.cpu_hz`.
    let parsed_system: Option<(&std::path::PathBuf, labwired_config::SystemManifest)> =
        if let Some(sys_path) = &args.system {
            let mut manifest = match labwired_config::SystemManifest::from_file(sys_path) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("error: cannot read system manifest {sys_path:?}: {e}");
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            };
            if let Err(e) = part_packs.add_to_system_manifest(&mut manifest) {
                eprintln!("error: invalid plugin part packs: {e:#}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
            Some((sys_path, manifest))
        } else {
            None
        };

    // Wire the bus + CPU.
    let mut bus = SystemBus::new();
    // One read of the descriptor for every property this path takes from it.
    let chip_desc = labwired_config::ChipDescriptor::from_file(args.chip_path()).ok();
    // `--rom-boot` runs the real ROM from reset, which programs the flash MMU;
    // select the MMU XIP model for it. Fast-boot uses identity per-window XIP.
    let base_opts = match (chip_desc.as_ref(), parsed_system.as_ref()) {
        (Some(chip), Some((_, manifest))) => match Esp32s3Opts::try_for_system(chip, manifest) {
            Ok(opts) => opts,
            Err(e) => {
                eprintln!("error: invalid ESP32-S3 clock configuration: {e:#}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        },
        (Some(chip), None) => match Esp32s3Opts::try_for_chip(chip) {
            Ok(opts) => opts,
            Err(e) => {
                eprintln!("error: invalid ESP32-S3 chip clock configuration: {e:#}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        },
        (None, Some((_, manifest))) => match manifest.cpu_hz {
            Some(hz) => match labwired_core::system::xtensa::validate_esp32s3_cpu_hz(hz) {
                Ok(cpu_clock_hz) => Esp32s3Opts {
                    cpu_clock_hz,
                    ..Esp32s3Opts::default()
                },
                Err(e) => {
                    eprintln!("error: invalid ESP32-S3 manifest clock configuration: {e:#}");
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            },
            None => Esp32s3Opts::default(),
        },
        (None, None) => Esp32s3Opts::default(),
    };
    let opts = Esp32s3Opts {
        real_reset_boot: args.rom_boot,
        // Size the flash backing from the chip descriptor, not the 4 MiB
        // default: an N16R8 image puts data partitions well past 4 MiB (a WAD
        // at 0x410000, say), and a short backing truncates them to 0xFF with no
        // error — the partition table still reads fine, so it looks like a
        // corrupt asset rather than a too-small model.
        flash_size: chip_desc
            .as_ref()
            .map(|c| c.flash.size as u32)
            .unwrap_or(base_opts.flash_size),
        // Same rule for the core clock: `manifest.cpu_hz` → `chip.cpu_hz` is
        // the one home, clocking both SYSTIMER and `bus.cpu_hz`.
        ..base_opts
    };
    let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
    if let Some(chip) = chip_desc.as_ref() {
        bus.attach_chip_io_levels(chip);
    }
    let boot_mode = wiring.boot_mode; // Copy before cpu is moved out of wiring

    // Install default tracing GPIO observer.
    wiring.add_gpio_observer(
        &mut bus,
        std::sync::Arc::new(crate::gpio_observer::TracingGpioObserver::new()),
    );

    // Optional JSON-line GPIO trace.
    if let Some(path) = &args.gpio_trace {
        match crate::gpio_observer::JsonGpioObserver::with_format(path, args.gpio_trace_format) {
            Ok(obs) => {
                wiring.add_gpio_observer(&mut bus, std::sync::Arc::new(obs));
                eprintln!("labwired-cli run: gpio trace -> {:?}", path);
            }
            Err(e) => {
                eprintln!("error: cannot open gpio-trace file {:?}: {e}", path);
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        }
    }

    // Manifest-declared board devices (`--system`). `configure_xtensa_esp32s3`
    // builds the peripheral bank in Rust and never runs `from_config`'s
    // peripheral loop, so the external devices are attached here through the
    // same canonical resolver every other family uses.
    if let Some((sys_path, manifest)) = parsed_system.as_ref() {
        if let Err(e) =
            labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, manifest)
        {
            eprintln!("error: cannot attach external devices from {sys_path:?}: {e:#}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        eprintln!(
            "labwired-cli run: attached {} external device(s) from {:?}",
            manifest.external_devices.len(),
            sys_path
        );
    }

    // `--stop-on`: mirror the USB-Serial-JTAG console into a buffer the run
    // loop can search. `echo_stdout` stays true so the transcript still
    // streams to stdout exactly as without the flag.
    let stop_sink: Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>> =
        args.stop_on.as_ref().and_then(|_| {
            use labwired_core::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag;
            let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            for p in &mut bus.peripherals {
                if p.name != labwired_core::console::USB_SERIAL_JTAG {
                    continue;
                }
                if let Some(j) = p
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<UsbSerialJtag>())
                {
                    j.set_sink(Some(sink.clone()), true);
                    return Some(sink);
                }
            }
            eprintln!("error: --stop-on needs the USB-Serial-JTAG console; none found");
            None
        });
    let mut stop_scanned: usize = 0;
    // A run ended by `--stop-on` did not exhaust its budget; the epilogue
    // below must not tell the user it did.
    let mut stopped_by_pattern = false;

    let mut cpu = wiring.cpu;

    // Dual-core (SMP): the APP_CPU (core 1), on BOTH boot paths — the same
    // shape `system::node::build_esp32s3_node` builds, so the single-chip
    // runner and the world runner share ONE bring-up mechanism.
    //
    //   * rom-boot: core 1 is created halted at the ROM reset vector and
    //     released when the PRO_CPU clears CORE_1_RESETING (the real hardware
    //     edge, surfaced by the SYSTEM_CORE_1_CONTROL peripheral as
    //     APPCPU_RESET_RELEASED). It then boots the real ROM like silicon.
    //   * fast-boot: there is no ROM to run, so core 1 is released by
    //     `Machine`'s boundary when the `ets_set_appcpu_boot_addr` ROM thunk
    //     hands over `call_start_cpu1` (APPCPU_BOOT_ADDR).
    //
    // Neither reads a firmware symbol. This replaces the handshake pre-paint
    // the fast-boot path used to do (writing 1 into `s_cpu_inited`,
    // `s_other_cpu_startup_done`, … resolved from the ELF) — a thunk that
    // faked the *result* of a core-1 boot that never happened.
    let mut cpu1 = Some(labwired_core::cpu::xtensa_lx7::XtensaLx7::new_app_cpu());
    let mut appcpu_started = false;

    if args.rom_boot {
        // ── Faithful boot: run the real ROM from the reset vector ──────────
        // The CPU resets to 0x40000400 (BROM reset vector). With the real ROM
        // (auto-provisioned, or pinned via LABWIRED_ESP32S3_ROM) and the flash image behind the SPI-flash
        // controller (LABWIRED_ESP32S3_FLASH), the chip's own boot ROM loads
        // the 2nd-stage bootloader + app and jumps to it — same path as
        // silicon. No fast_boot, no ELF pre-load, no handshake pre-paint.
        let _ = &elf_bytes; // ELF used only for symbol/diagnostic context
                            // --rom-boot runs the genuine boot ROM. The ROM is auto-provisioned from
                            // the installed toolchain by configure_xtensa_esp32s3 (or pinned via
                            // LABWIRED_ESP32S3_ROM/_DROM); we only need the flash image here. If no
                            // real ROM was resolved we are in harness mode, where --rom-boot is
                            // meaningless — fail clearly.
        if boot_mode != Esp32s3BootMode::Faithful {
            eprintln!(
                "error: --rom-boot needs the real ESP32-S3 boot ROM, but none was found. \
                 Install the ESP toolchain (PlatformIO/ESP-IDF) or set LABWIRED_ESP32S3_ROM_ELF \
                 (or pin LABWIRED_ESP32S3_ROM/_DROM)."
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        if std::env::var("LABWIRED_ESP32S3_FLASH").is_err() {
            eprintln!(
                "error: --rom-boot needs LABWIRED_ESP32S3_FLASH set (the firmware flash image)"
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        eprintln!(
            "labwired-cli run: ROM-boot from reset vector 0x{:08x} (real ROM + flash controller)",
            cpu.get_pc(),
        );
        // Faithful windowed-register machinery: rom-boot runs the real ROM +
        // firmware, which install the OF/UF window vectors and build a proper
        // stack save chain — so use the real per-access overflow / RETW
        // underflow path (no sim shadow stack).
        cpu.faithful_windows = true;
        if let Some(c1) = cpu1.as_mut() {
            c1.faithful_windows = true;
            eprintln!(
                "labwired-cli run: APP_CPU created (halted at reset vector 0x{:08x})",
                c1.get_pc(),
            );
        }
    } else {
        // Fast-boot.
        let boot = match fast_boot(
            &elf_bytes,
            &mut bus,
            &mut cpu,
            &BootOpts {
                stack_top_fallback: 0x3FCD_FFF0,
                icache_backing: Some(wiring.icache_backing),
                dcache_backing: Some(wiring.dcache_backing),
                factory_flash_base: None,
            },
        ) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("error: fast_boot failed: {e}");
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        };
        eprintln!(
            "labwired-cli run: entry=0x{:08x} stack=0x{:08x} segments={}",
            boot.entry, boot.stack, boot.segments_loaded,
        );
        // NOTE: no ESP-IDF dual-core handshake pre-paint here. The single-chip
        // runner used to resolve `s_cpu_inited` / `s_cpu_up` / `s_system_inited`
        // / `s_resume_cores` / `s_other_cpu_startup_done` out of the ELF and
        // write 1 into each, because it ran ONE cpu and core 1 could never mark
        // them itself. Core 1 is real on both paths now (see the `cpu1`
        // construction above), so those flags are set by the firmware running on
        // core 1 — including `s_other_cpu_startup_done`, which core 1's FreeRTOS
        // idle hook writes only after its systimer tick wakes it out of WAITI.
    }

    // Run the step loop through the authoritative `Machine` lifecycle.
    //
    // This loop used to be a hand-rolled `cpu.step()` + `cpu1.step()` +
    // `bus.tick_peripherals_with_costs()` triple. That reproduces only the
    // legacy-walk half of the lifecycle and silently drops the other half:
    // it never publishes the bus cycle clock (`SystemBus::set_current_cycle`)
    // and it has no event scheduler at all, because the scheduler heap lives
    // on `Machine`. Under `--features event-scheduler` the per-cycle walk
    // SKIPS every `uses_scheduler()` peripheral (`bus/tick.rs`, the
    // `p.dev.uses_scheduler()` early-return in the walk), so those two
    // mechanisms are the ONLY things that advance them — leaving TIMG frozen
    // at cycle 0 and the UART TX FIFO undrained, which spins the S3 boot ROM
    // forever inside `uart_tx_one_char_uart`. `Machine::step`'s own doc says
    // frontends "must not reproduce the lifecycle with direct `Cpu::step`
    // calls"; this is why.
    //
    // `Machine::step` is `advance(AdvanceRequest::single())`: one primary
    // quantum, then the secondary, then one peripheral boundary — the same
    // order and the same cadence the hand-rolled loop had.
    let limit = args.max_steps.unwrap_or(u64::MAX);
    let mut machine = match cpu1 {
        Some(c1) => labwired_core::Machine::new(cpu, bus).with_secondary_cpu(c1),
        None => labwired_core::Machine::new(cpu, bus),
    };
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    machine.config.host_time_mode = args.time_mode;
    let mut steps = 0u64;
    // Ring buffer of recent PCs for post-mortem on exceptions.
    const RING_LEN: usize = 1024;
    let mut pc_ring: [u32; RING_LEN] = [0; RING_LEN];
    let mut ring_head: usize = 0;
    let smp_trace = std::env::var("LABWIRED_SMP_TRACE").is_ok();
    let dense_from: u64 = std::env::var("LABWIRED_DENSE_FROM")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(u64::MAX);
    let dense_len: u64 = std::env::var("LABWIRED_DENSE_LEN")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(800);
    // First-hit watchpoints for the SMP startup → first-task-dispatch path
    // (addresses from firmware.elf for this Unity demo). Each tracks whether
    // it's been reported on core 0 / core 1 yet.
    let mut watch: [(u32, &str, [bool; 2]); 11] = [
        (0x4037ec3c, "xPortStartScheduler", [false; 2]),
        (0x4037f064, "_frxt_dispatch", [false; 2]),
        (0x4037f067, "dispatch:post-switchctx", [false; 2]),
        (0x4037f08f, "dispatch:retw-into-task", [false; 2]),
        (0x4037fd64, "vTaskSwitchContext", [false; 2]),
        (0x4037f960, "prvIdleTask", [false; 2]),
        (0x4202240c, "esp_startup_start_app", [false; 2]),
        (0x4202239c, "main_task", [false; 2]),
        (0x420047c0, "app_main", [false; 2]),
        (0x42002040, "setup()", [false; 2]),
        (0x42001f90, "UnityBegin", [false; 2]),
    ];
    // Debug breakpoints / memory watches (parse hex; ignore unparseable).
    let parse_hex = |s: &str| -> Option<u32> {
        u32::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
    };
    let break_at: Vec<u32> = args.break_at.iter().filter_map(|s| parse_hex(s)).collect();
    let watch_mem: Vec<u32> = args.watch_mem.iter().filter_map(|s| parse_hex(s)).collect();
    let mut break_hit = vec![false; break_at.len()]; // PRO_CPU first-hit flags
    let mut break_hit1 = vec![false; break_at.len()]; // APP_CPU first-hit flags
                                                      // On the first time a core's PC reaches a --break-at address, dump its
                                                      // a0..a15 + window state and the --watch-mem words. Covers both cores so an
                                                      // APP_CPU fault is observable too.
    macro_rules! check_break {
        ($c:expr, $pc:expr, $hits:expr) => {
            if let Some(bi) = break_at.iter().position(|&b| b == $pc) {
                if !$hits[bi] {
                    $hits[bi] = true;
                    crate::log_ts::eventln!(
                        "labwired-cli run: BREAK-AT 0x{:08x} (step {steps}, core {})",
                        $pc,
                        if $c.app_cpu { 1 } else { 0 }
                    );
                    for r in 0..16u8 {
                        eprintln!("    a{:<2} = 0x{:08x}", r, $c.regs.read_logical(r));
                    }
                    eprintln!(
                        "    PS=0x{:08x} WB={} WS=0x{:04x}",
                        $c.ps.as_raw(),
                        $c.regs.windowbase(),
                        $c.regs.windowstart()
                    );
                    for &m in &watch_mem {
                        match machine.bus.read_u32(m as u64) {
                            Ok(v) => eprintln!("    mem[0x{m:08x}] = 0x{v:08x}"),
                            Err(e) => eprintln!("    mem[0x{m:08x}] = <unmapped: {e}>"),
                        }
                    }
                }
            }
        };
    }
    if !break_at.is_empty() {
        eprintln!(
            "labwired-cli run: breakpoints {:?} watch-mem {:?}",
            break_at
                .iter()
                .map(|a| format!("0x{a:08x}"))
                .collect::<Vec<_>>(),
            watch_mem
                .iter()
                .map(|a| format!("0x{a:08x}"))
                .collect::<Vec<_>>(),
        );
    }

    // Read once: this used to be a `std::env::var` call on EVERY guest
    // instruction. `sample` on the S3 Doom run put `__findenv_locked` at 25%
    // of the whole process — above the Xtensa interpreter itself.
    let ccdbg = std::env::var("LABWIRED_CCDBG").is_ok();
    let mut faulted = false;
    if args.batched {
        // Batched path: no per-instruction breakpoint/watch/stop-on/smp-trace
        // instrumentation is available here (refused above when requested).
        faulted = run_xtensa_batched_loop(&mut machine, limit);
    } else {
        while steps < limit {
            crate::log_ts::refresh_cycles(machine.total_cycles);
            let pc_before = machine.cpu.get_pc();
            pc_ring[ring_head] = pc_before;
            ring_head = (ring_head + 1) % RING_LEN;

            // Debug breakpoint (PRO_CPU): dump on first hit.
            check_break!(machine.cpu, pc_before, break_hit);

            // Debug breakpoint (APP_CPU): dump on first hit, before the machine
            // steps it. `Machine::step` drives both cores inside one call, so the
            // APP_CPU's pre-step PC has to be sampled here.
            if let Some(pc1) = machine.cpu_secondary.as_ref().map(|c| c.get_pc()) {
                check_break!(machine.cpu_secondary.as_ref().unwrap(), pc1, break_hit1);
            }

            // Capture the APP_CPU entry when PRO_CPU programs it. The ROM also
            // points the APP_CPU at early DRAM stubs during its own bring-up; only
            // a real code entry (app IRAM/XIP, >= 0x4037_0000 — excludes ROM and
            // DRAM) is the application's `call_start_cpu1`.
            // Release the APP_CPU on the real hardware edge: the PRO_CPU clearing
            // CORE_1_RESETING (signalled by the SYSTEM_CORE_1_CONTROL peripheral).
            // The APP_CPU then boots the real ROM from its reset vector — exactly
            // like silicon, no firmware-symbol hooks.
            if !appcpu_started
                && labwired_core::peripherals::esp_xtensa_common::rom_thunks::APPCPU_RESET_RELEASED
                    .with(|s| s.take())
            {
                appcpu_started = true;
                if let Some(c1) = machine.cpu_secondary.as_mut() {
                    c1.halted = false;
                }
                crate::log_ts::eventln!(
                "labwired-cli run: APP_CPU released from reset → booting real ROM (step {steps})"
            );
            }

            match machine.step() {
                Ok(()) => {}
                Err(SimulationError::BreakpointHit(pc)) => {
                    crate::log_ts::eventln!("labwired-cli run: BREAK at 0x{pc:08x}");
                    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
                    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
                    export_display_if_requested(&args.display_out, &machine.bus);
                    return ExitCode::from(EXIT_PASS);
                }
                Err(SimulationError::ExceptionRaised { cause, pc }) => {
                    crate::log_ts::eventln!(
                        "labwired-cli run: ExceptionRaised cause={cause} at 0x{pc:08x}"
                    );
                    eprintln!(
                        "labwired-cli run: PS=0x{:08x} (excm={} intlevel={}) WB={} WS=0x{:04x}",
                        machine.cpu.ps.as_raw(),
                        machine.cpu.ps.excm(),
                        machine.cpu.ps.intlevel(),
                        machine.cpu.regs.windowbase(),
                        machine.cpu.regs.windowstart(),
                    );
                    crate::log_ts::eventln!("labwired-cli run: recent PCs (oldest first):");
                    for i in 0..RING_LEN {
                        let idx = (ring_head + i) % RING_LEN;
                        if pc_ring[idx] != 0 {
                            eprintln!("  [{:2}] 0x{:08x}", i, pc_ring[idx]);
                        }
                    }
                    return ExitCode::from(EXIT_RUNTIME_ERROR);
                }
                Err(e) => {
                    crate::log_ts::eventln!(
                        "labwired-cli run: simulator error at pc=0x{:08x}: {e}",
                        machine.cpu.get_pc(),
                    );
                    crate::log_ts::eventln!("labwired-cli run: a0..a15 at fault:");
                    for r in 0..16u8 {
                        eprintln!("  a{:<2} = 0x{:08x}", r, machine.cpu.regs.read_logical(r));
                    }
                    eprintln!(
                        "  WB=0x{:x} WS=0x{:04x}",
                        machine.cpu.regs.windowbase(),
                        machine.cpu.regs.windowstart(),
                    );
                    crate::log_ts::eventln!("labwired-cli run: recent PCs (oldest first):");
                    for i in 0..RING_LEN {
                        let idx = (ring_head + i) % RING_LEN;
                        if pc_ring[idx] != 0 {
                            eprintln!("  [{:2}] 0x{:08x}", i, pc_ring[idx]);
                        }
                    }
                    return ExitCode::from(EXIT_RUNTIME_ERROR);
                }
            }
            // panic_abort(details) reason printer (gated): the ESP-IDF panic path
            // stores the assert/abort string ptr in a2 just before the trap. Helps
            // pinpoint firmware-level aborts during bring-up.
            if ccdbg {
                // Collect the string pointers first: reading them back needs
                // `&mut machine.bus`, so the core borrows have to be released.
                let panic_args: Vec<u32> = [Some(&machine.cpu), machine.cpu_secondary.as_ref()]
                    .into_iter()
                    .flatten()
                    .filter(|c| c.get_pc() == 0x4037_e0a3)
                    .map(|c| c.regs.read_logical(2))
                    .collect();
                for p in panic_args {
                    let mut s = String::new();
                    for i in 0..160u32 {
                        match machine.bus.read_u8(p as u64 + i as u64) {
                            Ok(0) | Err(_) => break,
                            Ok(b) => s.push(b as char),
                        }
                    }
                    crate::log_ts::eventln!("CCDBG: panic \"{s}\" step={steps}");
                }
            }
            steps += 1;

            // `--stop-on <text>`: end the run as soon as the firmware's console
            // says so. Makes end-of-run artifacts (`--display-out`) frame-exact —
            // "stop right after the firmware printed its own frame thumbnail" is
            // reproducible, a hand-tuned `--max-steps` is not. Scanned in slices
            // from a cursor so a long run does not re-read the whole transcript.
            if let (Some(sink), Some(pat)) = (&stop_sink, &args.stop_on) {
                if steps.is_multiple_of(100_000) {
                    let buf = sink.lock().unwrap();
                    if buf.len() > stop_scanned {
                        let from = stop_scanned.saturating_sub(pat.len());
                        if String::from_utf8_lossy(&buf[from..]).contains(pat.as_str()) {
                            drop(buf);
                            crate::log_ts::eventln!(
                                "labwired-cli run: --stop-on {pat:?} matched at step {steps}"
                            );
                            stopped_by_pattern = true;
                            break;
                        }
                        stop_scanned = buf.len();
                    }
                }
            }

            // SMP bring-up tracer (gated). Prints both cores' PCs periodically and
            // flags the first time each core enters app XIP code (>= 0x4200_0000,
            // where setup()/loop()/Unity live) — the signal that the FreeRTOS SMP
            // scheduler finally dispatched the pinned loopTask.
            if smp_trace {
                let app_pc = machine
                    .cpu_secondary
                    .as_ref()
                    .map(|c| c.get_pc())
                    .unwrap_or(0);
                for (core, pc) in [(0usize, machine.cpu.get_pc()), (1usize, app_pc)] {
                    for w in watch.iter_mut() {
                        if w.0 == pc && !w.2[core] {
                            w.2[core] = true;
                            crate::log_ts::eventln!(
                                "SMP: core {core} reached {} (0x{pc:08x}) step {steps}",
                                w.1
                            );
                        }
                    }
                }
                if steps.is_multiple_of(10_000_000) {
                    crate::log_ts::eventln!(
                        "SMP: step {steps:>11}  pro=0x{:08x}  app=0x{app_pc:08x}",
                        machine.cpu.get_pc(),
                    );
                }
                // Dense single-step trace window (env LABWIRED_DENSE_FROM / _LEN)
                // for following a context switch instruction-by-instruction.
                if steps >= dense_from && steps < dense_from + dense_len {
                    crate::log_ts::eventln!(
                    "D {steps} pro=0x{:08x} ps={:x} wb={} ws=0x{:04x} exc={} epc1=0x{:08x} | app=0x{app_pc:08x}",
                    machine.cpu.get_pc(),
                    machine.cpu.ps.as_raw(),
                    machine.cpu.regs.windowbase(),
                    machine.cpu.regs.windowstart(),
                    machine.cpu.sr.read(232),
                    machine.cpu.sr.read(177),
                );
                }
            }
        }
    } // else (non-batched step loop)
    crate::log_ts::refresh_cycles(machine.total_cycles);
    // Optional end-of-run dump of the Unity result struct (env
    // LABWIRED_UNITY_ADDR=<hex base of the `Unity` UNITY_STORAGE_T global>).
    // Mirrors the hardware oracle (`mdw <addr> 10`): NumberOfTests at +20,
    // TestFailures at +24, TestIgnores at +28 — the authoritative pass/fail
    // since Unity's text output goes out USB_SERIAL_JTAG, not stdout.
    if let Ok(s) = std::env::var("LABWIRED_UNITY_ADDR") {
        if let Ok(base) = u32::from_str_radix(s.trim_start_matches("0x"), 16) {
            let mut words = [0u32; 10];
            for (i, w) in words.iter_mut().enumerate() {
                *w = machine
                    .bus
                    .read_u32(base as u64 + (i * 4) as u64)
                    .unwrap_or(0);
            }
            eprint!("labwired-cli run: Unity@0x{base:08x}:");
            for w in &words {
                eprint!(" {w:08x}");
            }
            eprintln!();
            crate::log_ts::eventln!(
                "labwired-cli run: Unity NumberOfTests={} TestFailures={} TestIgnores={}",
                words[5],
                words[6],
                words[7],
            );
        }
    }
    if !stopped_by_pattern {
        let cpu1_pc = machine
            .cpu_secondary
            .as_ref()
            .map(|c| format!(" appcpu_pc=0x{:08x}", c.get_pc()))
            .unwrap_or_default();
        crate::log_ts::eventln!(
            "labwired-cli run: reached --max-steps {limit}; pc=0x{:08x}{cpu1_pc}",
            machine.cpu.get_pc(),
        );
    }
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
    export_display_if_requested(&args.display_out, &machine.bus);
    riscv_run_exit_code(faulted, args.allow_sim_error)
}

/// The Xtensa (ESP32-S3, LX7) batched hot path: mirrors `run_arm_batched_loop`
/// exactly — drive the run through `Machine::advance(AdvanceRequest::run(..))`
/// at `bus.max_safe_tick_interval()` instead of one `machine.step()` per
/// instruction. See docs/performance/2026-09-18-xtensa-batched.md for why no
/// extra dual-core handling is needed here: `Machine::advance` itself already
/// drains `APPCPU_RESET_RELEASED` and accounts for a WAITI-parked secondary
/// core (`boundary.rs`'s `coalesced_dual_idle`), for every ISA it drives, not
/// just Cortex-M.
#[inline(never)]
fn run_xtensa_batched_loop(
    machine: &mut labwired_core::Machine<labwired_core::cpu::xtensa_lx7::XtensaLx7>,
    limit: u64,
) -> bool {
    use labwired_core::{AdvanceRequest, AdvanceStop};

    let mut faulted = false;

    let interval = machine.bus.max_safe_tick_interval();
    machine.set_peripheral_tick_interval(interval);

    // Chunk so an absent `--max-steps` (limit == u64::MAX) still bounds the
    // fuel handed to any single `advance` call, mirroring the ARM/RISC-V
    // batched loops. `advance` batches internally at the tick interval; the
    // chunk only caps the total instruction budget.
    const CHUNK: u64 = 4_000_000;
    let mut ran: u64 = 0;
    while ran < limit {
        let fuel = CHUNK.min(limit - ran);
        let before = machine.step_profile().cpu_instructions;
        let result = machine.advance(AdvanceRequest::run(Some(fuel)));
        crate::log_ts::refresh_cycles(machine.total_cycles);
        let stop = match result {
            Ok(report) => Some(report.stop),
            Err(e) => {
                crate::log_ts::eventln!("labwired run (xtensa, batched): simulation error: {e}");
                faulted = true;
                None
            }
        };
        let delta = machine.step_profile().cpu_instructions - before;
        ran += delta;
        match stop {
            Some(AdvanceStop::NoProgress) | None => break,
            Some(_) if delta == 0 => break,
            Some(_) => {}
        }
    }

    print_batched_summary(machine.step_profile(), interval, "");
    faulted
}

fn run_firmware_avr(
    args: &RunArgs,
    chip_yaml: &str,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> ExitCode {
    use labwired_config::{ChipDescriptor, SystemManifest};
    use labwired_core::{AdvanceRequest, AdvanceStop, Cpu, Machine};

    let chip = match serde_yaml::from_str::<ChipDescriptor>(chip_yaml) {
        Ok(chip) => chip,
        Err(e) => {
            eprintln!("error: cannot parse chip YAML: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let manifest_yaml = format!(
        "name: \"perf-avr-run\"\nchip: \"{}\"\nexternal_devices: []\n",
        args.chip_path().display()
    );
    let manifest = match serde_yaml::from_str::<SystemManifest>(&manifest_yaml) {
        Ok(manifest) => manifest,
        Err(e) => {
            eprintln!("error: cannot build AVR manifest: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let mut bus =
        match labwired_core::bus::SystemBus::from_config_with_plugins(&chip, &manifest, plugins) {
            Ok(bus) => bus,
            Err(e) => {
                eprintln!("error: cannot build AVR bus: {e}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
    let image = match labwired_loader::load_elf(&args.firmware) {
        Ok(image) => image,
        Err(e) => {
            eprintln!("error: cannot load AVR firmware {:?}: {e}", args.firmware);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let mut cpu = labwired_core::cpu::Avr::for_chip_name(&chip.name);
    cpu.load_program_image(&image);
    // SPI kits stay on the parking controller; SPDR clocks via
    // SystemBus::clock_parking_spi. I²C slaves move onto the CPU TWI model.
    for name in ["i2c", "i2c0", "twi"] {
        for dev in bus.take_i2c_slaves(name) {
            cpu.push_i2c_slave(dev);
        }
    }

    let limit = args.max_steps.unwrap_or(u64::MAX);
    let mut machine = Machine::new(cpu, bus);
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    if args.batched {
        let interval = machine.bus.max_safe_tick_interval();
        machine.set_peripheral_tick_interval(interval);
        let result = machine.advance(AdvanceRequest::run(Some(limit)));
        crate::log_ts::refresh_cycles(machine.total_cycles);
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                crate::log_ts::eventln!("labwired run (avr, batched): simulator error: {e}");
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        };
        if let AdvanceStop::FirmwareExit { code } = report.stop {
            crate::log_ts::eventln!("[firmware] {}", crate::firmware_exit_message(code));
        }
        print_batched_summary(machine.step_profile(), interval, "");
    } else {
        for _ in 0..limit {
            crate::log_ts::refresh_cycles(machine.total_cycles);
            if let Err(e) = machine.step() {
                crate::log_ts::eventln!("labwired run (avr): simulator error: {e}");
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        }
    }
    crate::log_ts::refresh_cycles(machine.total_cycles);
    crate::log_ts::eventln!(
        "labwired-cli run (avr{}): reached --max-steps {limit}; pc=0x{:08x}",
        if args.batched { ", batched" } else { "" },
        machine.cpu.get_pc(),
    );
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    export_display_if_requested(&args.display_out, &machine.bus);
    ExitCode::from(EXIT_PASS)
}

/// The PIC24 (dsPIC33) fast path for `labwired run` and the audit harness:
/// bus from the chip YAML, UART1 on the CPU, run to `--max-steps`, then the
/// standard trace/display exports. Same shape as [`run_firmware_avr`] minus
/// the SPI/I2C kit take-over (PIC24 M0 has no bus kits yet).
fn run_firmware_pic24(
    args: &RunArgs,
    chip_yaml: &str,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> ExitCode {
    use labwired_config::{ChipDescriptor, SystemManifest};
    use labwired_core::{AdvanceRequest, AdvanceStop, Cpu, Machine};

    let chip = match serde_yaml::from_str::<ChipDescriptor>(chip_yaml) {
        Ok(chip) => chip,
        Err(e) => {
            eprintln!("error: cannot parse chip YAML: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let manifest_yaml = format!(
        "name: \"perf-pic24-run\"\nchip: \"{}\"\nexternal_devices: []\n",
        args.chip_path().display()
    );
    let manifest = match serde_yaml::from_str::<SystemManifest>(&manifest_yaml) {
        Ok(manifest) => manifest,
        Err(e) => {
            eprintln!("error: cannot build PIC24 manifest: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let bus =
        match labwired_core::bus::SystemBus::from_config_with_plugins(&chip, &manifest, plugins) {
            Ok(bus) => bus,
            Err(e) => {
                eprintln!("error: cannot build PIC24 bus: {e}");
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
    let image = match labwired_loader::load_elf(&args.firmware) {
        Ok(image) => image,
        Err(e) => {
            eprintln!("error: cannot load PIC24 firmware {:?}: {e}", args.firmware);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    let mut cpu = labwired_core::cpu::Pic24::new();
    cpu.load_program_image(&image);
    // UART1 TX is on the CPU: buffer it and print the console at the end.
    let uart_sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    cpu.set_serial_sink(uart_sink.clone());

    let limit = args.max_steps.unwrap_or(u64::MAX);
    let mut machine = Machine::new(cpu, bus);
    if args.batched {
        let interval = machine.bus.max_safe_tick_interval();
        machine.set_peripheral_tick_interval(interval);
        let report = match machine.advance(AdvanceRequest::run(Some(limit))) {
            Ok(report) => report,
            Err(e) => {
                eprintln!("labwired run (pic24, batched): simulator error: {e}");
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        };
        if let AdvanceStop::FirmwareExit { code } = report.stop {
            eprintln!("[firmware] {}", crate::firmware_exit_message(code));
        }
        print_batched_summary(machine.step_profile(), interval, "");
    } else {
        for _ in 0..limit {
            if let Err(e) = machine.step() {
                eprintln!("labwired run (pic24): simulator error: {e}");
                return ExitCode::from(EXIT_RUNTIME_ERROR);
            }
        }
    }
    if let Ok(bytes) = uart_sink.lock() {
        if !bytes.is_empty() {
            println!("UART: {}", String::from_utf8_lossy(&bytes));
        }
    }

    eprintln!(
        "labwired-cli run (pic24{}): reached --max-steps {limit}; pc=0x{:08x}",
        if args.batched { ", batched" } else { "" },
        machine.cpu.get_pc(),
    );
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    export_display_if_requested(&args.display_out, &machine.bus);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_interactive(
    cli: Cli,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
    part_packs: &labwired_core::plugin::PartPackRegistry,
) -> ExitCode {
    info!("Starting LabWired Simulator");

    let Some(firmware) = &cli.firmware else {
        emit_error(
            cli.json,
            "ConfigError",
            "Missing required --firmware argument".to_string(),
            None,
            EXIT_CONFIG_ERROR,
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    };

    let system_path = cli.system.clone();
    let mut resolved_system = match system_path
        .as_deref()
        .map(labwired_config::ResolvedSystem::from_manifest_file)
        .transpose()
    {
        Ok(s) => s,
        Err(e) => {
            emit_error(
                cli.json,
                "ConfigError",
                format!("Failed to load system manifest: {e:#}"),
                None,
                EXIT_CONFIG_ERROR,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    if let Some(system) = &mut resolved_system {
        if let Err(error) = part_packs.add_to_system_manifest(&mut system.manifest) {
            emit_error(
                cli.json,
                "ConfigError",
                format!("invalid plugin part packs: {error:#}"),
                None,
                EXIT_CONFIG_ERROR,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    }
    let bus = match labwired_core::system::builder::build_system_bus_with_plugins(
        resolved_system.as_ref(),
        plugins,
    ) {
        Ok(bus) => bus,
        Err(e) => {
            emit_error(
                cli.json,
                "ConfigError",
                format!("{:#}", e),
                Some(serde_json::json!({
                    "system_path": system_path.as_ref().map(|p| p.display().to_string()),
                })),
                EXIT_CONFIG_ERROR,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    info!("Loading firmware: {:?}", firmware);
    let program = match labwired_loader::load_elf(firmware) {
        Ok(program) => program,
        Err(e) => {
            emit_error(
                cli.json,
                "LoadError",
                format!("{:#}", e),
                Some(serde_json::json!({
                    "firmware_path": firmware.display().to_string(),
                })),
                EXIT_CONFIG_ERROR,
            );
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    info!("Firmware Loaded Successfully!");
    info!("Entry Point: {:#x}", program.entry_point);

    let metrics = std::sync::Arc::new(labwired_core::metrics::PerformanceMetrics::new());

    // Chip name for per-device CPU geometry (PIC18 flash size / Access Bank,
    // PIC16 flash size).
    let mut chip_name = String::new();
    // A `core: rv64…` chip runs the 64-bit hart, built from its descriptor.
    let mut rv64_chip: Option<labwired_config::ChipDescriptor> = None;
    // An MSP430 chip selects the 16-bit CPU or the CPUX.
    let mut msp430_chip: Option<labwired_config::ChipDescriptor> = None;
    let cpu_arch = if let Some(sys_path) = &system_path {
        match labwired_config::SystemManifest::from_file(sys_path) {
            Ok(manifest) => {
                let chip_dir = sys_path.parent().unwrap_or_else(|| Path::new("."));
                match labwired_config::ChipDescriptor::resolve_with(
                    &manifest.chip,
                    chip_dir,
                    &crate::plugin_chip_yaml(plugins),
                ) {
                    Ok(c) => match labwired_core::system::arch_policy::machine_family(&c) {
                        Ok(labwired_core::system::arch_policy::MachineFamily::CortexA) => {
                            emit_error(cli.json, "ConfigError", "Cortex-A7 needs the system-aware run command: run --firmware <ELF> --system <manifest> (native --features qemu-arm)".into(), None, EXIT_CONFIG_ERROR);
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                        Ok(labwired_core::system::arch_policy::MachineFamily::CortexR) => {
                            emit_error(cli.json, "ConfigError", "Cortex-R5F runs through `labwired test --system <manifest>` on a native --features qemu-arm-system build".into(), None, EXIT_CONFIG_ERROR);
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                        Err(error) => {
                            emit_error(
                                cli.json,
                                "ConfigError",
                                error.to_string(),
                                None,
                                EXIT_CONFIG_ERROR,
                            );
                            return ExitCode::from(EXIT_CONFIG_ERROR);
                        }
                        _ => {
                            chip_name = c.name.clone();
                            if labwired_core::cpu::riscv64::is_rv64_chip(&c) {
                                rv64_chip = Some(c.clone());
                            }
                            if c.arch == labwired_config::Arch::Msp430 {
                                msp430_chip = Some(c.clone());
                            }
                            c.arch
                        }
                    },
                    Err(e) => {
                        emit_error(
                            cli.json,
                            "ConfigError",
                            format!("Failed to parse chip descriptor: {:#}", e),
                            Some(serde_json::json!({
                                "chip": manifest.chip.clone(),
                            })),
                            EXIT_CONFIG_ERROR,
                        );
                        return ExitCode::from(EXIT_CONFIG_ERROR);
                    }
                }
            }
            Err(e) => {
                emit_error(
                    cli.json,
                    "ConfigError",
                    format!("Failed to parse system manifest: {:#}", e),
                    Some(serde_json::json!({
                        "system_path": sys_path.display().to_string(),
                    })),
                    EXIT_CONFIG_ERROR,
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        }
    } else {
        // Default to Arm if no system config provided (backward compatibility)
        labwired_config::Arch::Arm
    };

    if program.arch != labwired_core::Arch::Unknown {
        // Map core::Arch to config::Arch for comparison
        // EM_MCHP_PIC images read as PIC18 until the chip names PIC16.
        let image_arch =
            labwired_core::system::arch_policy::image_arch_for_chip(program.arch, cpu_arch);
        let prog_arch = match image_arch {
            labwired_core::Arch::Arm => labwired_config::Arch::Arm,
            labwired_core::Arch::RiscV => labwired_config::Arch::RiscV,
            labwired_core::Arch::XtensaLx7 => labwired_config::Arch::Xtensa,
            labwired_core::Arch::Avr => labwired_config::Arch::Avr,
            labwired_core::Arch::Pic24 => labwired_config::Arch::Pic24,
            labwired_core::Arch::Pic18 => labwired_config::Arch::Pic18,
            labwired_core::Arch::Pic16 => labwired_config::Arch::Pic16,
            labwired_core::Arch::Aarch64 => labwired_config::Arch::Aarch64,
            labwired_core::Arch::Rx => labwired_config::Arch::Rx,
            labwired_core::Arch::Mips => labwired_config::Arch::Mips,
            labwired_core::Arch::Msp430 => labwired_config::Arch::Msp430,
            _ => labwired_config::Arch::Unknown,
        };

        if prog_arch != cpu_arch {
            tracing::warn!(
                "Architecture Mismatch! Config expects {:?}, but ELF is {:?}",
                cpu_arch,
                prog_arch
            );
        }
    }

    match cpu_arch {
        labwired_config::Arch::Arm => run_interactive_arm(cli, bus, program, metrics),
        labwired_config::Arch::RiscV => match rv64_chip {
            Some(chip) => run_interactive_riscv64(cli, bus, program, metrics, &chip),
            None => run_interactive_riscv(cli, bus, program, metrics),
        },
        labwired_config::Arch::Xtensa => run_interactive_xtensa(cli, bus, program, metrics),
        labwired_config::Arch::Pic24 => run_interactive_pic24(cli, bus, program, metrics),
        labwired_config::Arch::Pic18 => {
            run_interactive_pic18(cli, bus, program, metrics, &chip_name)
        }
        labwired_config::Arch::Pic16 => {
            run_interactive_pic16(cli, bus, program, metrics, &chip_name)
        }
        labwired_config::Arch::Aarch64 => {
            run_interactive_aarch64(cli, bus, program, metrics, &chip_name)
        }
        labwired_config::Arch::Rx => run_interactive_rx(cli, bus, program, metrics),
        labwired_config::Arch::Mips => run_interactive_mips(cli, bus, program, metrics),
        labwired_config::Arch::Msp430 => {
            run_interactive_msp430(cli, bus, program, metrics, msp430_chip.as_ref())
        }
        _ => {
            emit_error(
                cli.json,
                "ConfigError",
                format!("Unsupported architecture: {:?}", cpu_arch),
                Some(serde_json::json!({
                    "architecture": format!("{:?}", cpu_arch),
                })),
                EXIT_CONFIG_ERROR,
            );
            ExitCode::from(EXIT_CONFIG_ERROR)
        }
    }
}

/// Fast-boot an ARM Cortex-M firmware from a chip YAML and ELF path.
///
/// Builds the bus directly from the chip descriptor (no system manifest
/// required — the chip YAML's `peripherals` list is sufficient for raw-register
/// fixture firmware).  UART bytes are streamed to stdout so the TIER1 protocol
/// lines are visible to callers that pipe stdout.  Exits when the step limit
/// is reached or the firmware halts.
pub(crate) fn run_firmware_arm(
    args: &RunArgs,
    chip_yaml: &str,
    plugins: &[&dyn labwired_core::plugin::ChipPlugin],
) -> ExitCode {
    use labwired_config::{ChipDescriptor, SystemManifest};
    use labwired_core::bus::SystemBus;
    use labwired_core::system::cortex_m::configure_cortex_m;
    use labwired_core::Machine;
    use std::io::Write;

    // Parse the chip descriptor.
    let chip = match serde_yaml::from_str::<ChipDescriptor>(chip_yaml) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: cannot parse chip YAML: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    match labwired_core::system::arch_policy::machine_family(&chip) {
        Ok(labwired_core::system::arch_policy::MachineFamily::CortexM) => {}
        Ok(_) => {
            let core = match labwired_core::system::arch_policy::cortex_a_core(&chip) {
                Ok(core) => core.name().to_string(),
                Err(_) => chip.core.clone().unwrap_or_else(|| chip.name.clone()),
            };
            eprintln!("error: this --chip driver runs Cortex-M; {core} uses run --firmware <ELF> --system <manifest> on the native ARM engine");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    }

    // Synthesise a minimal system manifest (no external devices) so the bus
    // builder has something to work with.  The chip path is already absolute
    // because `chip_yaml` was read from `args.chip_path()`.
    let manifest_yaml = format!(
        "name: \"tier1-run\"\nchip: \"{}\"\nexternal_devices: []\n",
        args.chip_path().display()
    );
    let mut manifest = match serde_yaml::from_str::<SystemManifest>(&manifest_yaml) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: cannot build minimal manifest: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };
    // Chip field must be an absolute path string; already is (args.chip_path() is
    // absolute relative to the caller's cwd, which is the workspace root per
    // run_target).
    manifest.chip = args.chip_path().to_string_lossy().into_owned();

    // Build the bus.
    let mut bus = match SystemBus::from_config_with_plugins(&chip, &manifest, plugins) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot build bus from chip config: {e}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // Attach stdout echo to every UART so protocol lines flow through.
    // `echo_stdout = true` prints each byte as it arrives.
    let uart_sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    bus.attach_uart_tx_sink(uart_sink.clone(), true);

    // Configure Cortex-M CPU.
    let (cpu, _nvic) = configure_cortex_m(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    crate::log_ts::set_hz(machine.bus.cpu_hz);
    machine.config.host_time_mode = args.time_mode;

    // Load ELF.
    let mut image = match labwired_loader::load_elf(&args.firmware) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("error: cannot load firmware ELF {:?}: {e}", args.firmware);
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    };

    // Multi-image flash composition (`--flash-image <path>@<hex-offset>`,
    // repeatable): additional pieces (SoftDevice, bootloader, ...) placed at
    // explicit absolute addresses alongside `--firmware`. Only touched when
    // at least one `--flash-image` is given, so the single-image path above
    // is completely unaffected when it is not.
    if !args.flash_image.is_empty() {
        use labwired_loader::multi_image::{
            check_no_overlaps, elf_alloc_sections, load_flash_piece, parse_flash_image_arg,
        };

        // Re-derive the primary --firmware's own segments from its ELF
        // section headers (SHF_ALLOC sections with real bytes) rather than
        // the PT_LOAD-based `image.segments` from `load_elf` above: some
        // toolchains (e.g. Adafruit's nRF52 core, whose linker scripts
        // request 64KB PT_LOAD alignment for DFU) emit a PT_LOAD segment
        // whose p_paddr is rounded down below the real code, backed on disk
        // by nothing but ELF-header bytes and zero padding — loading that
        // via p_paddr would plant that padding over a legitimately-owned
        // range (e.g. the SoftDevice below the app). See
        // `elf_alloc_sections` for the full rationale. Only applies when
        // `--flash-image` is in play; the single-image path above is
        // unaffected.
        let firmware_bytes = match std::fs::read(&args.firmware) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "error: cannot re-read firmware ELF {:?}: {e}",
                    args.firmware
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };
        image.segments = match elf_alloc_sections(&firmware_bytes) {
            Ok(secs) => secs
                .into_iter()
                .map(|(addr, data)| labwired_core::memory::Segment {
                    start_addr: addr,
                    data,
                })
                .collect(),
            Err(e) => {
                eprintln!(
                    "error: cannot extract ALLOC sections from firmware ELF {:?}: {e:#}",
                    args.firmware
                );
                return ExitCode::from(EXIT_CONFIG_ERROR);
            }
        };

        for arg in &args.flash_image {
            let (path, offset) = match parse_flash_image_arg(arg) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: invalid --flash-image {arg:?}: {e:#}");
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            };
            let piece = match load_flash_piece(&path, offset) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("error: cannot load --flash-image {arg:?}: {e:#}");
                    return ExitCode::from(EXIT_CONFIG_ERROR);
                }
            };
            image.segments.extend(piece.segments);
        }

        if let Err(e) = check_no_overlaps(&image.segments) {
            eprintln!("error: --flash-image composition failed: {e:#}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    }

    if let Err(e) = machine.load_firmware(&image) {
        eprintln!("error: cannot map firmware into bus: {e}");
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    // Run the step loop.
    let limit = args.max_steps.unwrap_or(u64::MAX);

    // Normal runs use the scheduler without host throttling. Instrumented
    // runs retain the per-instruction path; --batched explicitly requests it.
    machine.config.idle_fast_forward_enabled =
        std::env::var("LABWIRED_IDLE_FAST_FORWARD").as_deref() != Ok("0");
    let fast = args.batched
        || (args.gpio_trace.is_none()
            && std::env::var("LABWIRED_ARM_TRACE").is_err()
            && std::env::var("LABWIRED_ARM_SINGLE_STEP").as_deref() != Ok("1"));
    let faulted = if fast {
        run_arm_batched_loop(
            &mut machine,
            limit,
            args.batched || std::env::var("LABWIRED_RUN_STATS").as_deref() == Ok("1"),
        )
    } else {
        run_arm_step_loop(&mut machine, limit)
    };

    // Flush stdout.
    let _ = std::io::stdout().flush();
    let elf = std::fs::read(&args.firmware).ok();
    if let Some(v) = crate::fault_report::fault_verdict(
        &machine.cpu,
        elf.as_deref(),
        machine.bus.memory_policy_report().as_ref(),
    ) {
        crate::fault_report::eprint(&v);
    }
    export_bus_trace_if_requested(&args.bus_trace_out, &machine.bus);
    crate::export_analog_trace_if_requested(&args.analog_trace, &machine);
    export_display_if_requested(&args.display_out, &machine.bus);

    // A run that ended on a fault reports a fault. It used to print the error
    // and exit 0, so `labwired run … && echo ok` printed ok for firmware that
    // died on its second instruction, and any CI judging by exit status read a
    // memory access violation as a pass. Xtensa already exited non-zero here;
    // ARM is now consistent with it. `--allow-sim-error` restores the old
    // behaviour for callers that own the verdict themselves — the TIER1 matrix
    // reads protocol lines from stdout and ignores the exit code either way.
    if faulted && !args.allow_sim_error {
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    ExitCode::from(EXIT_PASS)
}

/// The ARM default: one simulated instruction per `Machine::step()` call.
#[inline(never)]
fn run_arm_step_loop(
    machine: &mut labwired_core::Machine<labwired_core::cpu::CortexM>,
    limit: u64,
) -> bool {
    let dbg_trace: u64 = std::env::var("LABWIRED_ARM_TRACE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    for i in 0..limit {
        crate::log_ts::refresh_cycles(machine.total_cycles);
        if dbg_trace != 0 && i % dbg_trace == 0 {
            crate::log_ts::eventln!("[arm-trace] step {i} pc={:#010x}", machine.cpu.get_pc());
        }
        // `advance` rather than `step`: `step` discards the AdvanceReport, and
        // a firmware-authored verdict appears nowhere else.
        match machine.advance(labwired_core::AdvanceRequest::single()) {
            Ok(report) => {
                if let labwired_core::AdvanceStop::FirmwareExit { code } = report.stop {
                    crate::log_ts::eventln!(
                        "[firmware] {} (step {i})",
                        crate::firmware_exit_message(code)
                    );
                    break;
                }
            }
            Err(e) => {
                crate::log_ts::eventln!("labwired run (arm): simulation error: {e}");
                // The caller decides what this means. It ends the run either
                // way; whether it ends the PROCESS with a failure is up to
                // `--allow-sim-error`, because a TIER1 protocol may already
                // have printed its verdict before the fault.
                return true;
            }
        }
    }
    false
}

/// One line of proof that the batched path ran, and how wide its batches were.
///
/// Printed only under `--batched` or explicit run stats, so default stderr is unchanged. A caller
/// that asks for the batched path and gets no `[batched]` line back knows the
/// run did not take it — which is the difference between a measurement and a
/// guess. `steps_per_batch` is the observable that separates "batched" from
/// "batched in name only": at 1.00 the orchestration is issuing one instruction
/// per CPU dispatch and the batch window bought nothing.
///
/// `suffix` carries the fields only one architecture can answer (ARM's `jit=`
/// and `tick_cap=`); it is appended verbatim, after `peripheral_ticks=`, so the
/// leading fields keep the order `scripts/perf/board_perf.py` parses.
fn print_batched_summary(profile: labwired_core::StepProfile, tick_interval: u32, suffix: &str) {
    let per_batch = if profile.cpu_batches == 0 {
        0.0
    } else {
        profile.cpu_instructions as f64 / profile.cpu_batches as f64
    };
    crate::log_ts::eventln!(
        "[batched] instructions={} batches={} steps_per_batch={:.2} \
         tick_interval={} peripheral_ticks={}{}",
        profile.cpu_instructions,
        profile.cpu_batches,
        per_batch,
        tick_interval,
        profile.peripheral_ticks,
        suffix,
    );
}

/// What the Cortex-M JIT could actually do on this run — as opposed to what the
/// environment asked it to do.
///
/// `LABWIRED_CORTEX_M_JIT=1` only sets `SimulationConfig::cortex_m_jit_enabled`
/// (`config.rs`). Three separate things then decide whether a compiled block ever
/// runs, and none of them are visible in a run's output:
///
///   * the binary must carry `jit-core`. Without it `CortexM::step_batch`
///     (`crates/core/src/cpu/cortex_m.rs`) has no JIT arm at all — the flag is
///     stored and ignored;
///   * the planned window must be wider than one instruction: that arm is gated
///     on `max_count > 1`, so at `peripheral_tick_interval == 1` every window is
///     interpreted. The CLI includes `event-scheduler` by default; a custom
///     `--no-default-features` build without it reports interval 1 on every
///     board and cannot dispatch a compiled Thumb block;
///   * the bus must not require cycle accuracy (`jit_gate_allows` refuses a
///     block when `requires_cycle_accurate()` holds — H5 FLASH, DHT-class GPIO
///     devices, legacy HC-SR04).
///
/// Reporting the request instead of the capability is how a batched-INTERPRETER
/// measurement gets filed as a JIT measurement: two `--batched` runs of the same
/// fixture, one labelled `LABWIRED_CORTEX_M_JIT=0` and one `=1`, differ by 20x
/// when the binary under them is swapped for one built with a different feature
/// set, and nothing in the output contradicts the label.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ArmJitState {
    /// Compiled in, requested, and the window/bus let it dispatch. Whether a
    /// block was actually compiled is a separate question — `LABWIRED_JIT_STATS=1`
    /// answers that one.
    CanDispatch,
    /// `LABWIRED_CORTEX_M_JIT=0`.
    Disabled,
    /// Requested and compiled in, but every window is one instruction.
    IdleQuantumOne,
    /// Requested and compiled in, but the bus pins the CPU to cycle accuracy.
    IdleCycleAccurate,
    /// Requested, but this binary was not built with `--features jit-core`.
    NotCompiledIn,
}

impl ArmJitState {
    fn resolve(requested: bool, tick_interval: u32, cycle_accurate_bus: bool) -> Self {
        if !requested {
            Self::Disabled
        } else if !cfg!(feature = "jit-core") {
            Self::NotCompiledIn
        } else if tick_interval <= 1 {
            Self::IdleQuantumOne
        } else if cycle_accurate_bus {
            Self::IdleCycleAccurate
        } else {
            Self::CanDispatch
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::CanDispatch => "on",
            Self::Disabled => "off",
            Self::IdleQuantumOne => "idle(quantum=1)",
            Self::IdleCycleAccurate => "idle(cycle-accurate-bus)",
            Self::NotCompiledIn => "unavailable(no-jit-core)",
        }
    }
}

/// The ARM (Cortex-M) batched hot path: drive the run through
/// `Machine::advance(AdvanceRequest::run(..))` — the exact call the browser
/// makes from `Sim::step_batch` in `crates/wasm/src/lib.rs` — instead of the
/// `machine.step()` loop, which pins the CPU quantum to one instruction.
///
/// Why this exists at all: the wasm front end and the CLI had diverged on ARM.
/// Everything a user sees in the browser goes through `advance`, and #830
/// removed three clamps that had pinned that path to a one-instruction quantum
/// (9-16x native throughput on ARM boards) — yet the throughput gate drove ARM
/// through `machine.step()` and moved by 0.2-0.4%, because it never entered the
/// batched path. A regression in batch orchestration was invisible on the only
/// path users run.
///
/// The tick interval comes from `bus.max_safe_tick_interval()`, not from a
/// constant: that is the same source the browser reads through the wasm
/// `recommended_tick_interval` getter before calling
/// `set_peripheral_tick_interval`. A bus that reports 1 (anything non-relaxable
/// on it) therefore batches at 1 here too, exactly as it would in the browser,
/// and the `[batched]` line reports it as `steps_per_batch=1.00` rather than
/// hiding it.
///
/// ⚠️ An interval of 1 is only "a real property of that board" in a build that
/// COULD report otherwise. `max_safe_tick_interval` can return
/// `RECOMMENDED_TICK_INTERVAL` only from inside its `#[cfg(feature =
/// "event-scheduler")]` arm (`crates/core/src/bus/policy.rs`); in a build
/// without that feature it returns 1 for every bus, on every chip, always —
/// which is a property of the BINARY. The two readings are 20x apart in
/// throughput and used to be indistinguishable in the output, so the summary
/// now names which one it is (`tick_cap=bus` vs `tick_cap=build(no-event-scheduler)`)
/// alongside what the JIT could do with the window it got (`jit=`).
/// `crates/cli/tests/arm_batched_path.rs` holds both down.
#[inline(never)]
fn run_arm_batched_loop(
    machine: &mut labwired_core::Machine<labwired_core::cpu::CortexM>,
    limit: u64,
    report_stats: bool,
) -> bool {
    use labwired_core::{AdvanceRequest, AdvanceStop};

    let mut faulted = false;

    let interval = machine.bus.max_safe_tick_interval();
    machine.set_peripheral_tick_interval(interval);
    // Default-on for batched ARM, matching RISC-V `labwired run`. Escape
    // hatch: LABWIRED_CORTEX_M_JIT=0 forces the interpreter.
    let jit_on = std::env::var("LABWIRED_CORTEX_M_JIT").as_deref() != Ok("0");
    machine.config.cortex_m_jit_enabled = jit_on;
    machine.bus.config.cortex_m_jit_enabled = jit_on;
    let jit_state = ArmJitState::resolve(jit_on, interval, machine.bus.requires_cycle_accurate());

    // Chunk so an absent `--max-steps` (limit == u64::MAX) still bounds the fuel
    // handed to any single `advance` call, mirroring the RISC-V batched loop.
    // `advance` batches internally at the tick interval; the chunk only caps the
    // total instruction budget.
    const CHUNK: u64 = 4_000_000;
    let mut ran: u64 = 0;
    while ran < limit {
        let fuel = CHUNK.min(limit - ran);
        let result = machine.advance(AdvanceRequest::run(Some(fuel)));
        crate::log_ts::refresh_cycles(machine.total_cycles);
        match result {
            Ok(report) => {
                ran += report.fuel_consumed;
                match report.stop {
                    AdvanceStop::FirmwareExit { code } => {
                        crate::log_ts::eventln!(
                            "[firmware] {} (step {ran})",
                            crate::firmware_exit_message(code)
                        );
                        break;
                    }
                    AdvanceStop::NoProgress => break,
                    _ if report.fuel_consumed == 0 => break,
                    _ => {}
                }
            }
            Err(e) => {
                crate::log_ts::eventln!("labwired run (arm, batched): simulation error: {e}");
                faulted = true;
                break;
            }
        }
    }

    // Same opt-in non-vacuity proof the RISC-V batched path prints: `jit=on`
    // says a block COULD dispatch, `[jit-stats]` says one did. ARM never had
    // this, so `LABWIRED_JIT_STATS=1` was silently a no-op on every Cortex-M
    // run — including the ones whose numbers were being attributed to the JIT.
    #[cfg(feature = "jit-core")]
    if std::env::var("LABWIRED_JIT_STATS").is_ok() {
        match machine.cpu.jit_stats() {
            Some(s) => crate::log_ts::eventln!(
                "[jit-stats] compiled={} block_runs={} block_instrs={} interpreted={}",
                s.compiled,
                s.block_runs,
                s.block_instrs,
                s.interpreted
            ),
            None => crate::log_ts::eventln!(
                "[jit-stats] JIT engine never created (interpreter-only run)"
            ),
        }
    }

    // `tick_cap` answers "who capped the window": the bus this board builds, or
    // a binary that has no event scheduler to relax it with. See the ⚠️ note on
    // this function.
    //
    // Asked of the BINARY rather than of `cfg!(feature = "event-scheduler")` on
    // this crate: the core feature can also arrive through workspace feature
    // unification, and a CLI flag that is off then says nothing about what
    // `max_safe_tick_interval` can return. An empty walk-deleted probe bus has
    // no board property left to report, so anything above 1 from it is the
    // build's answer, not a chip's.
    let tick_cap = if interval > 1 {
        "bus"
    } else {
        let mut probe = labwired_core::bus::SystemBus::new();
        probe.legacy_walk_disabled = true;
        if probe.max_safe_tick_interval() > 1 {
            "bus"
        } else {
            "build(no-event-scheduler)"
        }
    };
    if report_stats {
        print_batched_summary(
            machine.step_profile(),
            interval,
            &format!(
                " jit={} tick_cap={tick_cap} fuel={ran} idle_cycles={}",
                jit_state.marker(),
                machine.idle_fast_forward_cycles_skipped
            ),
        );
    }
    faulted
}

/// `--rtt` for an interactive run. `None` from the symbol lookup keeps the
/// RAM scan. `--json` has no structured RTT channel, so the echo is suppressed
/// instead of being spliced into the stdout document.
fn attach_interactive_rtt(cli: &Cli, bus: &mut labwired_core::bus::SystemBus) {
    if !cli.rtt {
        return;
    }
    let control_block = cli
        .firmware
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| labwired_loader::resolve_symbol_in_elf(&bytes, "_SEGGER_RTT"));
    bus.attach_segger_rtt(control_block);
    if cli.json {
        eprintln!("note: --rtt echo is suppressed under --json (no structured RTT channel yet)");
        bus.attach_rtt_sink(None, false);
    } else {
        // Echo only: no capture buffer for an unbounded interactive run.
        bus.attach_rtt_sink(None, true);
    }
}

pub(crate) fn run_interactive_arm(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    attach_interactive_rtt(&cli, &mut bus);

    let (cpu, _nvic) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
    if cli.itm {
        if cli.json {
            // Never splice raw ITM bytes into the structured stdout document.
            eprintln!(
                "note: --itm echo is suppressed under --json (no structured ITM channel yet)"
            );
            bus.attach_itm_output(None, false);
        } else {
            bus.attach_itm_output(None, true);
        }
    }
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    info!("Starting Simulation (ARM Cortex-M)...");
    info!(
        "Initial PC: {:#x}, SP: {:#x}",
        machine.cpu.pc, machine.cpu.sp
    );

    // Check if GDB server is requested
    if let Some(port) = cli.gdb {
        let server = labwired_gdbstub::GdbServer::new(port);
        if let Err(e) = server.run(machine) {
            error!("GDB server failed: {}", e);
            return ExitCode::from(EXIT_RUNTIME_ERROR);
        }
        return ExitCode::from(EXIT_PASS);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        // Need to reconstruct full paths or pass them?
        // cli.firmware is Option<PathBuf>, but checking run_interactive, it ensures firmware is set.
        // But run_interactive passed `program` not paths.
        // Creating cli passes ownership. `cli` has `firmware`.
        // `cli.system` is `Option<PathBuf>`.

        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

fn note_itm_echo_suppressed(cli: &Cli) {
    if cli.itm && cli.json {
        eprintln!("note: --itm echo is suppressed under --json (no structured ITM channel yet)");
    }
}

/// Whether a PIC24/PIC18 interactive run ended on a simulation fault.
///
/// `run_simulation_loop` turns a fault into a stop reason and returns
/// normally, so without this check an undecodable opcode or a bad access
/// still exited 0, and a harness reading `$?` (the unsupported-instruction
/// audit's `sim_exit_code`) saw a pass.
fn pic_run_faulted(stop_reason: &StopReason) -> bool {
    matches!(
        stop_reason,
        StopReason::DecodeError | StopReason::MemoryViolation | StopReason::Exception
    )
}

/// Exit status for a PIC24/PIC18 interactive run: `EXIT_RUNTIME_ERROR` on a
/// fault, as `labwired run` does for ARM, RISC-V and Xtensa.
fn pic_run_exit_code(faulted: bool) -> ExitCode {
    if faulted {
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    ExitCode::from(EXIT_PASS)
}

/// PIC24/dsPIC33 interactive run (M0).
///
/// UART1 lives on the CPU, so there is no RTT/GDB/bus-UART wiring yet; the
/// shared simulation loop and metrics reporting run as for every other core.
pub(crate) fn run_interactive_pic24(
    cli: Cli,
    bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    let mut cpu = labwired_core::cpu::Pic24::new();
    cpu.load_program_image(&program);
    // UART1 TX is on the CPU; keep the bytes so the console can be shown.
    let uart_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(uart_sink.clone());
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    info!("Starting Simulation (PIC24/dsPIC33 M0)...");

    let result = run_simulation_loop(&cli, &mut machine, &metrics);
    let faulted = pic_run_faulted(&result.stop_reason);

    if !cli.json {
        if let Ok(bytes) = uart_sink.lock() {
            if !bytes.is_empty() {
                println!("UART: {}", String::from_utf8_lossy(&bytes));
            }
        }
    }

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    pic_run_exit_code(faulted)
}

pub(crate) fn run_interactive_pic18(
    cli: Cli,
    bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
    chip_name: &str,
) -> ExitCode {
    let mut cpu = labwired_core::cpu::Pic18::for_chip_name(chip_name);
    cpu.load_program_image(&program);
    // The EUSART TX register is on the CPU; keep the bytes for the console.
    let uart_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(uart_sink.clone());
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    info!("Starting Simulation (PIC18)...");

    let result = run_simulation_loop(&cli, &mut machine, &metrics);
    let faulted = pic_run_faulted(&result.stop_reason);

    if !cli.json {
        if let Ok(bytes) = uart_sink.lock() {
            if !bytes.is_empty() {
                println!("UART: {}", String::from_utf8_lossy(&bytes));
            }
        }
    }

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    pic_run_exit_code(faulted)
}

/// PIC16 classic mid-range interactive run. Same shape as PIC18: the USART
/// is CPU-internal and its bytes are kept for the console.
pub(crate) fn run_interactive_pic16(
    cli: Cli,
    bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
    chip_name: &str,
) -> ExitCode {
    let mut cpu = labwired_core::cpu::Pic16::for_chip_name(chip_name);
    if let Err(e) = cpu.load_program_image(&program) {
        error!("{e}");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }
    // The USART TX register is on the CPU; keep the bytes for the console.
    let uart_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(uart_sink.clone());
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    info!("Starting Simulation (PIC16)...");

    let result = run_simulation_loop(&cli, &mut machine, &metrics);
    let faulted = pic_run_faulted(&result.stop_reason);

    if !cli.json {
        if let Ok(bytes) = uart_sink.lock() {
            if !bytes.is_empty() {
                println!("UART: {}", String::from_utf8_lossy(&bytes));
            }
        }
    }

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    pic_run_exit_code(faulted)
}

pub(crate) fn run_interactive_riscv(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    info!("Starting Simulation (RISC-V)...");
    info!(
        "Initial PC: {:#x}, SP: {:#x}",
        machine.cpu.pc,
        machine.cpu.x[2] // SP is x2 in RISC-V convention
    );

    // Check if GDB server is requested
    if let Some(port) = cli.gdb {
        let server = labwired_gdbstub::GdbServer::new(port);
        if let Err(e) = server.run(machine) {
            error!("GDB server failed: {}", e);
            return ExitCode::from(EXIT_RUNTIME_ERROR);
        }
        return ExitCode::from(EXIT_PASS);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

/// `labwired run` for an AArch64 chip: the PE from the chip's parameters,
/// entered at the ELF entry at EL3 (the A53 reset state).
pub(crate) fn run_interactive_aarch64(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
    chip_name: &str,
) -> ExitCode {
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let params = labwired_core::cpu::aarch64::Aarch64Params::for_chip_name(chip_name, bus.cpu_hz);
    let mut machine = labwired_core::Machine::new(labwired_core::cpu::Aarch64::new(params), bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    info!("Starting Simulation (AArch64)...");
    info!("Initial PC: {:#x}, EL{}", machine.cpu.pc, machine.cpu.el);

    if cli.gdb.is_some() {
        error!("GDB server is not available for the AArch64 core yet");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

/// `labwired run` for a `core: rv64…` chip: the RV64 hart from the chip
/// descriptor, entered at the ELF entry (the image sets up its own stack).
pub(crate) fn run_interactive_rx(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    use labwired_core::Cpu as _;
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let mut machine = labwired_core::Machine::new(labwired_core::cpu::Rx::new(), bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    // The core starts at the fixed reset vector, as the silicon does.
    match labwired_core::system::rx::reset_pc(&machine.bus) {
        Ok(pc) => machine.cpu.set_pc(pc),
        Err(e) => {
            tracing::error!("{e:#}");
            return ExitCode::from(EXIT_RUNTIME_ERROR);
        }
    }

    info!("Starting Simulation (Renesas RX)...");
    info!("Initial PC: {:#x}", machine.cpu.pc);

    if cli.gdb.is_some() {
        error!("GDB server is not available for the RX core yet");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_interactive_mips(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    use labwired_core::Cpu as _;
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let mut machine = labwired_core::Machine::new(labwired_core::cpu::Mips32::new(), bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    // The core starts at the reset vector 0xBFC00000 once the image's boot
    // ISA has been checked, as the silicon does.
    if let Err(e) = machine.cpu.reset(&mut machine.bus) {
        tracing::error!("{e:#}");
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    machine.cpu.set_pc(labwired_core::cpu::mips::RESET_VECTOR);

    info!("Starting Simulation (MIPS32 / PIC32MZ)...");
    info!("Initial PC: {:#x}", machine.cpu.pc);

    if cli.gdb.is_some() {
        error!("GDB server is not available for the MIPS core yet");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_interactive_msp430(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
    chip: Option<&labwired_config::ChipDescriptor>,
) -> ExitCode {
    use labwired_core::Cpu as _;
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let cpu = labwired_core::system::msp430::cpu_for(&mut bus, chip);
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    // The core starts at the address in the reset vector (0xFFFE), as the
    // silicon does.
    if let Err(e) = machine.cpu.reset(&mut machine.bus) {
        tracing::error!("MSP430 reset vector: {e:#}");
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    info!("Starting Simulation (MSP430)...");
    info!("Initial PC: {:#x}", machine.cpu.get_pc());

    if cli.gdb.is_some() {
        error!("GDB server is not available for the MSP430 core yet");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_interactive_riscv64(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
    chip: &labwired_config::ChipDescriptor,
) -> ExitCode {
    use labwired_core::Cpu as _;
    attach_interactive_rtt(&cli, &mut bus);
    note_itm_echo_suppressed(&cli);
    let cpu = labwired_core::cpu::RiscV64::for_chip(chip);
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }
    machine.cpu.set_pc(program.entry_point as u32);

    info!("Starting Simulation (RISC-V RV64)...");
    info!(
        "Initial PC: {:#x}, mhartid: {}",
        machine.cpu.pc, machine.cpu.hart_id
    );

    if cli.gdb.is_some() {
        error!("GDB server is not available for the RV64 hart yet");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}

pub(crate) fn run_interactive_xtensa(
    cli: Cli,
    mut bus: labwired_core::bus::SystemBus,
    program: labwired_core::memory::ProgramImage,
    metrics: Arc<labwired_core::metrics::PerformanceMetrics>,
) -> ExitCode {
    // `configure_xtensa` clears `bus.peripherals` and only then installs the
    // IRAM/DRAM `RamPeripheral`s. Attaching before that drops the model and
    // snapshots ranges that do not include DRAM.
    note_itm_echo_suppressed(&cli);
    let cpu = labwired_core::system::xtensa::configure_xtensa(&mut bus);
    attach_interactive_rtt(&cli, &mut bus);
    let mut machine = labwired_core::Machine::new(cpu, bus);
    machine.add_observer(metrics.clone());

    if let Some(vcd_path) = &cli.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        machine.add_observer(observer);
    }

    if let Err(e) = machine.load_firmware(&program) {
        tracing::error!("Failed to load firmware into memory: {}", e);
        return ExitCode::from(EXIT_RUNTIME_ERROR);
    }

    info!("Starting Simulation (Xtensa LX7)...");
    info!(
        "Initial PC: {:#x}, SP: {:#x}",
        machine.cpu.pc,
        machine.cpu.regs.read_logical(1) // SP is a1 in Xtensa
    );

    if cli.gdb.is_some() {
        error!("GDB server is not yet supported for Xtensa architecture");
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    let result = run_simulation_loop(&cli, &mut machine, &metrics);

    if let Some(path) = &cli.snapshot {
        let firmware_path = cli.firmware.as_ref().expect("Firmware path required");
        let system_path = cli.system.as_ref();

        write_interactive_snapshot(
            path,
            &metrics,
            &machine,
            InteractiveSnapshotInputs {
                firmware_path,
                system_path,
                max_steps: cli.max_steps,
                steps_executed: result.steps_executed,
                stop_reason: result.stop_reason,
                message: result.stop_message,
            },
        );
    }

    crate::report::report_metrics(cli.json, &machine.cpu, &metrics);
    ExitCode::from(EXIT_PASS)
}
