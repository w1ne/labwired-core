//! Owns CPU execution and post-execution lifecycle commits.

use crate::{Cpu, Machine, SimResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionMode {
    SingleDirect,
    RunBatch,
    RunDual,
}

#[derive(Clone, Copy)]
pub(crate) struct CoreProgress {
    pub primary_steps: u32,
    pub secondary_steps: u32,
    /// Clock cycles the primary core charged for this window, on a core whose
    /// `Cpu::instruction_cycles_are_time`; `None` everywhere else, where the
    /// window is worth one machine cycle per instruction.
    pub timed_cycles: Option<u64>,
    /// This window published and charged its cycles internally, one retired
    /// instruction at a time. The outer boundary must not charge them again.
    pub internally_committed_cycles: bool,
}

impl<C: Cpu> Machine<C> {
    /// Drive resident GPIO waveforms whose deadline fell inside the window
    /// just committed, and stamp a push-mode logic tap with that cycle.
    ///
    /// A bus with no resident devices and no push capture has nothing to do
    /// here. Returning before [`SystemBus::set_current_cycle`] keeps that
    /// publish off the single-step path: `plan_cpu_window` and the boundary
    /// commit both call this once per `Machine::step`, and the publish plus
    /// the empty-list walk was ~29 host instructions per AVR step. The
    /// instruction window and, when `event-scheduler` is on, the scheduler
    /// drain already publish the cycle. Callers that have devices still
    /// publish first so an edge is sampled at the committed cycle, not the
    /// pre-instruction one.
    #[inline]
    pub(crate) fn service_resident_edges_at_boundary(&mut self) {
        if self.bus.gpio_devices.is_empty() && !self.logic_capture.push_active() {
            return;
        }
        if self.logic_capture.push_active() {
            self.bus.logic_tap.set_clock(self.total_cycles);
        }
        // Armed push capture alone has nothing for the bus to service, and
        // publishing the cycle here would give a watched run a different bus
        // clock than an unwatched one.
        if self.bus.gpio_devices.is_empty() {
            return;
        }
        self.bus.set_current_cycle(self.total_cycles);
        self.bus.service_resident_scheduled_edges();
    }

    pub(crate) fn execute_cpu_window(
        &mut self,
        mode: ExecutionMode,
        window: crate::machine::CpuWindow,
    ) -> SimResult<CoreProgress> {
        let span = crate::profile::span();
        let progress = self.execute_cpu_window_inner(mode, window);
        crate::profile::record_cpu(span);
        progress
    }

    fn execute_cpu_window_inner(
        &mut self,
        mode: ExecutionMode,
        window: crate::machine::CpuWindow,
    ) -> SimResult<CoreProgress> {
        let count = window.steps;
        match mode {
            ExecutionMode::SingleDirect | ExecutionMode::RunDual => {
                debug_assert_eq!(count, 1);
                // Publish the cycle this instruction executes in BEFORE
                // charging it, so the bus clock says `batch_start` during the
                // instruction — the same convention the `RunBatch` arm below
                // uses (`batch_start + i` for instruction `i`, republished per
                // retired instruction by `step_batch`). Publishing the
                // post-increment count here made every lazily-clocked
                // peripheral read under `Machine::step` one cycle AHEAD of
                // the identical read under a batched `advance`: the ESP32-S3
                // SYSTIMER snapshot flips a 16 MHz tick on that cycle once
                // every ~15 reads, which was the 40M-step `esp_log`
                // timestamp divergence between the CLI's step and `--batched`
                // loops (`docs/performance/2026-09-18-xtensa-batched.md`).
                // The logic tap keeps the post-increment stamp: `step_batch`
                // bumps it BEFORE each instruction, so both arms stamp the
                // instruction's own cycle.
                self.bus.set_current_cycle(self.total_cycles);
                self.bus.bus_trace.set_cycle(self.total_cycles);
                self.total_cycles += 1;
                if self.logic_capture.push_active() {
                    self.bus.logic_tap.set_clock(self.total_cycles);
                }
            }
            ExecutionMode::RunBatch => {
                self.bus.set_current_cycle(self.total_cycles);
                self.bus.bus_trace.set_cycle(self.total_cycles);
                if self.logic_capture.push_active() {
                    self.bus.logic_tap.set_clock(self.total_cycles);
                }
                // Dual-core WAITI path (or any batch): step one-by-one when RTC
                // is present so a mid-batch SW_SYS_RST latches and stops the
                // window before more PRO instructions retire past the reset.
                // Otherwise use step_batch for throughput.
                let secondary_state = self.secondary_plan_state();
                let parked_secondary =
                    secondary_state == Some(crate::SecondaryExecutionState::ParkedIdle);
                let reset_held_secondary =
                    secondary_state == Some(crate::SecondaryExecutionState::ResetHeld);
                // A tick interval of one is an interrupt-visibility contract,
                // not a reason to throw away the CPU batch. Keep one planned
                // window for accounting/dispatch, but retire it instruction by
                // instruction so every peripheral tick can re-derive and
                // deliver IRQ levels before the next instruction.
                // A core whose step cycles are clock time (AVR) is read before
                // and after the window, not per instruction. Constant `false`
                // for every other concrete core, so this compiles away there.
                let clock_before = self
                    .cpu
                    .instruction_cycles_are_time()
                    .then(|| self.cpu.clock_cycles());
                // Only beside a DEFERRED secondary: beside a WAITI-parked one
                // the same batch moved a servo edge stamp by 776 cycles on the
                // four-servo lab, so that core keeps the per-cycle loop.
                if self.secondary_defer.is_some()
                    && count > 1
                    && self.config.peripheral_tick_interval.max(1) == 1
                    && self.observers.is_empty()
                    && !self.logic_capture.poll_active()
                    && self.bus.per_cycle_tick_is_trivial()
                {
                    return self.run_primary_beside_quiet_secondary(count);
                }
                if (parked_secondary || reset_held_secondary)
                    && self.config.peripheral_tick_interval.max(1) == 1
                {
                    let mut primary_steps = 0u32;
                    let mut secondary_steps = 0u32;
                    for _ in 0..count {
                        // Same pre-charge publication as the quantum-1 arm.
                        self.bus.set_current_cycle(self.total_cycles);
                        self.bus.bus_trace.set_cycle(self.total_cycles);
                        // Batch entry: the recorded PC is the batch-start PC (accepted granularity).
                        if self.bus.memory_policy.active() {
                            self.bus.memory_policy.note_pc(self.cpu.get_pc());
                        }
                        let retired =
                            self.cpu
                                .step_batch(&mut self.bus, &self.observers, &self.config, 1)?;
                        if retired == 0 {
                            break;
                        }
                        debug_assert_eq!(retired, 1);
                        self.total_cycles += u64::from(retired);
                        primary_steps += retired;

                        // A deferred secondary: this primary instruction may
                        // have changed what its loop reads or raised an
                        // interrupt it takes. Its lockstep steps before this
                        // cycle saw neither; its step in this cycle, after
                        // the primary's, sees both.
                        let mut defer_ended = false;
                        if self.secondary_defer.is_some()
                            && self
                                .cpu_secondary
                                .as_ref()
                                .is_some_and(|sec| sec.poll_loop_defer_changed(&self.bus))
                        {
                            self.end_secondary_defer(self.total_cycles - 1);
                            if let Some(sec) = self.cpu_secondary.as_mut() {
                                sec.step(&mut self.bus, &self.observers, &self.config)?;
                                secondary_steps += 1;
                            }
                            defer_ended = true;
                        }

                        // A reset-held APP CPU can be released by this primary
                        // instruction. Consume the request now, run APP once at
                        // the same boundary as the reference lockstep path, and
                        // end the coalesced window before another primary
                        // instruction can starve it.
                        self.release_secondary_cpu_if_requested();
                        let secondary_released = reset_held_secondary
                            && self.cpu_secondary.as_ref().is_some_and(|sec| {
                                sec.secondary_execution_state()
                                    != crate::SecondaryExecutionState::ResetHeld
                            });
                        // A parked secondary that wakes in this step (its
                        // interrupt arrived) runs from the next cycle on: end
                        // the window so the next one locksteps it. Left in this
                        // loop, which steps a secondary only while it is
                        // parked, it sat unstepped for the rest of the window,
                        // and the result depended on where an `advance` call
                        // happened to end.
                        let mut secondary_woke = false;
                        if let Some(sec) = self.cpu_secondary.as_mut() {
                            if sec.is_parked_idle() || secondary_released {
                                let was_parked = sec.is_parked_idle();
                                for obs in &self.observers {
                                    obs.on_core_switch(1);
                                }
                                if self.bus.memory_policy.active() {
                                    self.bus.memory_policy.note_pc(sec.get_pc());
                                }
                                let stepped =
                                    sec.step(&mut self.bus, &self.observers, &self.config);
                                for obs in &self.observers {
                                    obs.on_core_switch(0);
                                }
                                stepped?;
                                secondary_steps += retired;
                                secondary_woke = was_parked && !sec.is_parked_idle();
                            }
                        }
                        self.tick_peripherals_at_boundary();
                        #[cfg(feature = "event-scheduler")]
                        self.drain_scheduler_events();
                        if secondary_woke {
                            break;
                        }
                        if defer_ended || self.check_secondary_defer() {
                            break;
                        }
                        if self.rtc_cntl_reset_pending() {
                            break;
                        }
                        if secondary_released {
                            break;
                        }
                        // End the window at a poll-loop anchor so the idle
                        // skip can try it (`Cpu::poll_loop_anchor_ready`).
                        if self.config.idle_fast_forward_enabled
                            && self.cpu.poll_loop_anchor_ready()
                        {
                            break;
                        }
                    }
                    return Ok(CoreProgress {
                        primary_steps,
                        secondary_steps,
                        timed_cycles: None,
                        internally_committed_cycles: true,
                    });
                }
                let executed = if parked_secondary && self.rtc_cntl_index.is_some() {
                    let mut n = 0u32;
                    for _ in 0..count {
                        if self.bus.memory_policy.active() {
                            self.bus.memory_policy.note_pc(self.cpu.get_pc());
                        }
                        self.cpu
                            .step(&mut self.bus, &self.observers, &self.config)?;
                        n += 1;
                        if self.rtc_cntl_reset_pending() {
                            break;
                        }
                        if self.config.idle_fast_forward_enabled
                            && self.cpu.poll_loop_anchor_ready()
                        {
                            break;
                        }
                    }
                    n
                } else {
                    // Batch entry: the recorded PC is the batch-start PC (accepted granularity).
                    if self.bus.memory_policy.active() {
                        self.bus.memory_policy.note_pc(self.cpu.get_pc());
                    }
                    // See `Machine::exact_batch_boundaries`. Armed only for a
                    // batch that can span more than one cycle of tick work.
                    let exact = self.exact_batch_boundaries
                        && self.config.peripheral_tick_interval > 1
                        && !self.bus.batch_stop.armed();
                    if exact {
                        self.bus.batch_stop.arm(&[]);
                    }
                    let first =
                        self.cpu
                            .step_batch(&mut self.bus, &self.observers, &self.config, count);
                    if exact && first.is_err() {
                        self.bus.batch_stop.disarm();
                    }
                    let mut retired = first?;
                    // Finish the tick window. `count` was it divided by the
                    // LONGEST instruction, so a batch of cheaper ones stops
                    // short; left alone the leftover goes back to the planner,
                    // is divided again, and the widths decay (atmega328p:
                    // 23.68 where 512/4 is 128).
                    //
                    // Bounded on BOTH axes, which is what the first attempt
                    // missed: by the cycles left to the boundary, and by
                    // `max_steps` -- the window as every clause except the
                    // tick boundary would have sized it. Without the second,
                    // filling can overrun a scheduler deadline or a fuel
                    // limit, and it did: "asked for 200000 steps but retired
                    // 200020".
                    if let (Some(fill), Some(before)) = (window.fill, clock_before) {
                        let worst = u64::from(self.cpu.max_step_cycles().max(1));
                        // A batch a net pad push ended stays ended
                        // (`LogicTap::set_batch_stop_channels`).
                        while retired > 0
                            && retired < fill.max_steps
                            && !self.bus.logic_tap.batch_stop_hit()
                            && !self.bus.batch_stop.hit()
                        {
                            let spent = self.cpu.clock_cycles().saturating_sub(before);
                            let Some(left) =
                                fill.to_cycles.checked_sub(spent).filter(|l| *l >= worst)
                            else {
                                break;
                            };
                            let room = fill.max_steps - retired;
                            let more = u32::try_from((left / worst).max(1))
                                .unwrap_or(u32::MAX)
                                .min(room);
                            if more == 0 {
                                break;
                            }
                            // Batch entry: the recorded PC is the batch-start PC (accepted granularity).
                            if self.bus.memory_policy.active() {
                                self.bus.memory_policy.note_pc(self.cpu.get_pc());
                            }
                            let n = self.cpu.step_batch(
                                &mut self.bus,
                                &self.observers,
                                &self.config,
                                more,
                            )?;
                            if n == 0 {
                                break;
                            }
                            retired = retired.saturating_add(n);
                        }
                    }
                    if exact {
                        self.bus.batch_stop.disarm();
                    }
                    retired
                };
                if executed == 0 {
                    self.bus.set_current_cycle(self.total_cycles);
                    self.bus.bus_trace.set_cycle(self.total_cycles);
                    if self.logic_capture.push_active() {
                        self.bus.logic_tap.set_clock(self.total_cycles);
                    }
                }
                // Dual-core: primary batch while secondary is WAITI-parked.
                // Advance secondary CCOUNT for the window, then one real step so
                // a wake-capable IRQ (CCOMPARE / IPI latched mid-batch) can
                // unpark APP. Secondary still halted (pre-release) is never
                // batched here — plan keeps quantum 1 until APP is running.
                let mut secondary_steps = 0u32;
                if executed > 0 {
                    if let Some(sec) = self.cpu_secondary.as_mut() {
                        if sec.is_parked_idle() {
                            let ff = u64::from(executed.saturating_sub(1));
                            if ff > 0 {
                                sec.fast_forward_idle_cycles(ff);
                            }
                            if self.bus.memory_policy.active() {
                                self.bus.memory_policy.note_pc(sec.get_pc());
                            }
                            for obs in &self.observers {
                                obs.on_core_switch(1);
                            }
                            let stepped = sec.step(&mut self.bus, &self.observers, &self.config);
                            for obs in &self.observers {
                                obs.on_core_switch(0);
                            }
                            stepped?;
                            secondary_steps = executed;
                        }
                    }
                }
                return Ok(CoreProgress {
                    primary_steps: executed,
                    secondary_steps,
                    timed_cycles: clock_before
                        .map(|before| self.cpu.clock_cycles().saturating_sub(before)),
                    internally_committed_cycles: false,
                });
            }
        }

        if self.cpu_secondary.is_none() {
            let clock_before = self
                .cpu
                .instruction_cycles_are_time()
                .then(|| self.cpu.clock_cycles());
            let provisional = self.total_cycles;
            // Boundary-fresh PC: the entry PC of this single step.
            if self.bus.memory_policy.active() {
                self.bus.memory_policy.note_pc(self.cpu.get_pc());
            }
            let retired = self
                .cpu
                .step_retired(&mut self.bus, &self.observers, &self.config)?;
            if retired == 0 {
                // Undo the provisional single-instruction charge. Waiting and
                // exception entry alone do not advance the machine clock.
                self.total_cycles -= 1;
                self.bus.set_current_cycle(self.total_cycles);
                self.bus.bus_trace.set_cycle(self.total_cycles);
                if self.logic_capture.push_active() {
                    self.bus.logic_tap.set_clock(self.total_cycles);
                }
                return Ok(CoreProgress {
                    primary_steps: 0,
                    secondary_steps: 0,
                    timed_cycles: clock_before.map(|_| 0),
                    internally_committed_cycles: false,
                });
            }
            let timed_cycles =
                clock_before.map(|before| self.cpu.clock_cycles().saturating_sub(before));
            if let Some(taken) = timed_cycles {
                // One cycle was published before the step; the rest of what
                // the instruction took lands now.
                self.total_cycles += taken.saturating_sub(1);
                // Pad pushes made by a multi-cycle instruction were stamped
                // one cycle on; the poll reference sees them after the whole
                // instruction.
                if taken > 1 && self.logic_capture.push_active() {
                    self.bus
                        .logic_tap
                        .restamp_pending_from(0, provisional, self.total_cycles);
                }
            }
            return Ok(CoreProgress {
                primary_steps: retired,
                secondary_steps: 0,
                timed_cycles,
                internally_committed_cycles: false,
            });
        }

        if self.bus.memory_policy.active() {
            self.bus.memory_policy.note_pc(self.cpu.get_pc());
        }
        self.cpu
            .step(&mut self.bus, &self.observers, &self.config)?;
        self.release_secondary_cpu_if_requested();
        // On purpose after release: stamp boot PC, not reset PC.
        if let Some(sec) = self.cpu_secondary.as_mut() {
            if self.bus.memory_policy.active() {
                self.bus.memory_policy.note_pc(sec.get_pc());
            }
        }
        if let Err(error) =
            self.cpu_secondary
                .as_mut()
                .unwrap()
                .step(&mut self.bus, &self.observers, &self.config)
        {
            self.record_cpu_progress(1);
            return Err(error);
        }
        Ok(CoreProgress {
            primary_steps: 1,
            secondary_steps: 1,
            timed_cycles: None,
            internally_committed_cycles: false,
        })
    }

    /// The quantum-1 window beside a deferred secondary, as one primary batch
    /// instead of one instruction per tick.
    ///
    /// On a bus whose per-cycle tick does nothing (`per_cycle_tick_is_trivial`)
    /// and with the window already clamped to the next scheduler event, motor
    /// and resident-edge deadline and the secondary's own timer edge, the
    /// per-cycle tick, drain and secondary step change nothing until the
    /// primary touches a device or stores into a byte the deferred loop reads
    /// (`bus::BatchStop`). The batch ends right after that instruction, which
    /// is the window's last cycle; there the secondary catches up and steps
    /// if anything its loop depends on changed, and the tick and drain run,
    /// as the per-cycle loop does after the same instruction.
    fn run_primary_beside_quiet_secondary(&mut self, count: u32) -> SimResult<CoreProgress> {
        let mut watch = std::mem::take(&mut self.batch_watch_scratch);
        watch.clear();
        if let Some(sec) = self.cpu_secondary.as_ref() {
            sec.poll_loop_watch(&mut watch);
        }
        self.primary_batches_beside_deferred += 1;
        self.bus.batch_stop.arm(&watch);
        self.batch_watch_scratch = watch;
        self.bus.set_current_cycle(self.total_cycles);
        self.bus.bus_trace.set_cycle(self.total_cycles);
        if self.logic_capture.push_active() {
            self.bus.logic_tap.set_clock(self.total_cycles);
        }
        let retired = self
            .cpu
            .step_batch(&mut self.bus, &self.observers, &self.config, count);
        self.bus.batch_stop.disarm();
        let retired = retired?;
        if retired == 0 {
            return Ok(CoreProgress {
                primary_steps: 0,
                secondary_steps: 0,
                timed_cycles: None,
                internally_committed_cycles: true,
            });
        }
        self.total_cycles += u64::from(retired);
        let mut secondary_steps = 0u32;
        if self.secondary_defer.is_some() {
            let changed = self
                .cpu_secondary
                .as_ref()
                .is_some_and(|sec| sec.poll_loop_defer_changed(&self.bus));
            if changed {
                self.end_secondary_defer(self.total_cycles - 1);
                if let Some(sec) = self.cpu_secondary.as_mut() {
                    sec.step(&mut self.bus, &self.observers, &self.config)?;
                    secondary_steps = 1;
                }
            }
        }
        self.bus.set_current_cycle(self.total_cycles);
        self.bus.bus_trace.set_cycle(self.total_cycles);
        self.tick_peripherals_at_boundary();
        // Only reached on a walk-free bus, which needs the scheduler.
        #[cfg(feature = "event-scheduler")]
        self.drain_scheduler_events();
        self.check_secondary_defer();
        Ok(CoreProgress {
            primary_steps: retired,
            secondary_steps,
            timed_cycles: None,
            internally_committed_cycles: true,
        })
    }

    pub(crate) fn record_cpu_progress(&mut self, primary_steps: u32) {
        self.step_profile.cpu_instructions += u64::from(primary_steps);
        self.step_profile.cpu_batches += 1;
    }

    /// Release a reset-held secondary on either request: the reset-release
    /// edge (`APPCPU_RESET_RELEASED`, unless the frontend awaits an entry
    /// point) or an explicit entry point (`APPCPU_BOOT_ADDR`). Called after
    /// every primary instruction a reset-held window retires, so the release
    /// lands at the same instruction boundary whether the run is stepped or
    /// batched, and at the top of every `advance` iteration.
    pub(crate) fn release_secondary_cpu_if_requested(&mut self) {
        // Read before borrowing the CPU mutably.
        let boot_sp = self.secondary_boot_sp;
        // Drained either way so a stale edge cannot fire later.
        let reset_released =
            crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_RESET_RELEASED
                .with(|s| s.take())
                && !self.secondary_awaits_boot_addr;
        let Some(cpu1) = self.cpu_secondary.as_mut() else {
            return;
        };
        if reset_released {
            cpu1.unhalt();
        }
        if let Some(boot_addr) =
            crate::peripherals::esp_xtensa_common::rom_thunks::APPCPU_BOOT_ADDR.with(|s| s.take())
        {
            cpu1.set_pc(boot_addr);
            // Releasing a core means giving it a PC *and* a stack. Without the
            // SP the secondary starts at 0 and its first frame writes near
            // 0xFFFF_FF3C — a memory-access violation ~86k cycles in, which
            // reads like a firmware bug rather than a half-released core.
            // Runners used to set this themselves right after unhalting, which
            // is why one that drove the authoritative path got a core with no
            // stack.
            if let Some(sp) = boot_sp {
                cpu1.set_sp(sp);
            }
            cpu1.unhalt();
        }
    }

    pub(crate) fn commit_advance_boundary(
        &mut self,
        mode: ExecutionMode,
        _batch_start: u64,
        progress: CoreProgress,
        _run_window_active: bool,
    ) -> SimResult<()> {
        let internally_committed_per_cycle_batch =
            mode == ExecutionMode::RunBatch && progress.internally_committed_cycles;
        if mode == ExecutionMode::RunBatch && !internally_committed_per_cycle_batch {
            self.total_cycles += progress
                .timed_cycles
                .unwrap_or(u64::from(progress.primary_steps));
        }
        self.record_cpu_progress(progress.primary_steps);

        #[cfg(feature = "event-scheduler")]
        if mode == ExecutionMode::RunBatch {
            self.bus.set_current_cycle(_batch_start);
        }

        let logic_boundary = self.total_cycles;
        // A device access in this window may have woken the walk; its first
        // tick must already see one cycle, not the wide interval.
        self.sync_exact_window_with_walk();
        let tick_interval = u64::from(self.config.peripheral_tick_interval.max(1));
        if self
            .bus
            .next_motor_service_deadline_cycle()
            .is_some_and(|deadline| self.total_cycles >= deadline)
        {
            self.bus.set_current_cycle(self.total_cycles);
            self.bus.service_motor_models();
        }
        // Dual-core WAITI coalesced batch: primary advanced N cycles while APP
        // was parked; peripherals must advance by N, not by tick_interval once.
        // Detected via secondary_steps == primary_steps from the parked path.
        let coalesced_dual_idle = mode == ExecutionMode::RunBatch
            && progress.secondary_steps > 0
            && progress.primary_steps > 1;
        // Under exact boundaries every window ends where state can change (a
        // device access, a scheduler or interrupt deadline), so a tick at
        // every boundary is the tick interval 1 runs at that cycle.
        let exact_tick = self.exact_batch_boundaries && tick_interval > 1;
        let should_tick = if internally_committed_per_cycle_batch {
            false
        } else if coalesced_dual_idle || exact_tick {
            true
        } else if progress.timed_cycles.is_some() {
            // A timed core's window can end past a tick boundary (its last
            // instruction took several cycles), so tick on crossing one rather
            // than on landing exactly on it.
            self.total_cycles / tick_interval != _batch_start / tick_interval
        } else {
            self.total_cycles % tick_interval == 0
        };
        if should_tick {
            self.bus.set_current_cycle(self.total_cycles);
            let saved_m = self.config.peripheral_tick_interval;
            let saved_b = self.bus.config.peripheral_tick_interval;
            let saved_grid = self.bus.resident_tick_interval_override;
            if coalesced_dual_idle {
                self.bus.resident_tick_interval_override = Some(u64::from(saved_b.max(1)));
                let n = progress.primary_steps.max(1);
                self.config.peripheral_tick_interval = n;
                self.bus.config.peripheral_tick_interval = n;
            }
            self.tick_peripherals_at_boundary();
            if coalesced_dual_idle {
                self.config.peripheral_tick_interval = saved_m;
                self.bus.config.peripheral_tick_interval = saved_b;
                self.bus.resident_tick_interval_override = saved_grid;
            }
        }
        // Publish the committed cycle even with the scheduler feature off.
        // Waveforms advance after restoring the actual grid, never the elapsed
        // accounting interval used above.
        self.service_resident_edges_at_boundary();

        // Phase 2B.1 (issue #192): event-driven peripheral scheduler.
        // With the `event-scheduler` flag OFF this block compiles out
        // entirely and behaviour matches pre-2B `main`. With the flag ON
        // and no peripheral opted in (`uses_scheduler() == false` for
        // everyone) the drain is a no-op — the legacy `tick()` walk
        // above still drives every peripheral until each migrates.
        #[cfg(feature = "event-scheduler")]
        {
            self.bus.set_current_cycle(self.total_cycles);
            let scheduler_drain_needed = _run_window_active
                || !self.scheduler_bootstrapped
                || !self.bus.pending_schedule.is_empty()
                || self
                    .sched
                    .next_event_deadline()
                    .is_some_and(|deadline| deadline <= self.total_cycles);
            if scheduler_drain_needed {
                self.drain_scheduler_events();
            }
        }

        // Central I²C data-ready time drive (Option A): advance every attached
        // I²C slave's `advance_time_us` clock to the chip's authoritative
        // simulated-µs "now". Short-circuits (two field checks) on families with
        // no absolute-µs source or no opted-in controller, so it is free where
        // it does nothing and cannot alter any existing chip's behavior.
        self.advance_central_i2c_time();

        // RTC_CNTL software system reset (OPTIONS0 bit 31 / `SW_SYS_RST`).
        // The ESP32 BROM's `_rtc_trigger_sw_system_reset` writes this bit
        // and expects execution NOT to return from the store — on real
        // silicon the CPU restarts at the reset vector. We drain the
        // request between instructions so neither the CPU nor any
        // peripheral observes a half-applied state. Reset vector for the
        // ESP32 rev3 BROM `_ResetVector` is fixed at `0x4000_0400`; SP is
        // re-seeded to the top of DRAM the BROM uses (`0x3FFE_0000`),
        // matching the smoke-test cold-boot setup.
        let (rtc_sw_reset, rtc_deep_sleep_wake) = self.drain_rtc_cntl_requests();
        if rtc_sw_reset {
            self.cpu.set_pc(0x4000_0400);
            self.cpu.set_sp(0x3FFE_0000);
            tracing::debug!("RTC_CNTL SW_SYS_RST: CPU re-pointed at reset vector 0x40000400");
        }

        // RTC_CNTL deep-sleep wake-up (STATE0.SLEEP_EN with DG_WRAP_PD_EN and
        // the RTC timer armed). Same clean-boundary contract as SW_SYS_RST:
        // the store that started the sleep never returns on silicon.
        if rtc_deep_sleep_wake {
            self.reboot_esp32_from_deep_sleep()?;
        }

        // Cortex-M SCB system reset (AIRCR.SYSRESETREQ with the VECTKEY).
        // Firmware that asks for a reboot (e.g. a UDS ECUReset) writes
        // AIRCR and does not expect the store to return; on real silicon the
        // core restarts through the vector table. We drain the latch here, at
        // the same clean instruction boundary as RTC_CNTL — after the
        // AIRCR-writing store and any pending peripheral effects of this
        // instruction have been applied — then reuse the power-on reset
        // machinery so MSP/PC reload from vector[0]/vector[1] via the CPU
        // reset path. No-op on non-Cortex-M targets (no SCB on the bus).
        if self.drain_scb_reset_request() {
            // AIRCR.SYSRESETREQ is self-clearing across the reset. Clear the
            // modeled readback bit too so later boundaries do not retrigger it.
            if let Some(index) = self.scb_index {
                // The SCB ignores a write without VECTKEY, so a plain 0
                // would leave SYSRESETREQ set in the readback.
                self.bus.peripherals[index]
                    .dev
                    .write_u32(0x0c, 0x05FA_0000)?;
            }
            self.reset_core_system_state();
            self.reset()?;
            self.record_peripheral_reset_cause(crate::PeripheralResetCause::System);
            self.system_reset_peripherals();
            // An emulated SoftDevice restarts with the chip (crate::sd_hle).
            if let Some(slot) = self.sd_hle.as_mut() {
                slot.sd.reset();
            }
            tracing::debug!("SCB SYSRESETREQ: CPU rebooted through vector table");
        }

        // Peripheral-requested CPU reset (e.g. a watchdog time-out with reset
        // enabled). Same clean-boundary contract and the same reboot sequence
        // as SYSRESETREQ above; the requesting peripheral clears its own latch
        // inside `take_reset_request`. Short-circuits on an empty index list.
        if !self.reset_request_indices.is_empty() {
            let requests = self.drain_peripheral_reset_requests();
            if !requests.is_empty() {
                self.reset_core_system_state();
                self.reset()?;
                for cause in requests.into_iter().flatten() {
                    self.record_peripheral_reset_cause(cause);
                }
                self.system_reset_peripherals();
                if let Some(slot) = self.sd_hle.as_mut() {
                    slot.sd.reset();
                }
                tracing::debug!("peripheral reset request: CPU rebooted through vector table");
            }
        }

        // nRF52 NVMC erase drain (same clean-boundary contract as the SCB
        // reset above): ERASEPAGE/ERASEALL/ERASEUICR latched during this
        // instruction are applied here, so no observer sees a half-erased
        // page. Erase latency is not modelled (READY always reads 1).
        //
        // Uses the cached `nvmc_index` resolved at construction, exactly like
        // the SCB drain above. The previous form walked every peripheral and
        // downcast each one on EVERY boundary, on every chip — ~40 vtable
        // calls plus 40 `TypeId` compares per instruction hunting for an
        // nRF52 peripheral that cannot exist on, say, an ESP32-C3.
        {
            let op = self.nvmc_index.and_then(|idx| {
                let entry = self.bus.peripherals.get_mut(idx)?;
                // One trait call while nothing is latched, not a downcast.
                if !entry.dev.has_pending_op() {
                    return None;
                }
                entry
                    .dev
                    .as_any_mut()?
                    .downcast_mut::<crate::peripherals::nrf52::nvmc::Nrf52Nvmc>()
                    .and_then(|n| Some((n.take_pending_op()?, n.page_size())))
            });
            if let Some((op, page_size)) = op {
                use crate::peripherals::nrf52::nvmc::Nrf52NvmcOp;
                match op {
                    Nrf52NvmcOp::ErasePage(addr) => {
                        let page = addr & !(page_size - 1);
                        for a in page..page + page_size {
                            self.bus.flash.write_u8(a, 0xFF);
                        }
                        tracing::debug!(
                            "NVMC ERASEPAGE: blanked {page_size:#x} bytes at 0x{page:08X}"
                        );
                    }
                    Nrf52NvmcOp::EraseAll => {
                        self.bus.flash.data.fill(0xFF);
                        tracing::debug!("NVMC ERASEALL: blanked entire flash region");
                    }
                    Nrf52NvmcOp::EraseUicr => {
                        for p in &mut self.bus.peripherals {
                            if let Some(uicr) = p.dev.as_any_mut().and_then(|a| {
                                a.downcast_mut::<crate::peripherals::nrf52::uicr::Nrf52Uicr>()
                            }) {
                                uicr.erase();
                                tracing::debug!("NVMC ERASEUICR: UICR reset to erased state");
                                break;
                            }
                        }
                    }
                }
            }
        }

        // H5 FLASH pending ops: sector erase fills flash with 0xFF; bank-swap
        // swaps the two 1 MB banks in the flash buffer then re-runs reset so
        // the CPU boots from the new bank-1 vector table. Also drained on the
        // batch/CLI run path (`Machine::run`), which executes cycle-accurately
        // when an H5 op-modeling FLASH is present so this fires per instruction.
        self.apply_pending_flash_op()?;
        // Opt-in SAMD51 manual storage commits on the same retired-window
        // boundary. Absent controllers pay one predictable None check.
        self.bus.service_samd51_storage_boundary()?;

        // Logic-analyzer edge capture. The caller checks `is_active` inline so
        // an unflagged run pays one bool rather than a cross-module call.
        // Observed after the instruction + peripheral effects of this cycle
        // have landed, so pad levels are the committed state at `total_cycles`.
        if self.logic_capture.is_active() {
            self.logic_observe(logic_boundary);
        }

        Ok(())
    }

    fn tick_peripherals_at_boundary(&mut self) {
        // Reuse retained scratch buffers instead of allocating per tick.
        let mut interrupts = std::mem::take(&mut self.tick_irq_scratch);
        let mut costs = std::mem::take(&mut self.tick_cost_scratch);
        self.bus
            .tick_peripherals_fully_into(&mut interrupts, &mut costs);
        self.record_peripheral_tick_profile(costs.len());
        for c in costs.iter() {
            self.total_cycles += c.cycles as u64;
            if let Some(p) = self.bus.peripherals.get(c.index) {
                for observer in &self.observers {
                    observer.on_peripheral_tick(&p.name, c.cycles);
                }
            }
        }
        for &irq in interrupts.iter() {
            self.cpu.set_exception_pending(irq);
            tracing::debug!("Exception {} Pend", irq);
        }
        self.tick_irq_scratch = interrupts;
        self.tick_cost_scratch = costs;
    }
}
