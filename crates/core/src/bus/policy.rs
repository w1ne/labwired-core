// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Bus policy: path resolve, cycle-accurate mode, safe tick interval, resident waveform policy.

use super::*;

impl SystemBus {
    pub(crate) fn resolve_peripheral_path(
        manifest: &SystemManifest,
        descriptor_path: &str,
    ) -> PathBuf {
        let raw = PathBuf::from(descriptor_path);
        if raw.is_absolute() {
            return raw;
        }

        let chip_path = Path::new(&manifest.chip);
        let chip_dir = chip_path.parent().unwrap_or_else(|| Path::new("."));
        let chip_relative = chip_dir.join(descriptor_path);
        if chip_relative.exists() {
            chip_relative
        } else {
            raw
        }
    }

    /// Exact residents and legacy service contracts require instruction boundaries.
    /// Grid-only residents may batch only when live cycle publication is available.
    ///
    /// H5 FLASH no longer pins this predicate merely by being present. The
    /// Cortex-M batch loop watches its pending-op cell after each instruction
    /// and ends the batch exactly at an erase/bank-swap write, so ordinary H5/H7
    /// code can use wide batches without delaying or overwriting an operation.
    ///
    /// An attached IO-Link master used to be an arm here. It no longer is: the
    /// shared `Uart` now replays one `poll` per tick-equivalent when it is
    /// serviced on a widened interval (`Uart::advance_ticks`), so the master
    /// sees exactly the poll count per simulated cycle it saw at interval 1 and
    /// its tick-counted startup schedule keeps its original length. Pinning the
    /// whole machine to one instruction per batch for it was costing every lab
    /// on the bus, not just the IO-Link ones.
    ///
    /// HOT: called per batch plan (`machine/plan.rs`), per interpreted step
    /// (`cpu/riscv.rs`) and in the idle fast-forward check (`lib.rs`), so every
    /// clause stays a short scan of the resident list.
    ///
    /// A compiled block cannot run the per-instruction pending-op probe, so the
    /// JIT hosts OR in [`Self::models_flash_ops`] themselves.
    #[inline]
    pub fn requires_cycle_accurate(&self) -> bool {
        // DHT22/DHT11 (and rotary) drive timed pad edges from
        // `service_gpio_devices`. Firmware times them with digitalRead + micros
        // busy-loops whose MMIO is SideEffectFree — so timer-poll idle
        // fast-forward would leap over the whole frame while the pad stays
        // frozen, and every freehand DHT read returns NaN (ESP32-C3, 2026-08-11).
        // Buttons and the edge-serviced bit-banged displays opt out via
        // `needs_per_cycle_service` and do not force this.
        //
        // HC-SR04 had a dedicated arm here (`!self.hcsr04.is_empty() &&
        // !self.hcsr04_event_scheduled()`) while the fork carried it as its own
        // `SystemBus` field. Upstream moved it onto `gpio_devices`, so the
        // generic `needs_per_cycle_service` arm below now covers it and the
        // dedicated one would not compile — the field is gone.
        self.gpio_devices
            .iter()
            .any(|d| d.needs_per_cycle_service())
            || (self.has_grid_gpio_schedules() && !self.resident_grid_batching_enabled())
    }

    /// [`Self::requires_cycle_accurate`] for an idle (WFI) skip: the same
    /// clauses, but a resident only counts while it has timed work in flight
    /// (see [`crate::bus::BusResidentDevice::idle_skip_safe`]). An idle DHT22 pins the bus
    /// to one instruction per batch, but not out of idle fast-forward.
    pub(crate) fn idle_skip_requires_cycle_accurate(&self) -> bool {
        self.gpio_devices.iter().any(|d| !d.idle_skip_safe())
            || (self.has_grid_gpio_schedules() && !self.resident_grid_batching_enabled())
    }

    pub(crate) fn has_grid_gpio_schedules(&self) -> bool {
        self.gpio_devices
            .iter()
            .any(|device| device.has_grid_schedules())
    }

    #[inline]
    pub(crate) fn resident_grid_batching_enabled(&self) -> bool {
        cfg!(feature = "event-scheduler")
            && self.legacy_walk_disabled
            && !self.resident_scheduling_disabled
            && self.config.peripheral_tick_interval > 1
    }

    /// Whether any FLASH on this bus records hardware operations as pending
    /// ops (H5 erase/bank-swap, U5 page erase). A cached bool — no scan.
    /// Callers on the hot path should prefer [`Self::has_pending_flash_op`],
    /// which short-circuits on this and answers the question they actually
    /// have.
    pub fn models_flash_ops(&self) -> bool {
        self.flash_models_ops
    }

    /// Non-consuming pending-op probe, called after EACH Cortex-M instruction
    /// on an H5/U5 bus. The cached `flash_models_ops` bool short-circuits it
    /// on every other bus, so the scan only runs where an op can exist.
    pub fn has_pending_flash_op(&self) -> bool {
        self.flash_models_ops
            && self
                .peripherals
                .iter()
                .any(|entry| entry.dev.has_pending_op())
    }

    /// Largest recommended peripheral interval; never changes the configured grid.
    ///
    /// Non-relaxable arms are checked directly rather than through
    /// [`Self::requires_cycle_accurate`]. Callers (the wasm
    /// `recommended_tick_interval` getter) apply the result via
    /// `set_peripheral_tick_interval` at engine init.
    ///
    /// H5 FLASH is intentionally not a max-safe arm: its CPU batch ends on the
    /// exact instruction that records an operation, independently of peripheral
    /// tick pacing.
    pub fn max_safe_tick_interval(&self) -> u32 {
        if self.requires_resident_tick_service()
            || (self.has_grid_gpio_schedules() && self.resident_scheduling_disabled)
            // These off-board testers still advance in tick_peripherals_fully,
            // not by scheduler deadlines. A wider grid changes FC delivery and
            // the tick-counted response budget even when the CAN controller
            // itself is scheduler-driven. Keep their existing service contract.
            || !self.can_uds_testers.is_empty()
            || !self.can_diagnostic_testers.is_empty()
        {
            return 1;
        }
        let recommended = if cfg!(feature = "event-scheduler") && self.legacy_walk_disabled {
            RECOMMENDED_TICK_INTERVAL
        } else {
            1
        };
        self.clamp_peripheral_tick_interval(recommended)
    }

    /// Apply only the explicit manifest bound. Uncapped systems retain their
    /// deliberate diagnostic intervals as well as their production defaults.
    pub fn clamp_peripheral_tick_interval(&self, requested: u32) -> u32 {
        let requested = requested.max(1);
        self.max_peripheral_tick_interval
            .map_or(requested, |cap| requested.min(cap.get()))
    }

    /// True when the per-cycle tick (`tick_peripherals_fully`) has no orchestration
    /// work beyond the NVIC scan: the legacy peripheral walk is deleted, no
    /// bus-aware peripheral needs a pre-tick pass, no Nordic GPIO/GPIOTE service
    /// is wired, no CAN synthetic testers are attached, and no resident needs
    /// ordinary tick service. On such a bus the tick early-outs to just the NVIC
    /// aggregation, avoiding the phase-1 orchestration and its allocations every
    /// cycle. Only meaningful under the `event-scheduler` feature (the walk is
    /// never deleted otherwise).
    ///
    /// Neither ESP32 interrupt-matrix fabric pins this to `false` any more.
    /// On a walk-DELETED bus there are no tick-produced peripheral sources
    /// (nothing walks — `irq_fabric.*.walk_sources` is rebuilt from an empty
    /// list every tick), and every remaining routing input is re-derived where
    /// it changes: at the MMIO write choke (`sync_esp32c3_irq_cache_write` /
    /// `sync_esp32s3_irq_write`) and on the event path
    /// (`deliver_scheduled_irq_levels`). So the per-cycle tick genuinely has
    /// nothing left to do. The C3 additionally needs its declarative INTC cache
    /// (hand-built buses without it fall back to a per-tick register read,
    /// which is then the only aggregation point); the S3 intmatrix is a native
    /// model that is always decoded, so it needs no such condition. See
    /// [`InterruptFabric::per_cycle_aggregation_free`](crate::bus::InterruptFabric::per_cycle_aggregation_free).
    ///
    /// `gpio_devices` counts as work when a resident needs per-cycle service
    /// (rotary encoder, DHT22, HX711, …). `service_gpio_devices` — the pass that
    /// does the driving — lives inside the phase-1 body this predicate skips.
    /// Omitting the check made those devices silently inert on every
    /// walk-deleted bus. Walk deletion is a performance decision about
    /// peripheral ORCHESTRATION; a device whose clock is the tick is not
    /// orchestration, and no fast path may decide it stops existing.
    ///
    /// The cost is bounded: only buses that host a per-cycle resident give up
    /// the fast path. Buttons and the membrane keypad deliberately do NOT —
    /// their levels are applied at the stimulus point
    /// (`flush_gpio_device_inputs`) and on MMIO edges, so either alone never
    /// costs a bus its fast path.
    #[inline]
    pub fn per_cycle_tick_is_trivial(&self) -> bool {
        // Without the scheduler every model is on the per-cycle walk.
        cfg!(feature = "event-scheduler")
            && self.legacy_walk_disabled
            && self.bus_tick_indices.is_empty()
            && self
                .irq_fabric
                .per_cycle_aggregation_free(self.legacy_walk_disabled)
            && self.can_diagnostic_testers.is_empty()
            && self.can_uds_testers.is_empty()
            && self.can_log_players.is_empty()
            && self.can_bridges.is_empty()
            && self.no_gpio_device_needs_service()
            // A Tier-2 part with an `outputs:` pin needs the per-tick pass that
            // drains its queue onto the pad. Without this line the walk-free
            // fast path would silently un-wire every declarative INT line —
            // exactly the shape of bug `no_gpio_device_needs_service` exists
            // for, arriving through the other door.
            && self.device_pin_pads.is_empty()
    }

    /// Whether NO attached bus-resident device needs the per-cycle service pass
    /// — i.e. skipping [`service_gpio_devices`](Self::service_gpio_devices)
    /// changes nothing observable.
    ///
    /// Declarative passive contacts apply their levels at the stimulus point.
    /// Adding a push button to a canvas keeps the walk-free fast path.
    ///
    /// Vacuously true on an empty list, which is what preserves the fast path
    /// for the overwhelmingly common bus that hosts no such device at all.
    #[inline]
    fn no_gpio_device_needs_service(&self) -> bool {
        !self.requires_resident_tick_service()
    }

    /// Whether any resident needs the ordinary tick service pass (see
    /// [`crate::bus::BusResidentDevice::needs_tick_service`]). Such a bus keeps
    /// the tick interval at 1 and does not coalesce idle or timer-poll time,
    /// but it may run multi-instruction CPU batches.
    #[inline]
    pub(crate) fn requires_resident_tick_service(&self) -> bool {
        self.gpio_devices.iter().any(|d| d.needs_tick_service())
    }
}
