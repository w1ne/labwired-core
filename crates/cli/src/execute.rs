// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use crate::*;

/// Bundles the parameters `execute_test_loop` needs. Grouping them here (in
/// place of the 15+ positional arguments the loop used to take) is a pure
/// call-site/signature change: every field keeps the exact type and meaning
/// its positional counterpart had, and the loop body is otherwise untouched.
pub(crate) struct TestExecutionContext<'a, C: labwired_core::Cpu> {
    pub args: &'a TestArgs,
    pub machine: &'a mut labwired_core::Machine<C>,
    pub resolved_limits: &'a TestLimits,
    pub assertions: &'a [TestAssertion],
    /// ELF bytes used for symbolization/resource analysis. May be empty on ROM-boot paths.
    pub firmware_bytes: &'a [u8],
    /// Exact executable image bytes whose identity is recorded in result.json.
    /// Normally identical to `firmware_bytes`; ELF-less ROM boot supplies the flash image here.
    pub provenance_firmware_bytes: &'a [u8],
    pub uart_tx: &'a Arc<Mutex<Vec<u8>>>,
    pub rtt_tx: &'a Arc<Mutex<Vec<u8>>>,
    pub itm_tx: &'a Arc<Mutex<Vec<u8>>>,
    /// `--itm` or an `itm_contains` assertion. The peripheral itself is always
    /// installed on Cortex-M, so presence of the model is not the enable.
    pub itm_enabled: bool,
    pub metrics: &'a Arc<labwired_core::metrics::PerformanceMetrics>,
    pub firmware_path: &'a Path,
    pub system_path: Option<&'a PathBuf>,
    pub faults: &'a [labwired_config::FaultSpec],
    pub require_fault_fired: bool,
    pub fault_evidence: Vec<labwired_cli::faults::FaultEvidence>,
    pub stimuli: &'a [labwired_config::StimulusSpec],
    pub uart_injections: &'a [labwired_config::UartInjectionSpec],
    // True when this run qualifies for the RV32IMC wasm-JIT fast path (decided
    // by `riscv_jit_test_eligible` in the caller): RiscV arch, batch mode, and
    // NONE of the per-instruction-visibility features that gate the JIT off.
    // In this mode `metrics` was NOT installed as a step observer (its presence
    // forces the JIT's correctness gate shut), so the loop mirrors the machine's
    // own counters into `metrics` before each cycle-sensitive check.
    pub jit_eligible: bool,
    /// `cycles` / `instructions` come from the machine's counters (as on the
    /// JIT-eligible path), not a per-step observer, and a step is a machine
    /// cycle, retired or skipped by idle fast-forward, so the loop observes on
    /// the same cycles as a run without any skip. Set on the classic-ESP32
    /// path, where one instruction is one cycle.
    pub counter_metrics: bool,
    /// `cycles` / `instructions` come from the machine's counters, not a
    /// per-step observer, while a step stays one retired instruction (so
    /// `max_steps` means what it did). Set on the Cortex-M bare-ELF path.
    pub machine_metrics: bool,
    // Architecture of the loaded image (paint is ARM-only in P0).
    pub arch: labwired_core::Arch,
    // Script + env kill switch for main-stack paint.
    pub stack_paint: bool,
    // Chip flash/RAM map for footprint totals and paint RAM bounds.
    pub chip_mem: Option<resource_report::ChipMemoryMap>,
    // Resolved manifest, when the run has one. Read for `cosim_models:` and the
    // directory their relative `model:` paths resolve against; `None` (a bare
    // built-in chip) declares no models, so the loop below is untouched.
    pub system: Option<&'a labwired_config::ResolvedSystem>,
    /// `--semihosting` or a `semihosting_contains` assertion. Capture stays off
    /// unless one of those asked for the stream.
    pub semihost_capture: bool,
}

pub(crate) fn execute_test_loop<C: labwired_core::Cpu>(
    ctx: &mut TestExecutionContext<C>,
) -> ExitCode {
    // The test loop runs the machine its caller already built; publish the
    // declared core clock here so every `test` machine reports a virtual time
    // (mirrors the per-run-path `set_hz` calls on `run`).
    crate::log_ts::set_hz(ctx.machine.bus.cpu_hz);
    // ── Resource metrics: footprint + main-stack paint (load/reset-time) ────
    // Paint is not a SimulationObserver: fill unused stack RAM now, scan after
    // the run. Footprint is pure ELF section math and does not touch the bus.
    let footprint = resource_report::compute_footprint(ctx.firmware_bytes, ctx.chip_mem.as_ref());
    let sp_top = resource_report::arm_sp(&ctx.machine.cpu);
    let (memory_pre, paint_session) = resource_report::apply_stack_paint(
        &mut ctx.machine.bus,
        sp_top,
        ctx.arch,
        ctx.stack_paint,
        ctx.firmware_bytes,
        ctx.chip_mem.as_ref(),
    );
    // Drop load/paint bus traffic so `metrics.memory_*` reflect the run only.
    let _ = ctx.machine.bus.take_access_counts();

    // Cheap statistical PC histogram (no SimulationObserver — JIT-safe).
    let mut pc_hist: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    let mut pc_sample_budget: u64 = 0;
    // Best-effort exception count: SimulationError::ExceptionRaised only in P1.
    let mut exception_count: u64 = 0;

    let max_steps = ctx.resolved_limits.max_steps;
    let max_cycles = ctx.resolved_limits.max_cycles;
    let max_uart_bytes = ctx.resolved_limits.max_uart_bytes;
    let detect_stuck = ctx.resolved_limits.no_progress_steps;
    let script_wall_time_ms = ctx.resolved_limits.wall_time_ms;

    let start = std::time::Instant::now();
    let mut stop_reason = StopReason::MaxSteps;
    let mut steps_executed: u64 = 0;
    // Set only when the firmware ends its own run via `simctl`; read by the
    // `firmware_exit` assertion below.
    let mut firmware_exit_code: Option<u32> = None;

    let trace_observer = if ctx.args.trace {
        let obs = Arc::new(labwired_core::trace::TraceObserver::new(
            ctx.args.trace_max.unwrap_or(100_000),
        ));
        ctx.machine.add_observer(obs.clone());
        Some(obs)
    } else {
        None
    };

    let coverage_observer = if ctx.args.coverage {
        let obs = Arc::new(labwired_core::pc_coverage::PcCoverageObserver::new());
        ctx.machine.add_observer(obs.clone());
        Some(obs)
    } else {
        None
    };

    if let Some(vcd_path) = &ctx.args.vcd {
        let file = std::fs::File::create(vcd_path).expect("Failed to create VCD file");
        let observer = std::sync::Arc::new(vcd_trace::VcdObserver::new(file));
        ctx.machine.add_observer(observer);
    }

    let mut sim_error_happened = false;
    let mut prev_pc = ctx.machine.cpu.get_pc();
    let mut stuck_counter: u64 = 0;

    // ── --watch-gpio: arm the deterministic logic-analyzer edge capture ──────
    // Resolve each `peripheral:pin` ref ONCE (to a peripheral index + pin),
    // exactly as the wasm `watch_logic_signals` accessor does, arm the in-engine
    // tap, and keep the per-channel identity so the drained edges can be shaped
    // into `result.json`'s `logic_edges` block after the run. An empty watch set
    // is a no-op (no channels installed → zero-overhead capture path).
    //
    // A `gpio_edges` assertion names pads it needs watched, so those pins are
    // armed here too: the assertion cannot observe a pad nobody watches, and a
    // script author should not have to repeat every pin as a flag. Same ref
    // grammar as `--watch-gpio` (`peripheral:pin`).
    let watch_specs: Vec<String> = {
        let mut specs = ctx.args.watch_gpio.clone();
        for assertion in ctx.assertions {
            if let TestAssertion::GpioEdges(a) = assertion {
                let pin = a.gpio_edges.pin.trim().to_string();
                if !pin.is_empty() && !specs.iter().any(|s| s.eq_ignore_ascii_case(&pin)) {
                    specs.push(pin);
                }
            }
        }
        specs
    };
    let logic_watch_meta: Vec<labwired_core::logic_capture::LogicChannelMeta> = {
        let refs: Vec<(String, u8)> = watch_specs
            .iter()
            .filter_map(|spec| parse_watch_gpio_ref(spec))
            .collect();
        if refs.len() != watch_specs.len() {
            for spec in &watch_specs {
                if parse_watch_gpio_ref(spec).is_none() {
                    error!("--watch-gpio: ignoring malformed ref {spec:?} (want `peripheral:pin`)");
                }
            }
        }
        if refs.is_empty() {
            Vec::new()
        } else {
            let resolved: Vec<Option<labwired_core::logic_capture::LogicSource>> = refs
                .iter()
                .map(|(name, pin)| {
                    ctx.machine
                        .bus
                        .find_peripheral_index_by_name(name)
                        .map(|idx| labwired_core::logic_capture::LogicSource::pad(idx, *pin))
                })
                .collect();
            for ((name, _), r) in refs.iter().zip(resolved.iter()) {
                if r.is_none() {
                    error!("--watch-gpio: peripheral {name:?} not found on the bus; channel will stay flat");
                }
            }
            let initial = ctx.machine.logic_watch(&resolved);
            refs.iter()
                .zip(initial)
                .enumerate()
                .map(
                    |(ch, ((name, pin), value))| labwired_core::logic_capture::LogicChannelMeta {
                        ch: ch as u32,
                        peripheral: name.clone(),
                        pin: *pin,
                        initial: value,
                    },
                )
                .collect()
        }
    };
    let logic_capture_armed = !logic_watch_meta.is_empty();

    // ── JIT-eligible cycle/instruction sourcing (RISC-V / ESP32-C3) ──────────
    // When eligible, engage the RV32IMC wasm-JIT for this run and source the
    // metrics counters from the machine's own state (no step observer). Sourcing
    // cycles from `machine.total_cycles` (not the observer's per-step
    // `on_step_end` tap) is what makes JIT-on and JIT-off byte-identical:
    // compiled blocks retire WITHOUT firing `on_step_end`, so an observer would
    // undercount them. Both JIT arms (`LABWIRED_RISCV_JIT=1` on, default off)
    // STAY in this same machine-sourced regime, so they are byte-identical
    // (proven by tests/riscv_jit_c3_oled_test_differential); the metrics numbers
    // never depend on whether a batch was interpreted or compiled.
    if ctx.jit_eligible {
        // JIT is OPT-IN (LABWIRED_RISCV_JIT=1), NOT default-on. Measured on the
        // esp32c3-oled-demo oracle lab, the wasmtime RV32IMC JIT is ~18× SLOWER
        // than the interpreter here: the hot path is tight FreeRTOS/idle loops
        // (~1.9 guest instr per compiled-block run), so the per-block-dispatch
        // FFI overhead dwarfs the interpreted cost and ~⅔ of instructions still
        // fall back to the interpreter. The genuine speedup on this path is the
        // tick-interval widening below (`Machine::advance` at the bus max-safe
        // interval: ~2.6× faster than the pre-change single-step tick-1 oracle),
        // which is applied UNCONDITIONALLY when eligible. The JIT stays wired,
        // proven byte-identical, and one env var away for compute-heavy firmware
        // where straight-line blocks amortize the dispatch cost. See the report.
        let jit_on = std::env::var("LABWIRED_RISCV_JIT").as_deref() == Ok("1");
        ctx.machine.config.riscv_jit_enabled = jit_on;
        ctx.machine.bus.config.riscv_jit_enabled = jit_on;
        // Widen the peripheral-tick interval to RECOMMENDED_TICK_INTERVAL so
        // `Machine::advance`'s per-tick batch is wide enough
        // for compiled blocks to retire, and the peripheral tick count drops
        // ~64×. The C3 rom-boot peripherals are walk-deletable, so this is
        // observably identical to interval-1 (esp32c3_walk_differential); the
        // eligibility gate already excludes any `requires_cycle_accurate` bus.
        // `max_safe_tick_interval` is NOT used here because it only returns the
        // wide interval under the `event-scheduler` feature, which the CLI does
        // not enable (see crates/cli/Cargo.toml). Crucially this is applied to
        // BOTH JIT arms, so it never perturbs the JIT-on vs JIT-off differential.
        // TEST-ONLY escape hatch (regression gate riscv_jit_c3_oled_test_differential):
        // override the widened interval with LABWIRED_TICK_INTERVAL so the
        // interval-64 (widened) vs interval-1 (baseline) fidelity gate can be
        // proven empirically with EVERYTHING else identical (same machine-sourced
        // cycle counting, same eligible code path) — the tick interval is the ONLY
        // variable. Unset = default (RECOMMENDED_TICK_INTERVAL).
        let interval = std::env::var("LABWIRED_TICK_INTERVAL")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(labwired_core::bus::RECOMMENDED_TICK_INTERVAL);
        ctx.machine.set_peripheral_tick_interval(interval);
    }

    // An explicit script limit sets the peripheral tick for this run.
    // Absent leaves the interval set above: one tick per cycle, or the JIT widen.
    if let Some(interval) = ctx.resolved_limits.peripheral_tick_interval {
        if interval > 0 {
            ctx.machine.set_peripheral_tick_interval(interval);
        }
    }

    let otherwise_batch_eligible = ctx.machine.config.batch_mode_enabled
        && ctx.args.breakpoint.is_empty()
        && detect_stuck.is_none()
        // Cycle-tight GPIO-timing devices (e.g. HC-SR04 ECHO pulse) only behave
        // correctly when peripherals tick between every instruction; instruction
        // batching freezes them across the batch and the firmware measures 0.
        // Push-mode channels report their own edges from the write sites and keep
        // the full batch width.
        && !ctx.machine.logic_poll_active();
    let batch_size = assertion_observation_batch_size(
        otherwise_batch_eligible,
        ctx.resolved_limits.stop_when_assertions_pass,
        ctx.assertions,
        max_steps,
    );

    // ── Fuel budget vs CPU batch width ──────────────────────────────────────
    // These are two different knobs that this loop used to collapse into one
    // number, and the collapse silently disarmed idle fast-forward.
    //
    // `batch_cap` is how many instructions the CPU may retire per window. It
    // stays `batch_size`, which is 1 whenever batch mode is off (the ESP32-C3
    // rom-boot path turns batching off because a fixed-width batch freezes
    // interrupt delivery and FreeRTOS never runs). That is a FIDELITY setting
    // and is not touched here or below.
    //
    // The advance call's `fuel` is a different thing: how much this call may
    // consume before returning to the checks at the top of this loop. And
    // `Machine::try_idle_fast_forward` clamps its skip to the fuel remaining —
    // so with fuel pinned to 1, an idle FreeRTOS window was fast-forwarded ONE
    // cycle at a time. Measured on a hosted-shaped ESP32-C3 BLE rom-boot run,
    // turning the flag on that way bought 3% of the steps and ran ~2x SLOWER in
    // wall clock than not skipping at all, because every skipped cycle paid a
    // full plan/commit round trip. A `vTaskDelay(200)` window is ~32M cycles;
    // it wants to go in a few thousand skips, not 32M of them.
    //
    // The widened fuel below is applied ONLY on an iteration where the CPU is
    // already parked waiting for an interrupt (`idle_fast_forward_budget` is
    // `Some`). That is the tight guard: while the CPU is parked the advance
    // call retires no instructions at all, so nothing this loop observes
    // between calls — PC, retired-step counts, assertion settling — can move
    // inside the widened window. On every instruction-retiring iteration the
    // fuel is exactly what it was before this change, so a busy run is
    // unchanged instruction for instruction.
    //
    // `idle_ff_wide_observation` is the standing half of the condition. It
    // excludes the features this loop — not `advance` — implements per
    // iteration and which a parked CPU does not exempt:
    //   * `--breakpoint` / `--detect-stuck` re-read the PC between calls, and
    //     a WFI spin is exactly a stuck PC,
    //   * `--capture-app-entry` watches for the app-entry PC between calls,
    //     but only until it has captured. That half is per-iteration (the
    //     `app_entry_capture.is_none()` check below), not standing: the cold
    //     rom-boot run the builder makes on every snapshot-cache miss used to
    //     keep the fuel at one cycle for the WHOLE run, long after the capture
    //     was written, and ran 7-11x slower in wall clock than the identical
    //     run without the flag (same steps, same cycles, same UART).
    //   * poll-mode logic capture and ShutdownLatency assertions need
    //     cycle-accurate attribution of events inside the window.
    // Time-triggered stimuli, UART injections and `max_cycles` are NOT in that
    // list, and they do not turn fast-forward off either. Every one of them is
    // compared against `machine.total_cycles`, the machine clock an idle skip
    // advances too, and the per-iteration cap below hands `advance` a
    // simulated-cycle limit that ends exactly on the next threshold. An idle
    // skip is clamped to that limit like any other work, so a threshold lands
    // on its cycle whether the CPU was busy or parked.
    //
    // (They used to disable fast-forward outright: the thresholds were then
    // compared against the `PerformanceMetrics` counter, which an idle skip
    // does not advance, so a skip moved every stimulus late. That counter is
    // now a performance figure only.)
    //
    // With idle fast-forward off — including via `LABWIRED_IDLE_FAST_FORWARD=0`
    // — this is `false` and the loop is byte-identical to before.

    // The `event-scheduler` clause is load-bearing, not belt-and-braces. Without
    // that feature `Machine::try_idle_fast_forward` is compiled to `0`, so there
    // is no skip for the wider fuel to fund — but `idle_fast_forward_budget`
    // still reports the parked CPU, and widening on that would hand `advance` a
    // million instructions of WFI spin to retire in one call. The outer loop's
    // per-iteration checks (`stop_when_assertions_pass` settling,
    // `max_uart_bytes`, `wall_time_ms`) would then run a million steps apart in
    // a DEFAULT build. Gated here, a build without the feature takes the
    // `else` arm exactly as it does today.
    let idle_ff_wide_observation = cfg!(feature = "event-scheduler")
        && ctx.machine.config.idle_fast_forward_enabled
        && ctx.args.breakpoint.is_empty()
        && detect_stuck.is_none()
        && !ctx.machine.logic_poll_active()
        && !requires_fine_grained_observation(ctx.assertions);

    // ── Co-simulation: step manifest `cosim_models` in lockstep ─────────────
    //
    // Built ONLY when the manifest declares models. Without them `cosim` is
    // `None`, nothing below it runs, and the advance request is byte-identical
    // to what it was before co-simulation existed — a manifest with no
    // `cosim_models:` cannot pay for this.
    //
    // Lockstep, not "eventually": the request's simulated-cycle budget is
    // clamped to the cycles left before the next model boundary, so the machine
    // can never run PAST a boundary and then hand a model pin levels from its
    // future. Everything is synchronous — no threads, no wall clock — so the
    // same firmware produces the same model inputs on every run.
    // A machine snapshot cannot carry an external solver's state: refuse the
    // capture or resume before any model process starts.
    if let Some(reason) = ctx.system.and_then(|system| {
        labwired_core::cosim::ngspice::runtime_snapshot_refusal(&system.manifest.cosim_models)
    }) {
        if ctx.args.capture_app_entry.is_some() || ctx.args.resume_snapshot.is_some() {
            error!("co-sim: --capture-app-entry / --resume-snapshot refused: {reason}");
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
    }
    let mut cosim = match ctx.system {
        Some(system) => {
            match labwired_core::cosim::CosimSession::new(
                &system.manifest.cosim_models,
                system.base_dir(),
                &ctx.machine.bus,
            ) {
                Ok(session) => session,
                Err(e) => {
                    error!("co-sim: failed to start the declared models: {e}");
                    return ExitCode::from(EXIT_RUNTIME_ERROR);
                }
            }
        }
        None => None,
    };
    if let Some(session) = cosim.as_mut() {
        // The per-step routed report only feeds the debug trace below.
        session.set_record_routed(tracing::enabled!(target: "cosim", tracing::Level::DEBUG));
    }
    if let Some(session) = &cosim {
        // An unresolvable path fails the run rather than degrading it. The
        // whole point of routing a pin into a model is that the model sees the
        // pin; a run that silently read nothing would still print a verdict,
        // and that verdict would be evidence of nothing. Same rule the
        // declarative stimuli follow when a channel does not resolve.
        if !session.binding_errors().is_empty() {
            for err in session.binding_errors() {
                error!("{err}");
            }
            return ExitCode::from(EXIT_CONFIG_ERROR);
        }
        if session.uses_fallback_clock() {
            warn!(
                "co-sim: this bus reports no core clock; assuming {} Hz for the model time base",
                session.cpu_hz()
            );
        }
        info!(
            "co-sim: {} model(s), stepping every {} ns at {} Hz",
            session.model_count(),
            session.step_ns(),
            session.cpu_hz()
        );
        // Publish the waveform ring the session's analog models fill, so
        // `--analog-trace` and `Machine::analog_trace_snapshot` read the samples
        // this run actually produces instead of an unattached, header-only trace.
        ctx.machine
            .attach_analog_trace(session.analog_trace_registry());
    }

    // Declarative stimuli (schema_version 1.2). A device input is applied via
    // the generic `Machine::set_input` path (see `labwired_core::sim_input`), so
    // no per-type wiring; a `cosim_signal` goes through the co-simulation
    // session built above, the same `set_signal_number` the browser bridge
    // calls. `at_start` fires now; `after_cycles` fires the first loop
    // iteration at or past its cycle threshold. The closure takes `machine` and
    // the session as arguments (captures nothing) so it can be called both here
    // and mid-loop.
    //
    // The closure RETURNS the outcome rather than swallowing it. This used to
    // only `error!` a rejection into the log and carry on, so a run whose input
    // never reached the device still reported `status: "pass"` — a surface that
    // claims success having proved nothing. Every outcome is now recorded in
    // `stimulus_outcomes`, surfaced in `result.json`'s `stimuli` block, and a
    // rejection fails the run (see the verdict below).
    let mut stimulus_outcomes: Vec<StimulusOutcome> = Vec::new();
    let apply_stimulus = |machine: &mut labwired_core::Machine<C>,
                          cosim: &mut Option<labwired_core::cosim::CosimSession>,
                          s: &labwired_config::StimulusSpec| {
        let (channel, result) = match &s.action {
            labwired_config::StimulusAction::Input { target, value } => {
                let result = match target.component.as_deref() {
                    Some(component) => machine.set_input_on(component, &target.channel, *value),
                    None => machine.set_input(&target.channel, *value),
                };
                // `SimInputError`'s Display is the author-facing sentence ("no
                // attached input device exposes channel 'pressed'"); the old
                // `{:?}` Debug form leaked Rust variant names into the log.
                (&target.channel, result.map_err(|e| e.to_string()))
            }
            labwired_config::StimulusAction::CosimSignal(signal) => {
                let result = match cosim.as_mut() {
                    Some(session) => session
                        .set_signal_number(&signal.path, signal.value)
                        .map_err(|e| e.to_string()),
                    None => Err(format!(
                        "co-sim signal '{}': this run declares no cosim_models, so nothing reads it",
                        signal.path
                    )),
                };
                (&signal.path, result)
            }
        };
        let (outcome, error) = match result {
            Ok(()) => {
                info!("stimulus: {} = {} applied", channel, s.value());
                (artifacts::STIMULUS_APPLIED, None)
            }
            Err(e) => {
                error!(
                    "stimulus '{}' = {} could not be applied: {e}",
                    channel,
                    s.value()
                );
                (artifacts::STIMULUS_REJECTED, Some(e))
            }
        };
        StimulusOutcome::new(s, outcome, machine.total_cycles, error)
    };
    let mut stimulus_cycles: StimulusCycles = std::collections::HashMap::new();
    let mut stimulus_sequence = 0u64;
    let mut uart_milestone_cycles =
        UartMilestoneCycles::new(ctx.assertions.iter().filter_map(|a| {
            if let TestAssertion::ShutdownLatency(a) = a {
                Some(a.shutdown_latency.to_uart.clone())
            } else {
                None
            }
        }));
    for s in ctx.stimuli {
        if matches!(s.trigger, labwired_config::FaultTrigger::AtStart) {
            let outcome = apply_stimulus(ctx.machine, &mut cosim, s);
            if let (None, Some(target)) = (&outcome.error, s.input_target()) {
                stimulus_sequence += 1;
                stimulus_cycles
                    .entry(stimulus_key(target))
                    .or_default()
                    .push(StimulusApplication {
                        cycle: ctx.machine.total_cycles,
                        value: s.value(),
                        sequence: stimulus_sequence,
                    });
            }
            stimulus_outcomes.push(outcome);
        }
    }
    // Time-triggered stimuli, each tagged with whether it has fired yet.
    let mut pending_stimuli: Vec<(&labwired_config::StimulusSpec, bool)> = ctx
        .stimuli
        .iter()
        .filter(|s| matches!(s.trigger, labwired_config::FaultTrigger::AfterCycles { .. }))
        .map(|s| (s, false))
        .collect();

    // Declarative UART RX injections (schema_version 1.2). Resolved against
    // the built bus by peripheral name via the same `attach_uart_rx_source`
    // family used by the wasm bridge (`attach_uart_rx_source_named`), then
    // pushed straight into the UART's RX `VecDeque` — the shared mechanism
    // that already backs interactive serial input. A byte pushed before the
    // firmware configures/reads the UART is buffered, not dropped: RX
    // presence is derived from the queue being non-empty (see
    // `Uart::read`), with no enable-bit gating. `at_start` delivers
    // immediately (before the firmware executes its first instruction);
    // `after_cycles` delivers the first loop iteration at or past its cycle
    // threshold, mirroring `apply_stimulus` above. A named UART that isn't
    // found on the bus is a hard config error — silently dropping serial
    // input a script depends on would be a false pass.
    let mut uart_injection_errors = Vec::new();
    let apply_uart_injection =
        |machine: &mut labwired_core::Machine<C>, u: &labwired_config::UartInjectionSpec| {
            if let Some(device) = &u.device {
                let bytes = u.bytes.as_bytes();
                return match machine.bus.inject_uart_peer_remote(&u.uart, device, &bytes) {
                    Ok(()) => {
                        info!(
                            "uart_injection: {} byte(s) given to the far side of '{}' on '{}'",
                            bytes.len(),
                            device,
                            u.uart
                        );
                        None
                    }
                    Err(e) => Some(format!(
                        "uart_injection '{}' device '{device}': {e}",
                        u.uart
                    )),
                };
            }
            let bytes = u.bytes.as_bytes();
            match machine.bus.deliver_uart_rx_named(&u.uart, &bytes) {
                Ok(n) => {
                    info!("uart_injection: {n} byte(s) delivered to '{}'", u.uart);
                    None
                }
                Err(e) => Some(e),
            }
        };
    // A later injection that names a device which is not there could never be
    // delivered; say so before the run.
    for u in ctx.uart_injections {
        if let Some(device) = &u.device {
            if let Err(e) = ctx.machine.bus.check_uart_peer(&u.uart, device) {
                error!("uart_injection: {e}");
                uart_injection_errors.push(e);
            }
        }
    }
    for u in ctx.uart_injections {
        if matches!(u.trigger, labwired_config::FaultTrigger::AtStart) {
            if let Some(err) = apply_uart_injection(ctx.machine, u) {
                error!("{err}");
                uart_injection_errors.push(err);
            }
        }
    }
    if !uart_injection_errors.is_empty() {
        let firmware_path = ctx.firmware_path.to_path_buf();
        write_config_error_outputs(
            ctx.args,
            Some(&firmware_path),
            ctx.system_path,
            Some(ctx.firmware_bytes),
            Some(ctx.resolved_limits),
            uart_injection_errors.join("; "),
        );
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }

    // A `peripheral_log` assertion that names no peripheral or no log could
    // never pass, and finding that out after a long run wastes the run. The
    // models list their logs also when empty, so check the names now.
    let mut peripheral_log_error = false;
    for assertion in ctx.assertions {
        if let TestAssertion::PeripheralLog(a) = assertion {
            if let Err(err) = resolve_peripheral_log(&ctx.machine.bus, &a.peripheral_log) {
                error!("{err}");
                peripheral_log_error = true;
            }
        }
    }
    if peripheral_log_error {
        return ExitCode::from(EXIT_CONFIG_ERROR);
    }
    let mut pending_uart_injections: Vec<(&labwired_config::UartInjectionSpec, bool)> = ctx
        .uart_injections
        .iter()
        .filter(|u| matches!(u.trigger, labwired_config::FaultTrigger::AfterCycles { .. }))
        .map(|u| (u, false))
        .collect();

    // Tracks the step at which all runtime assertions first passed. The
    // `stop_when_assertions_pass` early-stop is only accepted after the machine
    // keeps executing for a settling window past this point WITHOUT faulting —
    // print-then-crash firmware breaks with its fault reason during the window
    // instead of certifying as passed. A regression (assertions stop passing)
    // resets it, so the pass must be durable.
    let mut assertions_first_passed_at: Option<u64> = None;
    // Milestone assertions describe state observed before a later injected
    // fault. Once the requested speed band has genuinely been observed in the
    // plant, retain that evidence through the shutdown phase.
    let mut assertion_latched = vec![false; ctx.assertions.len()];

    // ── --capture-app-entry: cache a genuine faithful-boot state ─────────
    // While the REAL rom-boot runs, snapshot the machine the instant control
    // first reaches the application, write the `.lwrs`, then keep running so
    // this same cold invocation still emits the normal evidence. The capture
    // point is a real mid-flight boot state — NOT a hand-modeled handoff.
    struct AppEntryCapture {
        path: PathBuf,
        chip: &'static str,
        fw_sha: [u8; 32],
        // App-entry PC resolved from the ELF (`call_start_cpu0`, else
        // `app_main`); `None` falls back to the XIP app-window detector.
        target_pc: Option<u32>,
    }
    let mut app_entry_capture: Option<AppEntryCapture> =
        ctx.args.capture_app_entry.as_ref().and_then(|path| {
            let Some((chip, fw_sha)) = rom_boot_flash_self_key() else {
                error!(
                    "--capture-app-entry needs a faithful rom-boot (set LABWIRED_ESP32C3_FLASH \
                     or LABWIRED_ESP32S3_FLASH); skipping capture"
                );
                return None;
            };
            let target_pc =
                labwired_loader::resolve_symbol_in_elf(ctx.firmware_bytes, "call_start_cpu0")
                    .or_else(|| {
                        labwired_loader::resolve_symbol_in_elf(ctx.firmware_bytes, "app_main")
                    });
            match target_pc {
                Some(pc) => {
                    info!("capture-app-entry: chip={chip} app-entry PC 0x{pc:08x} (ELF symbol)")
                }
                None => info!(
                    "capture-app-entry: chip={chip} no call_start_cpu0/app_main symbol; \
                     using first PC in XIP app window [0x42000000,0x44000000)"
                ),
            }
            Some(AppEntryCapture {
                path: path.clone(),
                chip,
                fw_sha,
                target_pc,
            })
        });

    // ── stop_when_assertions_pass: per-step evaluation, made cheap ──────────
    //
    // The early-stop pins the CLI batch to one instruction (`batch_size`
    // above), so the block at the bottom of this loop runs once per RETIRED
    // GUEST INSTRUCTION. It used to copy the entire UART capture TWICE every
    // time — `Vec::clone`, then `String::from_utf8_lossy(..).to_string()` —
    // and re-scan the result for every assertion. MEASURED on the pinned C3
    // Arduino-BLE image (`e2e_esp32c3_ble_arduino`), 20 M steps: 5.46 s user
    // CPU with the scan, 2.16 s with the identical run and nothing to scan.
    // 60 % of the run was re-reading a 235-byte buffer that only changes a few
    // hundred times in 362 M steps, and `from_utf8_lossy(..).to_string()`
    // alone was 37 % of process samples.
    //
    // The verdict is a pure function of (uart_text, machine state), so it is
    // recomputed EXACTLY when one of those can have changed:
    //
    //   * `uart_text` changes only when the sink grows — a UART TX sink is
    //     append-only (nothing in this file or the core UART models truncates
    //     it; it is drained once, after the loop, to write `uart.log`), so its
    //     length is an exact change detector;
    //   * machine state changes every step, so any assertion that READS the
    //     machine (`memory_value`, `uds_tester`) still forces a recompute
    //     every step — those keep their old cost, which is the honest price of
    //     asking a question about live machine state.
    //
    // When every runtime assertion is UART-only (what every `uart_contains` /
    // `uart_regex` script is, including both BLE gates), an unchanged length
    // means an unchanged verdict and the cached one is reused. The verdict is
    // therefore identical on every step, so `assertions_first_passed_at`
    // latches on the same step and the run stops at the same step count.
    //
    // The cache is DELIBERATELY conservative about which assertion kinds count
    // as UART-only: `MotorSpeedReached` latches milestones and
    // `ShutdownLatency` reads `stimulus_cycles`/`uart_milestone_cycles`, both
    // of which move without the capture growing, so their presence disables
    // the cache and restores the original every-step evaluation.
    let has_runtime_assertions = ctx.assertions.iter().any(|a| {
        !matches!(
            a,
            TestAssertion::ExpectedStopReason(_)
                | TestAssertion::FirmwareExit(_)
                | TestAssertion::ResourceBudget(_)
                | TestAssertion::FidelityClean(_)
                | TestAssertion::PeripheralLog(_)
                | TestAssertion::CanBridge(_)
        )
    });
    let assertions_are_uart_only = ctx
        .assertions
        .iter()
        .filter(|a| {
            !matches!(
                a,
                TestAssertion::ExpectedStopReason(_)
                    | TestAssertion::FirmwareExit(_)
                    | TestAssertion::ResourceBudget(_)
                    | TestAssertion::FidelityClean(_)
                    | TestAssertion::PeripheralLog(_)
                    | TestAssertion::CanBridge(_)
            )
        })
        .all(|a| {
            matches!(
                a,
                TestAssertion::UartContains(_) | TestAssertion::UartRegex(_)
            )
        });
    // NOTE: `RttContains`, `SemihostingContains`, and `ItmContains` are
    // deliberately NOT in the UART-only list above. The cache's change detector
    // is the UART sink length, and RTT, semihosting, or ITM can grow while UART
    // stays byte-identical — a stale cached verdict would then hide a passing
    // (or failing) check. Excluding them disables the cache and restores
    // every-step evaluation.
    let has_rtt_assertions = ctx
        .assertions
        .iter()
        .any(|a| matches!(a, TestAssertion::RttContains(_)));
    let has_itm_assertions = ctx
        .assertions
        .iter()
        .any(|a| matches!(a, TestAssertion::ItmContains(_)));
    let mut cached_uart_text = String::new();
    // `usize::MAX` (not 0) so the first iteration always counts as a change and
    // evaluates, even when the capture is still empty.
    let mut cached_uart_len = usize::MAX;
    let mut cached_all_pass = false;

    // Simulated-time stamps for every UART line (`result.json` `uart_lines`).
    let mut uart_lines = crate::uart_lines::UartLineRecorder::new();

    let mut step = 0;
    let mut heartbeat = Heartbeat::new(ctx.args.heartbeat_file.clone());
    // Drain the shared 64k edge ring into a per-channel-fair accumulator as
    // the run goes, so a fast bus line cannot evict a slow line's history
    // (e.g. a 50 Hz servo PWM next to an SPI reader over a multi-second run).
    // A 2.5 s, 20 kHz signal produces 100,000 edges. Keep that normal
    // observation window in full while retaining a finite per-channel bound;
    // longer/faster captures still report every eviction as lost evidence.
    const CLI_LOGIC_EDGES_PER_CHANNEL: usize =
        2 * labwired_core::logic_capture::LOGIC_RING_CAPACITY;
    let mut logic_accumulator =
        labwired_core::logic_capture::LogicEdgeAccumulator::new(CLI_LOGIC_EDGES_PER_CHANNEL);
    'run: while step < max_steps {
        if logic_capture_armed
            && ctx.machine.logic_retained_edges()
                >= labwired_core::logic_capture::LOGIC_RING_CAPACITY / 2
        {
            let batch = ctx.machine.logic_read_edges(logic_accumulator.cursor());
            logic_accumulator.absorb(batch);
        }
        crate::log_ts::refresh_cycles(ctx.machine.total_cycles);
        heartbeat.tick(step, ctx.machine.total_cycles);
        // JIT-eligible path: mirror the machine's authoritative counters into
        // `metrics` BEFORE the cycle-sensitive checks below (stimulus
        // `after_cycles`, `max_cycles`), so they fire at exactly the same batch
        // boundary the observer path would. `step` is the retired-instruction
        // count (accumulated from `step_batch` return values); `total_cycles`
        // is the machine's canonical cycle counter. No-op for the non-eligible
        // path, where `metrics` IS the live step observer.
        if ctx.jit_eligible || ctx.counter_metrics || ctx.machine_metrics {
            ctx.metrics.set_cycles(ctx.machine.total_cycles);
            ctx.metrics.set_instructions(step);
        }
        // --capture-app-entry: detect the first instant execution reaches the
        // application, snapshot the live machine, and write the resume blob.
        if let Some(cap) = &app_entry_capture {
            let pc = ctx.machine.cpu.get_pc();
            let reached = cap.target_pc == Some(pc) || (0x4200_0000..0x4400_0000).contains(&pc);
            if reached {
                // Same reason as `snapshot capture`: a CPU that models no
                // runtime snapshot answers `None`, and writing a resume file
                // without a CPU half would produce something that still looks
                // valid. Say so and write nothing. NOT a `continue` — the rest
                // of this loop body is what actually advances the machine, so
                // skipping it would hang the run instead of just declining the
                // capture.
                if let Some(mut snap) = ctx.machine.take_runtime_snapshot() {
                    snap.set_self_key(cap.chip, cap.fw_sha);
                    if let Some(parent) = cap.path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match std::fs::write(&cap.path, snap.to_bytes()) {
                        Ok(()) => info!(
                            "capture-app-entry: snapshot written to {:?} at app-entry pc=0x{pc:08x} \
                             (cold-boot step {step})",
                            cap.path
                        ),
                        Err(e) => error!("capture-app-entry: failed to write {:?}: {e}", cap.path),
                    }
                } else {
                    error!(
                        "capture-app-entry: this CPU has no runtime-snapshot implementation \
                         (supported: RISC-V, Xtensa LX7) — no snapshot written to {:?}",
                        cap.path
                    );
                }
                // Capture once; keep running so the cold invocation still
                // produces the normal serial/cycle evidence.
                app_entry_capture = None;
            }
        }
        // Fire any `after_cycles` stimulus whose threshold the run has reached.
        if !pending_stimuli.is_empty() {
            let cycles = ctx.machine.total_cycles;
            for (s, fired) in pending_stimuli.iter_mut() {
                if *fired {
                    continue;
                }
                if let labwired_config::FaultTrigger::AfterCycles { cycles: threshold } = s.trigger
                {
                    if cycles >= threshold {
                        let outcome = apply_stimulus(ctx.machine, &mut cosim, s);
                        if let (None, Some(target)) = (&outcome.error, s.input_target()) {
                            stimulus_sequence += 1;
                            stimulus_cycles
                                .entry(stimulus_key(target))
                                .or_default()
                                .push(StimulusApplication {
                                    cycle: ctx.machine.total_cycles,
                                    value: s.value(),
                                    sequence: stimulus_sequence,
                                });
                        }
                        stimulus_outcomes.push(outcome);
                        *fired = true;
                    }
                }
            }
        }
        // Fire any `after_cycles` UART injection whose threshold has been reached.
        if !pending_uart_injections.is_empty() {
            let cycles = ctx.machine.total_cycles;
            for (u, fired) in pending_uart_injections.iter_mut() {
                if *fired {
                    continue;
                }
                if let labwired_config::FaultTrigger::AfterCycles { cycles: threshold } = u.trigger
                {
                    if cycles >= threshold {
                        if let Some(err) = apply_uart_injection(ctx.machine, u) {
                            error!("{err}");
                            uart_injection_errors.push(err);
                            // Host halt after a refused declared input. Preserve
                            // the real run metrics and fail through the single
                            // verdict below, even if the script expected a halt.
                            // An undelivered injection is never marked fired.
                            stop_reason = StopReason::Halt;
                            steps_executed = step;
                            break 'run;
                        }
                        *fired = true;
                    }
                }
            }
        }
        if !ctx.args.breakpoint.is_empty()
            && ctx.args.breakpoint.contains(&ctx.machine.cpu.get_pc())
        {
            stop_reason = StopReason::Halt;
            steps_executed = step;
            break;
        }
        if let Some(wall_time_ms) = script_wall_time_ms {
            if start.elapsed().as_millis() >= wall_time_ms as u128 {
                stop_reason = StopReason::WallTime;
                break;
            }
        }

        // Check max_cycles
        if let Some(limit) = max_cycles {
            if ctx.machine.total_cycles >= limit {
                stop_reason = StopReason::MaxCycles;
                break;
            }
        }

        // Check max_uart_bytes
        if let Some(limit) = max_uart_bytes {
            let current_len = ctx.uart_tx.lock().map(|g| g.len() as u64).unwrap_or(0);
            if current_len >= limit {
                stop_reason = StopReason::MaxUartBytes;
                break;
            }
        }

        let remaining = (max_steps - step) as u32;
        let current_batch = batch_size as u32;
        let to_execute = current_batch.min(remaining);

        let (mut limit, batch_cap) = if ctx.jit_eligible {
            let chunk = remaining.min(JIT_RUN_CHUNK);
            (u64::from(chunk), chunk)
        } else if idle_ff_wide_observation
            && app_entry_capture.is_none()
            && !ctx.counter_metrics
            && assertions_first_passed_at.is_none()
            && ctx
                .machine
                .cpu
                .idle_fast_forward_budget(&ctx.machine.bus as &dyn labwired_core::Bus)
                .is_some()
        {
            // CPU is parked on WFI right now: give the skip real fuel so the
            // idle window goes in a few thousand skips instead of one cycle at
            // a time. The CPU batch width is still `current_batch` — see the
            // note beside `idle_ff_wide_observation`.
            //
            // Once `stop_when_assertions_pass` has latched, this arm stays
            // OFF. Settle is "N more instructions" (print-then-bkpt). Wide
            // idle-ff would skip to the next RTC overflow (~512 s on
            // nRF52840) because WFI does not retire those N steps.
            (u64::from(remaining.min(IDLE_FF_RUN_CHUNK)), current_batch)
        } else {
            (u64::from(to_execute), current_batch)
        };
        let current_cycle = ctx.machine.total_cycles;
        let mut cycle_cap: Option<u64> = None;
        let mut cap_at = |threshold: u64| {
            if threshold > current_cycle {
                let distance = threshold - current_cycle;
                cycle_cap = Some(cycle_cap.map_or(distance, |cap| cap.min(distance)));
            }
        };
        for (stimulus, fired) in &pending_stimuli {
            if !*fired {
                if let labwired_config::FaultTrigger::AfterCycles { cycles } = stimulus.trigger {
                    cap_at(cycles);
                }
            }
        }
        for (injection, fired) in &pending_uart_injections {
            if !*fired {
                if let labwired_config::FaultTrigger::AfterCycles { cycles } = injection.trigger {
                    cap_at(cycles);
                }
            }
        }
        if let Some(cycle_limit) = max_cycles {
            cap_at(cycle_limit);
        }
        if let Some(cap) = cycle_cap {
            limit = limit.min(cap);
        }
        let mut request = labwired_core::AdvanceRequest::run(Some(limit.max(1)))
            .with_batch_cap(
                std::num::NonZeroU32::new(batch_cap.max(1)).expect("advance batch cap is non-zero"),
            )
            .with_breakpoints(labwired_core::BreakpointPolicy::Ignore);
        if let Some(cycles_to_trigger) = cycle_cap {
            request = request.with_cycle_limit(cycles_to_trigger);
        }
        // With co-simulation models the session advances the machine: it stops
        // the machine ON the next model boundary, never past it, then samples
        // the routed pins, steps every model due and writes the routed outputs
        // back, so the firmware's next instruction sees the model's answer to
        // the levels it had just driven. Without models this is the plain
        // `Machine::advance` the loop always issued.
        let advanced = match cosim.as_mut() {
            Some(session) => session.advance(ctx.machine, request),
            None => ctx
                .machine
                .advance(request)
                .map(labwired_core::cosim::CosimAdvance::from)
                .map_err(labwired_core::cosim::CosimAdvanceError::Machine),
        };
        crate::log_ts::refresh_cycles(ctx.machine.total_cycles);
        let (report, boundary) = match advanced {
            Ok(advance) => (
                advance.report,
                Ok((advance.routed, advance.new_routing_errors)),
            ),
            Err(labwired_core::cosim::CosimAdvanceError::Model { report, error }) => {
                (report, Err(error))
            }
            Err(labwired_core::cosim::CosimAdvanceError::Machine(error)) => {
                sim_error_happened = true;
                if matches!(
                    error,
                    labwired_core::SimulationError::ExceptionRaised { .. }
                ) {
                    exception_count = exception_count.saturating_add(1);
                }
                stop_reason = map_sim_error_to_stop_reason(&error);
                if stop_reason != StopReason::Halt {
                    error!("Simulation error at step {}: {}", step, error);
                }
                break;
            }
        };

        // On the counter-metrics path a step is a machine cycle, retired or
        // skipped (one instruction is one cycle on that core): fuel counts
        // both, so every call ends on the same cycle as a run without any
        // skip, and so do the checks between calls (assertions, settling,
        // `max_steps`). The wide-fuel arm above is off there for that reason.
        //
        // Otherwise a step is a retired instruction. A skipped poll-loop
        // iteration is instructions the core would have retired, and
        // `primary_steps` already carries them (`Machine::advance` adds the
        // skip's instruction count), so `max_steps` stops where it does
        // without the skip. Adding `poll_loop_cycles_skipped` on top counted
        // every skipped poll-loop instruction twice and halved the device
        // time a `max_steps` budget buys on a `delay()` sketch.
        step += if ctx.counter_metrics {
            report.fuel_consumed
        } else {
            report.primary_steps
        };
        steps_executed = step;
        // Statistical PC sampling: one histogram hit every
        // PC_SAMPLE_EVERY retired primary steps, using the post-batch
        // PC (no per-instruction observer — keeps JIT eligible).
        if report.primary_steps > 0 {
            pc_sample_budget = pc_sample_budget.saturating_add(report.primary_steps);
            while pc_sample_budget >= resource_report::PC_SAMPLE_EVERY {
                pc_sample_budget -= resource_report::PC_SAMPLE_EVERY;
                resource_report::note_pc_sample(&mut pc_hist, ctx.machine.cpu.get_pc());
            }
        }
        // A firmware-authored verdict ends the run immediately: the
        // firmware has stated the result, so continuing would only let
        // a later timeout overwrite it.
        if let labwired_core::AdvanceStop::FirmwareExit { code } = report.stop {
            info!("{} (step={})", firmware_exit_message(code), step);
            stop_reason = StopReason::FirmwareExit;
            firmware_exit_code = Some(code);
            break;
        }
        if report.primary_steps == 0 && report.idle_cycles == 0 {
            stop_reason = StopReason::Halt;
            break;
        }
        // Dead sleep: the core is parked and nothing can wake it. On this path
        // `step` counts retired instructions only, so each further skip moves
        // device time without moving `step`, and a `loop { wfi() }` firmware
        // with no interrupt source would spin here forever. With idle
        // fast-forward off every one of those WFI cycles is a step, so that
        // arm stops at `max_steps` (or at `max_cycles`, whichever comes first,
        // one cycle per step). End the run the same way.
        if report.primary_steps == 0
            && !ctx.counter_metrics
            && cosim.is_none()
            && pending_stimuli.iter().all(|(_, fired)| *fired)
            && pending_uart_injections.iter().all(|(_, fired)| *fired)
            && max_cycles.is_none_or(|limit| {
                limit.saturating_sub(ctx.machine.total_cycles) > max_steps.saturating_sub(step)
            })
            && ctx.machine.parked_without_wake_source()
        {
            info!(
                "core parked with no wake source at cycle {}; ending at max_steps",
                ctx.machine.total_cycles
            );
            step = max_steps;
            steps_executed = step;
            break;
        }

        // ── Co-simulation boundary ──────────────────────────────────────────
        // What the session did at the boundary it stopped the machine on.
        // Empty when no model is declared or none was due.
        match boundary {
            Ok((routed, errors)) => {
                if let Some(session) = &cosim {
                    if !routed.is_empty() {
                        for (path, value) in session.sampled_inputs() {
                            debug!(
                                target: "cosim",
                                "{} = {} (cycle={}) -> models",
                                path,
                                value,
                                ctx.machine.total_cycles,
                            );
                        }
                    }
                }
                for model_step in &routed {
                    for (path, value) in &model_step.outputs {
                        debug!(
                            target: "cosim",
                            "{} -> {} = {} (cycle={})",
                            model_step.model_id,
                            path,
                            value,
                            ctx.machine.total_cycles,
                        );
                    }
                }
                // A routing failure that only shows up mid-run (an ADC that
                // refuses a channel) comes back once per distinct failure, not
                // once per co-simulation step.
                for err in errors {
                    error!("{err}");
                }
            }
            Err(e) => {
                // The external model is half of this simulation. Carrying
                // on without it would run the firmware against a plant that
                // stopped answering and still call the result a verdict.
                error!(
                    "co-sim step failed at cycle {}: {e}",
                    ctx.machine.total_cycles
                );
                sim_error_happened = true;
                stop_reason = StopReason::Exception;
                break;
            }
        }

        // Check no_progress (PC stuck) - only if batching disabled or not possible
        if let Some(limit) = detect_stuck {
            let current_pc = ctx.machine.cpu.get_pc();
            if current_pc == prev_pc {
                stuck_counter += 1;
                if stuck_counter >= limit {
                    stop_reason = StopReason::NoProgress;
                    error!(
                        "No progress (PC stuck at {:#x}) for {} steps",
                        prev_pc, limit
                    );
                    break;
                }
            } else {
                stuck_counter = 0;
                prev_pc = current_pc;
            }
        }

        // One uncontended lock per advance; only bytes past the last
        // observation are read, and the window edge always moves forward.
        if let Ok(g) = ctx.uart_tx.lock() {
            uart_lines.observe(&g, ctx.machine.total_cycles);
        }

        if !uart_milestone_cycles.occurrences.is_empty() {
            let uart_bytes = ctx.uart_tx.lock().map(|g| g.clone()).unwrap_or_default();
            uart_milestone_cycles.observe(&uart_bytes, ctx.machine.total_cycles);
        }

        if ctx.resolved_limits.stop_when_assertions_pass && has_runtime_assertions {
            // Refresh the cached capture only when the sink actually grew.
            // One uncontended lock + a length compare on the common step.
            let uart_changed = match ctx.uart_tx.lock() {
                Ok(g) => {
                    if g.len() != cached_uart_len {
                        cached_uart_len = g.len();
                        cached_uart_text.clear();
                        cached_uart_text.push_str(&String::from_utf8_lossy(&g[..]));
                        true
                    } else {
                        false
                    }
                }
                // Poisoned mutex: the old code read this as an empty
                // capture (`unwrap_or_default`). Reproduce that, once.
                Err(_) => {
                    if cached_uart_len != 0 {
                        cached_uart_len = 0;
                        cached_uart_text.clear();
                        true
                    } else {
                        false
                    }
                }
            };
            if uart_changed || !assertions_are_uart_only {
                let uart_text = &cached_uart_text;
                // RTT is re-read every time this block runs: its sink is not
                // the cache's change detector, and `assertions_are_uart_only`
                // is false whenever an `rtt_contains` is present.
                let rtt_text = if has_rtt_assertions {
                    ctx.rtt_tx
                        .lock()
                        .map(|g| String::from_utf8_lossy(&g).to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let itm_text = if has_itm_assertions {
                    ctx.itm_tx
                        .lock()
                        .map(|g| String::from_utf8_lossy(&g).to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                for (index, assertion) in ctx.assertions.iter().enumerate() {
                    let milestone_observed = match assertion {
                        TestAssertion::MotorSpeedReached(_) => assertion_currently_passes(
                            assertion,
                            uart_text,
                            &rtt_text,
                            &itm_text,
                            ctx.machine,
                            &logic_watch_meta,
                        ),
                        _ => false,
                    };
                    if milestone_observed {
                        assertion_latched[index] = true;
                    }
                }
                cached_all_pass = ctx.assertions.iter().enumerate().all(|(index, assertion)| {
                    matches!(
                        assertion,
                        TestAssertion::ExpectedStopReason(_)
                            | TestAssertion::FirmwareExit(_)
                            | TestAssertion::ResourceBudget(_)
                            | TestAssertion::FidelityClean(_)
                            | TestAssertion::PeripheralLog(_)
                            | TestAssertion::CanBridge(_)
                    ) || (matches!(assertion, TestAssertion::MotorSpeedReached(_))
                        && assertion_latched[index])
                        || matches!(assertion, TestAssertion::ShutdownLatency(a)
                        if shutdown_latency_passes(
                            &a.shutdown_latency,
                            &stimulus_cycles,
                            &uart_milestone_cycles,
                        ))
                        || assertion_currently_passes(
                            assertion,
                            uart_text,
                            &rtt_text,
                            &itm_text,
                            ctx.machine,
                            &logic_watch_meta,
                        )
                });
            }
            let all_pass = cached_all_pass;
            if all_pass {
                // Latch the first all-pass step, but not before the absolute
                // minimum-steps floor: assertions that satisfy trivially early
                // (e.g. a token already present at reset) don't short-circuit
                // the run before real execution has happened.
                // Nor while a scheduled input is still pending: stopping here
                // would leave it unfired, and a proof that depends on it
                // (stimulus-then-marker) could never pass.
                if assertions_first_passed_at.is_none()
                    && step >= ctx.resolved_limits.stop_when_assertions_pass_min_steps
                    && pending_stimuli.iter().all(|(_, fired)| *fired)
                    && pending_uart_injections.iter().all(|(_, fired)| *fired)
                {
                    assertions_first_passed_at = Some(step);
                    // Settle is "N more instructions" (print-then-bkpt). Leave
                    // idle-ff on and a parked WFI never retires those N steps
                    // — it skips to the next RTC overflow instead (~512 s on
                    // nRF52840). Interpreting WFI for the window is cheap and
                    // keeps the crash-during-settle contract.
                    ctx.machine.config.idle_fast_forward_enabled = false;
                }
            } else {
                // A regression means the pass was not durable — restart the
                // settling window from scratch.
                assertions_first_passed_at = None;
            }
            if let Some(first) = assertions_first_passed_at {
                if step.saturating_sub(first)
                    >= ctx.resolved_limits.stop_when_assertions_pass_settle_steps
                {
                    stop_reason = StopReason::AssertionsPassed;
                    break;
                }
            }
        }
    }

    // Every result uses the clock that enforced max_cycles and drove stimuli,
    // peripheral time and stop_reason_details. The per-step observer counts
    // instruction costs (for example two for Thumb32), which can differ from
    // machine time and would make an otherwise bounded run appear over budget.
    // Mirror after the LAST batch, before resource assertions and artifacts.
    ctx.metrics.set_cycles(ctx.machine.total_cycles);
    // Observer-free paths also need their retired-instruction total mirrored.
    if ctx.jit_eligible || ctx.counter_metrics || ctx.machine_metrics {
        ctx.metrics.set_instructions(steps_executed);
    }

    // Opt-in JIT non-vacuity / diagnostic: prove hot blocks actually compiled
    // and ran on this oracle run (LABWIRED_JIT_STATS=1). `jit_engine_stats` is a
    // feature-agnostic Cpu-trait accessor: `Some(..)` only in a `jit-core` build
    // whose JIT engine was created, `None` otherwise (interpreter-only).
    if ctx.jit_eligible && std::env::var("LABWIRED_JIT_STATS").is_ok() {
        match ctx.machine.cpu.jit_engine_stats() {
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

    // How much of this run's device time the CPU spent parked and skipped
    // rather than interpreted. Printed whenever it is non-zero so a hosted run
    // can be shown to have actually fast-forwarded — the failure mode this
    // guards is a build or a run path where the flag is on and the skip is
    // clamped to nothing, which is indistinguishable from working unless the
    // number is visible. `steps_executed + skipped == machine.total_cycles`.
    if ctx.machine.idle_fast_forward_cycles_skipped > 0 {
        crate::log_ts::eventln!(
            "labwired-cli test: idle_ff skipped {} of {} device cycles ({} interpreted)",
            ctx.machine.idle_fast_forward_cycles_skipped,
            ctx.machine.total_cycles,
            ctx.machine
                .total_cycles
                .saturating_sub(ctx.machine.idle_fast_forward_cycles_skipped)
        );
    }

    let uart_text = {
        let bytes = ctx.uart_tx.lock().map(|g| g.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).to_string()
    };
    // The dedicated RTT stream, drained from the sink the runner attached.
    // Gated on `has_rtt_assertions` for the same reason as the in-loop read:
    // no `rtt_contains`, no reason to copy a possibly large buffer.
    let rtt_text = if has_rtt_assertions {
        let bytes = ctx.rtt_tx.lock().map(|g| g.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).to_string()
    } else {
        String::new()
    };
    let itm_text = if has_itm_assertions {
        let bytes = ctx.itm_tx.lock().map(|g| g.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).to_string()
    } else {
        String::new()
    };

    // Read the fidelity report before anything below touches the bus: a
    // `memory_value` read of an unmapped address would add a gap the
    // firmware did not cause.
    let fidelity_report = labwired_core::fidelity::report();

    // Finalize main-stack report before assertion evaluation so
    // `resource_budget` can compare against high-water / footprint.
    // Snapshot bus access counts before paint scan / memory assertions pollute
    // the run-lifetime counters.
    let (memory_reads, memory_writes, peripheral_accesses) = ctx.machine.bus.access_counts();
    let top_pcs = resource_report::top_pc_samples(&pc_hist, resource_report::PC_SAMPLE_TOP_N);
    let pc_samples = resource_report::resolve_pc_sample_symbols(&top_pcs, ctx.firmware_path);
    let execution_metrics = artifacts::ExecutionMetrics {
        cycles: ctx.metrics.get_cycles(),
        instructions: ctx.metrics.get_instructions(),
        steps_executed,
        memory_reads,
        memory_writes,
        peripheral_accesses,
        exceptions: exception_count,
        pc_samples,
        stalled_poll: (stop_reason == StopReason::MaxSteps)
            .then(|| stalled_poll(ctx.machine))
            .flatten(),
        stalled_null_read: (stop_reason == StopReason::MaxSteps)
            .then(|| stalled_null_read(ctx.machine))
            .flatten(),
    };

    let memory = if let Some(session) = paint_session {
        let final_sp = resource_report::arm_sp(&ctx.machine.cpu);
        resource_report::finalize_paint_report(&ctx.machine.bus, final_sp, session)
    } else {
        memory_pre
    };

    let mut assertion_results = Vec::new();
    let mut all_passed = true;
    let mut expected_stop_reason_matched = false;

    for (assertion_index, assertion) in ctx.assertions.iter().enumerate() {
        let (passed, evidence) = match assertion {
            TestAssertion::UartContains(_)
            | TestAssertion::UartRegex(_)
            | TestAssertion::UartOrdered(_)
            | TestAssertion::RttContains(_)
            | TestAssertion::SemihostingContains(_)
            | TestAssertion::ItmContains(_)
            | TestAssertion::MotorState(_)
            | TestAssertion::MqttFabric(_)
            | TestAssertion::GpioEdges(_) => (
                assertion_currently_passes(
                    assertion,
                    &uart_text,
                    &rtt_text,
                    &itm_text,
                    ctx.machine,
                    &logic_watch_meta,
                ),
                None,
            ),
            TestAssertion::MotorSpeedReached(_) => (
                assertion_latched[assertion_index]
                    || assertion_currently_passes(
                        assertion,
                        &uart_text,
                        &rtt_text,
                        &itm_text,
                        ctx.machine,
                        &logic_watch_meta,
                    ),
                None,
            ),
            TestAssertion::ShutdownLatency(a) => {
                let passed = shutdown_latency_passes(
                    &a.shutdown_latency,
                    &stimulus_cycles,
                    &uart_milestone_cycles,
                );
                let evidence = shutdown_latency_cycles(
                    &a.shutdown_latency,
                    &stimulus_cycles,
                    &uart_milestone_cycles,
                )
                .map(|(stimulus_cycle, token_cycle, latency_cycles)| {
                    AssertionEvidence::ShutdownLatency {
                        stimulus_cycle,
                        token_cycle,
                        latency_cycles,
                        configured_max_cycles: a.shutdown_latency.max_cycles,
                    }
                });
                (passed, evidence)
            }
            TestAssertion::ExpectedStopReason(a) => (a.expected_stop_reason == stop_reason, None),
            // Passes only if the FIRMWARE ended the run with exactly this code.
            // A timeout, halt or fault leaves `firmware_exit_code` None, so a
            // run that never reached its own success path fails rather than
            // passing by silence.
            TestAssertion::FirmwareExit(a) => (firmware_exit_code == Some(a.firmware_exit), None),
            TestAssertion::MemoryValue(a) => {
                // `size` is the value width. Accept either bytes (1/2/4) or
                // bits (8/16/32) — both name the same u8/u16/u32 reads — so a
                // natural "4 bytes" guess for a u32 RAM word works as well as
                // the historical bit-width form. Defaults to a 32-bit (u32) word.
                let size = a.memory_value.size.unwrap_or(32);
                let result = match size {
                    1 | 8 => ctx
                        .machine
                        .bus
                        .read_u8(a.memory_value.address)
                        .map(|v| v as u32),
                    2 | 16 => ctx
                        .machine
                        .bus
                        .read_u16(a.memory_value.address)
                        .map(|v| v as u32),
                    4 | 32 => ctx.machine.bus.read_u32(a.memory_value.address),
                    _ => {
                        error!(
                            "Unsupported memory assertion size: {} — use 1/2/4 (bytes) or 8/16/32 (bits)",
                            size
                        );
                        Err(labwired_core::SimulationError::Other("Invalid size".into()))
                    }
                };

                let passed = match result {
                    Ok(val) => {
                        let mask = a.memory_value.mask.unwrap_or(0xFFFFFFFF) as u32;
                        let expected = a.memory_value.expected_value as u32;
                        let matched = (val & mask) == (expected & mask);
                        if !matched {
                            error!(
                                "Memory assertion failed at {:#x} (size {}): expected {:#x}, got {:#x} (mask {:#x})",
                                a.memory_value.address, size, expected, val, mask
                            );
                        }
                        matched
                    }
                    Err(e) => {
                        error!(
                            "Memory assertion failed to read address {:#x} (size {}): {}",
                            a.memory_value.address, size, e
                        );
                        false
                    }
                };
                (passed, None)
            }
            TestAssertion::UdsTester(a) => {
                let passed =
                    match evaluate_uds_tester(&ctx.machine.bus.can_uds_testers, &a.uds_tester) {
                        Ok(()) => true,
                        Err(msg) => {
                            error!("Assertion failed: {}", msg);
                            false
                        }
                    };
                (passed, None)
            }
            // The measurement itself carries the diagnosis (which region, how
            // much ink, what was required), so it is logged rather than
            // reduced to a bare `false`.
            TestAssertion::DisplayRegion(a) => {
                let passed = match evaluate_display_region(ctx.machine, &a.display_region) {
                    Ok(()) => true,
                    Err(msg) => {
                        error!("Assertion failed: {}", msg);
                        false
                    }
                };
                (passed, None)
            }
            TestAssertion::ResourceBudget(a) => {
                evaluate_resource_budget(&a.resource_budget, footprint.as_ref(), Some(&memory))
            }
            TestAssertion::FidelityClean(a) => {
                let passed = match evaluate_fidelity_clean(a.fidelity_clean, &fidelity_report) {
                    Ok(()) => true,
                    Err(msg) => {
                        error!("Assertion failed: {}", msg);
                        false
                    }
                };
                (passed, None)
            }
            TestAssertion::CanBridge(a) => {
                let passed = match evaluate_can_bridge(&ctx.machine.bus, &a.can_bridge) {
                    Ok(()) => true,
                    Err(msg) => {
                        error!("Assertion failed: {}", msg);
                        false
                    }
                };
                (passed, None)
            }
            TestAssertion::PeripheralLog(a) => {
                let passed = match evaluate_peripheral_log(&ctx.machine.bus, &a.peripheral_log) {
                    Ok(()) => true,
                    Err(msg) => {
                        error!("Assertion failed: {}", msg);
                        false
                    }
                };
                (passed, None)
            }
        };

        if matches!(assertion, TestAssertion::ExpectedStopReason(_)) && passed {
            expected_stop_reason_matched = true;
        }

        if !passed {
            all_passed = false;
            let captured_len = if matches!(assertion, TestAssertion::ItmContains(_)) {
                itm_text.len()
            } else if matches!(assertion, TestAssertion::RttContains(_)) {
                rtt_text.len()
            } else if matches!(assertion, TestAssertion::SemihostingContains(_)) {
                ctx.machine.bus.semihost_bytes_appended() as usize
            } else {
                uart_text.len()
            };
            error!(
                "Assertion failed: {:?} (captured len={})",
                assertion, captured_len
            );
        }

        assertion_results.push(AssertionResult {
            assertion: assertion.clone(),
            passed,
            evidence,
        });
    }

    let stop_requires_assertion = matches!(
        stop_reason,
        StopReason::WallTime | StopReason::MaxUartBytes | StopReason::NoProgress
    );

    // Any `after_cycles` stimulus whose threshold the run never reached also
    // proved nothing about that input, so it is recorded rather than dropped.
    // Unlike a rejection this is NOT fatal: a run can legitimately stop early
    // (`stop_when_assertions_pass`) with a later rung of a stimulus ladder
    // unfired, and failing those would flip existing green runs red on a pacing
    // judgement call. It is reported so the reader can see it.
    {
        let end_cycle = ctx.machine.total_cycles;
        for (s, fired) in &pending_stimuli {
            if *fired {
                continue;
            }
            let threshold = match s.trigger {
                labwired_config::FaultTrigger::AfterCycles { cycles } => cycles,
                _ => continue,
            };
            let outcome = StimulusOutcome::new(
                s,
                artifacts::STIMULUS_NOT_REACHED,
                end_cycle,
                Some(format!(
                    "never fired: the run ended at cycle {end_cycle}, before the after_cycles \
                     threshold {threshold}"
                )),
            );
            error!(
                "stimulus '{}' = {} never fired: the run ended at cycle {end_cycle}, before its \
                 after_cycles threshold {threshold}",
                outcome.channel, outcome.value
            );
            stimulus_outcomes.push(outcome);
        }
    }

    // A stimulus the engine REFUSED never reached the device, so nothing the
    // run observed can be attributed to it — a "pass" here would be a run that
    // proved nothing, which is the single most expensive failure mode in this
    // codebase. It is therefore an invalid run, not a firmware verdict:
    // `status: "error"` + `EXIT_CONFIG_ERROR`, exactly like the `uart_injection`
    // peripheral-not-found gate above, which is the same class of failure
    // (declared input never delivered) and already hard-fails.
    let stimuli_rejected = stimulus_outcomes.iter().filter(|o| o.is_rejected()).count();
    if stimuli_rejected > 0 {
        error!(
            "{stimuli_rejected} stimulus/ctx.stimuli could not be applied; the run is invalid \
             (nothing it observed can be attributed to them)"
        );
    }

    // `rejected` dominates the other verdicts on purpose: a "fail" produced by a
    // run whose inputs were never delivered is not a trustworthy fail either.
    // A firmware that declared its own failure fails the run, whether or not
    // the script asserted anything. Without this a run with no assertions would
    // report `status: "pass"` for firmware that explicitly said `EXIT 5` — the
    // proved-nothing failure mode again, and the worse for being self-inflicted:
    // the run has an unambiguous verdict from the firmware itself and would be
    // ignoring it. `None` (a bare `STOP`, or any non-simctl stop) is not a
    // failure claim and does not trigger this.
    let firmware_declared_failure = firmware_exit_code.is_some_and(|code| code != 0);
    if firmware_declared_failure {
        error!(
            "firmware ended the run with a non-zero exit code ({}); the run fails",
            firmware_exit_code.unwrap_or_default()
        );
    }

    // Finalise runtime-observed fault outcomes (e.g. missing_clock fires only
    // when the firmware actually accessed the unclocked peripheral) and enforce
    // the require_fault_fired gate: a fault that never took effect makes the run
    // invalid, not a firmware pass.
    //
    // This must happen BEFORE the verdict, not after it. It used to sit thirty
    // lines below, which is precisely why `fault_gate_failed` could only reach
    // the exit code and never the `status` — the artifact certified a pass for
    // a run the exit code called invalid. See `crate::verdict`.
    labwired_cli::faults::finalize_fault_evidence(
        &ctx.machine.bus,
        ctx.faults,
        &mut ctx.fault_evidence,
    );
    let fault_gate_failed = ctx.require_fault_fired && ctx.fault_evidence.iter().any(|e| !e.fired);
    if fault_gate_failed {
        let n = ctx.fault_evidence.iter().filter(|e| !e.fired).count();
        error!("ctx.require_fault_fired: {n} fault(s) did not fire; run is invalid");
    }

    // THE verdict. One decision, from which both `status` and the exit code are
    // read below — they cannot disagree because there is nothing left to
    // disagree with. Do not reintroduce a second chain here.
    let verdict = crate::verdict::RunFacts {
        model_inconclusive: false,
        stimuli_rejected: stimuli_rejected > 0,
        uart_injections_rejected: !uart_injection_errors.is_empty(),
        firmware_declared_failure,
        assertions_failed: !all_passed,
        fault_gate_failed,
        unexpected_safety_stop: stop_requires_assertion && !expected_stop_reason_matched,
        unrescued_runtime_error: sim_error_happened && !expected_stop_reason_matched,
    }
    .verdict();

    let duration = start.elapsed();
    let uart_bytes = ctx.uart_tx.lock().map(|g| g.len() as u64).unwrap_or(0);
    let stop_reason_details = crate::report::build_stop_reason_details(
        &stop_reason,
        ctx.resolved_limits,
        steps_executed,
        // The clock `max_cycles` is checked against, so a `max_cycles` stop
        // reports the observation that crossed it.
        ctx.machine.total_cycles,
        uart_bytes,
        stuck_counter,
        duration,
        0, // vcd_bytes - will be updated below
    );
    // Final-state universal inspect block (summary mode by default: decoded
    // registers + artifact metadata, with optional bounded byte payloads).
    // This is the agent-facing oracle payload — after a run the caller sees the decoded
    // final register state and which artifacts exist.
    let mut inspect_block = ctx.machine.inspect(
        None,
        &labwired_core::inspect::InspectOpts {
            include_bytes: ctx.args.inspect_bytes_max > 0,
            peripheral: None,
        },
    );
    crate::inspect_export::bound_inspect_bytes(
        &mut inspect_block,
        ctx.args.inspect_bytes_max as usize,
    );

    // Drain the deterministic logic-analyzer edge capture for THIS run and shape
    // it into the shared per-channel series form. The run loop has been draining the
    // ring into `logic_accumulator`; `dropped` (surfaced in the block) is non-zero
    // only if a channel overflowed its own budget (or the ring between drains), which the oracle treats as fail-loud. This is the
    // SAME `logic_read_edges` drain the wasm `read_logic_edges` accessor uses, so
    // the CLI `result.json` edges and the browser edges are edge-for-edge equal.
    let (logic_edges, gpio_pins) = if logic_capture_armed {
        let now_cycle = ctx.machine.logic_now_cycle();
        let tail = ctx.machine.logic_read_edges(logic_accumulator.cursor());
        logic_accumulator.absorb(tail);
        let batch = logic_accumulator.finish();
        let mut result = labwired_core::logic_capture::build_logic_edges_result(
            &logic_watch_meta,
            &batch,
            now_cycle,
        );
        // The four-state (`0`/`1`/`z`/`x`) lane rides along as extra fields on
        // each channel whose pad model reports drive; `transitions` is the
        // unchanged boolean trace.
        let states = ctx.machine.logic_read_states(0);
        let initial_states = ctx.machine.logic_initial_states().to_vec();
        labwired_core::logic_capture::attach_logic_states(&mut result, &initial_states, &states);
        // Exact per-pad totals include transitions evicted from the retained window.
        labwired_core::logic_capture::attach_logic_edge_counts(
            &mut result,
            ctx.machine.logic_channel_edge_counts(),
        );
        // End-of-run per-pad state through the chip-agnostic GPIO accessors,
        // so an agent reads `gpio_pins` instead of raw per-family registers.
        let pins =
            labwired_core::logic_capture::collect_gpio_pins(&ctx.machine.bus, &logic_watch_meta);
        labwired_core::logic_capture::attach_logic_routing(&mut result, &pins);
        (Some(result), Some(pins))
    } else {
        (None, None)
    };

    export_analog_trace_if_requested(&ctx.args.analog_trace, ctx.machine);

    // A loop exit between an advance and its observation must not lose the
    // last bytes' stamps.
    if let Ok(g) = ctx.uart_tx.lock() {
        uart_lines.observe(&g, ctx.machine.total_cycles);
    }

    // ── THE VERDICT ──────────────────────────────────────────────────────────
    //
    // `labwired test` is the deterministic gate, and until now a PASSING run
    // said nothing at all about what it had verified: failures went out through
    // `error!`, passes were silent, and the only machine-readable answer lived
    // in `result.json` / JUnit. A human running the gate in a terminal saw the
    // firmware's own UART output and had to infer the verdict from `$?`.
    //
    // One line, on STDERR. That is deliberate and it is what makes this safe to
    // print unconditionally: firmware UART echo and the `--json` agent payload
    // both go to stdout, so a human-facing line on stderr can never corrupt a
    // piped capture or a JSON parse. No new parameter threaded through this
    // already twenty-argument signature to decide whether to speak.
    {
        let checked = assertion_results.len();
        let passed = assertion_results.iter().filter(|a| a.passed).count();
        let label = verdict.banner_label();
        // The SCRIPT, not the system manifest: nearly every board ships its
        // manifest as `system.yaml`, so naming that would print the same
        // uninformative "system" for every board in the repo. The script stem
        // is what the caller actually typed and what a CI log needs to
        // identify. Firmware stem is the fallback for a scriptless run.
        let subject = ctx
            .args
            .script
            .file_stem()
            .or_else(|| ctx.firmware_path.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "run".to_string());
        crate::log_ts::eventln!(
            "{label}  {passed}/{checked} checks · {subject} · {steps_executed} steps · {:.2}s",
            duration.as_secs_f64()
        );
    }

    // Why and where the firmware faulted, if it did. Same stderr rule as the
    // banner above. `write_outputs` puts the same verdict in `result.json`.
    if let Some(v) = crate::fault_report::fault_verdict(
        &ctx.machine.cpu,
        Some(ctx.firmware_bytes),
        ctx.machine.bus.memory_policy_report().as_ref(),
    ) {
        crate::fault_report::eprint(&v);
    }

    let semihost_bytes = if ctx.semihost_capture {
        ctx.machine.bus.semihost_captured()
    } else {
        Vec::new()
    };
    let semihost_status = ctx
        .semihost_capture
        .then(|| crate::artifacts::SemihostReport {
            observable: ctx.machine.cpu.supports_semihosting(),
            bytes_drained: ctx.machine.bus.semihost_bytes_appended(),
        });
    let (virtual_time_ns, host_time_ns) =
        crate::log_ts::result_times(ctx.machine.total_cycles, ctx.machine.bus.cpu_hz, duration);
    write_outputs(
        ctx.args,
        verdict,
        steps_executed,
        ctx.metrics,
        stop_reason.clone(),
        stop_reason_details,
        firmware_exit_code,
        ctx.resolved_limits.clone(),
        assertion_results,
        ctx.provenance_firmware_bytes,
        ctx.uart_tx,
        ctx.rtt_tx,
        // `None` when no RTT model was attached (the paths that never enable
        // it), so `result.json`'s `rtt` block stays absent rather than fake.
        ctx.machine.bus.segger_rtt_status(),
        &semihost_bytes,
        semihost_status,
        ctx.itm_tx,
        // Absent unless `--itm` or `itm_contains` asked for the stream.
        // `observable` is false when the target has no ITM peripheral.
        ctx.itm_enabled.then(|| crate::artifacts::ItmStatus {
            observable: ctx.machine.bus.itm_installed(),
            bytes_drained: ctx.machine.bus.itm_bytes_emitted(),
        }),
        &ctx.machine.cpu,
        ctx.firmware_path,
        ctx.system_path,
        duration,
        &trace_observer,
        &coverage_observer,
        &ctx.fault_evidence,
        Some(inspect_block),
        logic_edges,
        gpio_pins,
        uart_lines.finish(),
        crate::i2c_trace::i2c_trace_summary(
            &ctx.machine.bus.bus_trace_snapshot(),
            ctx.machine.bus.bus_trace_evicted(),
        ),
        ctx.machine.bus.motor_snapshots(),
        ctx.machine
            .analog_series()
            .filter(|series| !series.channels.is_empty()),
        stimulus_outcomes,
        &uart_injection_errors,
        footprint,
        Some(memory),
        ctx.machine.bus.memory_policy_report(),
        virtual_time_ns,
        host_time_ns,
        Some(execution_metrics),
        ctx.machine
            .bus
            .can_bridges
            .iter()
            .filter_map(|b| {
                ctx.machine
                    .bus
                    .can_bridge_report(&b.id)
                    .map(|r| (r, b.recording().clone()))
            })
            .collect(),
        ctx.machine.bus.uds_evidence(),
    );

    // The same `verdict` the artifact above was written from. Not a second
    // chain — that is the whole point of `crate::verdict`.
    verdict.exit_code()
}

/// Back-to-back accesses to one register before a run that ran out of budget
/// counts as stalled on it. A status-flag wait loop retires a handful of
/// instructions per poll, so a few thousand polls is well under a millisecond
/// of simulated time, while ordinary driver code (a UART print, an I2C byte)
/// touches a register at most a few dozen times in a row.
const STALL_MIN_ACCESSES: u64 = 4096;

/// The register the firmware was polling when the step budget ran out, if the
/// run ended in such a poll: the streak is long and its latest access falls in
/// the last 1% of the run.
fn stalled_poll<C: labwired_core::Cpu>(
    machine: &labwired_core::Machine<C>,
) -> Option<artifacts::StalledPoll> {
    let bus = &machine.bus;
    let (peripheral, offset, accesses, last_cycle) = bus.mmio_poll_streak()?;
    // The streak is stamped with the bus's own cycle counter, so "now" must
    // come from the same counter.
    let end_cycle = bus.current_cycle;
    let recent = end_cycle.saturating_sub(last_cycle) <= (end_cycle / 100).max(100_000);
    if accesses < STALL_MIN_ACCESSES || !recent {
        return None;
    }
    let clock_gated = bus.peripheral_clocked(&peripheral) == Some(false);
    // Name the register from the model (or its debug schema): "spi1 register
    // 0x08" sends the reader to the reference manual, "SR with TXE=0" does not.
    let opts = labwired_core::inspect::InspectOpts::default();
    let view = machine
        .inspect(Some(&peripheral), &opts)
        .peripherals
        .into_iter()
        .find(|p| p.name == peripheral)
        .and_then(|p| p.registers.into_iter().find(|r| r.offset == offset));
    let register = view.as_ref().map(|r| r.name.clone());
    let value = view.as_ref().and_then(|r| r.value);
    let detail = view.as_ref().map(|r| {
        let reg = format!("{peripheral} {} (0x{offset:02x})", r.name);
        // One-bit flags only: those are what a wait loop tests.
        let flags = r
            .fields
            .iter()
            .filter(|f| f.bits[0] == f.bits[1])
            .map(|f| format!("{}={}", f.name, f.value))
            .collect::<Vec<_>>()
            .join(" ");
        let seen = if clock_gated {
            format!(
                "{reg} reads 0x00000000 because {peripheral} is clock-gated (its RCC enable \
                 bit is clear), so no status flag in it can ever set"
            )
        } else {
            match r.value {
                Some(v) => format!("{reg} reads 0x{v:08x}"),
                None => reg,
            }
        };
        if flags.is_empty() || clock_gated {
            seen
        } else {
            format!("{seen}: {flags}")
        }
    });
    Some(artifacts::StalledPoll {
        peripheral,
        offset,
        accesses,
        register,
        value,
        clock_gated,
        detail,
    })
}

/// Loads below this address in a stalled loop are reads through a NULL
/// pointer: a peripheral register block is at most a few hundred bytes, and
/// no firmware polls its own vector table.
const NULL_PAGE: u64 = 0x400;

/// The NULL-pointer read the core is parked on, if the run ended in a loop
/// that is a fixed point and loads from the first [`NULL_PAGE`] bytes.
fn stalled_null_read<C: labwired_core::Cpu>(
    machine: &mut labwired_core::Machine<C>,
) -> Option<artifacts::StalledNullRead> {
    let loads = machine.cpu.stalled_loop_loads(&machine.bus)?;
    let address = loads.into_iter().find(|&a| a < NULL_PAGE)?;
    let pc = machine.cpu.get_pc();
    Some(artifacts::StalledNullRead {
        pc: format!("0x{pc:08x}"),
        address: format!("0x{address:08x}"),
        detail: format!(
            "the firmware is parked in a loop at PC 0x{pc:08x} that reads 0x{address:08x}, \
             i.e. NULL + 0x{address:02x}: a driver handle whose peripheral pointer was never \
             set (its init returned early or never ran), so the status bit it waits on can \
             never change"
        ),
    })
}

/// Liveness beacon for a supervising process (`--heartbeat-file`).
///
/// The first tick writes at once, so the supervisor can tell "the loop never
/// started" from "the loop is slow". After that the clock is read only once the
/// run has advanced 64Ki steps or 1Mi cycles since the last read, and the file
/// is rewritten at most once a second: in single-step mode that is one clock
/// read per ~10 ms, and in the wide idle-skip batches every iteration is
/// already past the threshold. Absent a path, `tick` is one `Option` test.
struct Heartbeat {
    path: Option<std::path::PathBuf>,
    checked_steps: u64,
    checked_cycles: u64,
    last_write: Option<std::time::Instant>,
}

impl Heartbeat {
    const STEP_STRIDE: u64 = 1 << 16;
    const CYCLE_STRIDE: u64 = 1 << 20;

    fn new(path: Option<std::path::PathBuf>) -> Self {
        Self {
            path,
            checked_steps: 0,
            checked_cycles: 0,
            last_write: None,
        }
    }

    #[inline]
    fn tick(&mut self, steps: u64, cycles: u64) {
        if self.path.is_none() {
            return;
        }
        if self.last_write.is_some()
            && steps.wrapping_sub(self.checked_steps) < Self::STEP_STRIDE
            && cycles.wrapping_sub(self.checked_cycles) < Self::CYCLE_STRIDE
        {
            return;
        }
        self.checked_steps = steps;
        self.checked_cycles = cycles;
        let now = std::time::Instant::now();
        if self
            .last_write
            .is_some_and(|t| now.duration_since(t).as_millis() < 1000)
        {
            return;
        }
        self.last_write = Some(now);
        self.write(steps, cycles);
    }

    #[cold]
    fn write(&self, steps: u64, cycles: u64) {
        let Some(path) = &self.path else { return };
        let tmp = path.with_extension("tmp");
        let body = format!("{{\"steps\":{steps},\"cycles\":{cycles}}}");
        // Best effort: a supervisor reading a stale file just sees no progress.
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}
