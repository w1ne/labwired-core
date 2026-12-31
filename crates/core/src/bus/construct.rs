// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! SystemBus construction, peripheral install, UART/IO-Link sinks, bit-band/atomic helpers.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_NATIVE_CODE_IDENTITY: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_native_code_identity() -> u64 {
    NEXT_NATIVE_CODE_IDENTITY
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .expect("native code identity space exhausted")
}

impl SystemBus {
    pub fn new() -> Self {
        // Default initialization for tests
        let mut bus = Self {
            flash_thunks: std::collections::HashMap::new(),
            flash: LinearMemory::new_erased(1024 * 1024, 0x0),
            memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
            memory_policy_bypass: false,
            debug_watches: Vec::new(),
            debug_watch_hit: Cell::new(None),
            debug_watch_host_bypass: std::cell::Cell::new(false),
            ram: LinearMemory::new(1024 * 1024, 0x2000_0000),
            extra_mem: Vec::new(),
            peripherals: vec![
                PeripheralEntry {
                    name: "uart1".to_string(),
                    base: 0x4000_C000,
                    size: 0x400,
                    irq: Some(37),
                    dev: Box::new(crate::peripherals::uart::Uart::new()),
                    ticks_remaining: 0,
                    clock_gate: None,
                },
                PeripheralEntry {
                    name: "gpioa".to_string(),
                    base: 0x4001_0800,
                    size: 0x400,
                    irq: None,
                    dev: Box::new(crate::peripherals::gpio::GpioPort::new()),
                    ticks_remaining: 0,
                    clock_gate: None,
                },
                PeripheralEntry {
                    name: "rcc".to_string(),
                    base: 0x4002_1000,
                    size: 0x400,
                    irq: None,
                    dev: Box::new(crate::peripherals::rcc::Rcc::new()),
                    ticks_remaining: 0,
                    clock_gate: None,
                },
                PeripheralEntry {
                    name: "systick".to_string(),
                    base: 0xE000_E010,
                    size: 0x100,
                    irq: Some(15),
                    dev: Box::new(crate::peripherals::systick::Systick::new()),
                    ticks_remaining: 0,
                    clock_gate: None,
                },
            ],
            lab_nrf_air: None,
            debug_schemas: std::collections::BTreeMap::new(),
            nvic: None,
            observers: Vec::new(),
            config: crate::SimulationConfig::default(),
            cpu_hz: 0,
            // A bare test bus has no chip descriptor; the historical default
            // profile is the ESP32-C3's (the engine's `RiscV::new` default).
            riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
            riscv_clint: None,
            riscv_plic: None,
            riscv_pfic: false,
            c6_flash_size: None,
            native_code_identity: next_native_code_identity(),
            bit_band_enabled: true,
            armv6m: false,
            armv8m_baseline: false,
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
            freerunning_timer_poll_mmio: std::cell::Cell::new(0),
            timer_poll_carry: std::cell::Cell::new(0),
            timer_poll_sites: std::cell::Cell::new([None; 8]),
            side_effecting_mmio: std::cell::Cell::new(0),
            batch_stop: Default::default(),
            memory_reads: std::cell::Cell::new(0),
            memory_writes: std::cell::Cell::new(0),
            peripheral_accesses: std::cell::Cell::new(0),
            poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
            legacy_walk_disabled: false,
            legacy_walk_pinned_on: false,
            max_peripheral_tick_interval: None,
            legacy_tick_candidate_mask: Vec::new(),
            legacy_tick_peer_write_indices: Vec::new(),
            reset_vector_offset: 0,
            flash_boot_alias: true,
            atomic_register_aliases: AtomicAliasFlavour::None,
            rp2350_dcp: None,
            rp2350_gpioc: false,
            ns_alias_offset: None,
            mem_aliases: Vec::new(),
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
            external_device_decls: Vec::new(),
            semihost: SemihostState::new(),
        };
        bus.rebuild_peripheral_ranges();
        bus
    }

    /// Construct an empty bus with no flash, RAM, or peripherals.
    ///
    /// Useful for tests that want to register peripherals manually without
    /// inheriting the STM32 defaults from `new()`. The flash and ram backings
    /// are zero-sized so they never satisfy a read.
    pub fn empty() -> Self {
        let mut bus = Self {
            flash_thunks: std::collections::HashMap::new(),
            flash: LinearMemory::new_erased(0, 0),
            memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
            memory_policy_bypass: false,
            debug_watches: Vec::new(),
            debug_watch_hit: Cell::new(None),
            debug_watch_host_bypass: std::cell::Cell::new(false),
            ram: LinearMemory::new(0, 0),
            extra_mem: Vec::new(),
            peripherals: Vec::new(),
            lab_nrf_air: None,
            debug_schemas: std::collections::BTreeMap::new(),
            nvic: None,
            observers: Vec::new(),
            config: crate::SimulationConfig::default(),
            cpu_hz: 0,
            riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
            riscv_clint: None,
            riscv_plic: None,
            riscv_pfic: false,
            c6_flash_size: None,
            native_code_identity: next_native_code_identity(),
            bit_band_enabled: false,
            armv6m: false,
            armv8m_baseline: false,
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
            freerunning_timer_poll_mmio: std::cell::Cell::new(0),
            timer_poll_carry: std::cell::Cell::new(0),
            timer_poll_sites: std::cell::Cell::new([None; 8]),
            side_effecting_mmio: std::cell::Cell::new(0),
            batch_stop: Default::default(),
            memory_reads: std::cell::Cell::new(0),
            memory_writes: std::cell::Cell::new(0),
            peripheral_accesses: std::cell::Cell::new(0),
            poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
            legacy_walk_disabled: false,
            legacy_walk_pinned_on: false,
            max_peripheral_tick_interval: None,
            legacy_tick_candidate_mask: Vec::new(),
            legacy_tick_peer_write_indices: Vec::new(),
            reset_vector_offset: 0,
            flash_boot_alias: true,
            atomic_register_aliases: AtomicAliasFlavour::None,
            rp2350_dcp: None,
            rp2350_gpioc: false,
            ns_alias_offset: None,
            mem_aliases: Vec::new(),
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
            external_device_decls: Vec::new(),
            semihost: SemihostState::new(),
        };
        bus.rebuild_peripheral_ranges();
        bus
    }

    /// Mirror `Machine::total_cycles` into the bus AND publish it on the
    /// shared [`crate::CycleClock`] in one step, so the clock `&self`
    /// peripheral reads sync against can never skew from `current_cycle`.
    /// All engine refresh points (batch start/end, per-step, idle
    /// fast-forward) go through here.
    #[inline]
    pub fn set_current_cycle(&mut self, cycle: u64) {
        self.current_cycle = cycle;
        self.memory_policy.cycle = cycle;
        self.cycle_clock.publish(cycle);
        if let Some(fabric) = self.irq_fabric.armv7.as_mut() {
            fabric.synchronize(cycle, self.cpu_hz);
        }
    }

    /// Append a peripheral to the bus at runtime. Useful for tests and
    /// dynamic configuration that bypasses `from_config`.
    ///
    /// **No overlap check is performed.** If two peripherals claim overlapping
    /// address ranges, routing is last-start-wins (equal bases → last-registered
    /// entry). Callers are responsible for ensuring non-overlapping ranges, or
    /// for using [`replace_or_add_peripheral`] when a behavioral model should
    /// own a name already present as a declarative stub.
    pub fn add_peripheral(
        &mut self,
        name: &str,
        base: u64,
        size: u64,
        irq: Option<u32>,
        mut dev: Box<dyn Peripheral>,
    ) {
        // Attach choke point (walk-free plan Part 1): hand the peripheral the
        // bus's shared cycle clock before it is registered, so read-side lazy
        // sync is available from the first instruction.
        dev.attach_cycle_clock(self.cycle_clock.clone());
        // Twin of the `push_peripheral` attach — see there.
        dev.attach_irq_line(irq);
        dev.attach_cpu_hz(self.cpu_hz);
        dev.attach_bus_trace(name, &self.bus_trace);
        self.peripherals.push(PeripheralEntry {
            name: name.to_string(),
            base,
            size,
            irq,
            dev,
            ticks_remaining: 0,
            clock_gate: None,
        });
        self.rebuild_peripheral_ranges();
        self.restore_legacy_walk_if_active();
    }

    /// Replace the first peripheral with `name`, or append if missing.
    ///
    /// Prefer this over [`add_peripheral`] when installing a behavioral twin
    /// of a chip-yaml declarative stub: name lookup (`find_peripheral_index_by_name`,
    /// `--watch-gpio`, inspect) and MMIO must agree on one entry. Stacking two
    /// `"rmt"` devices left TX_START on the later MMIO winner while LogicTap
    /// armed the earlier stub → `min_rmt_tx` green, `led_watch` edges zero.
    pub fn replace_or_add_peripheral(
        &mut self,
        name: &str,
        base: u64,
        size: u64,
        irq: Option<u32>,
        dev: Box<dyn Peripheral>,
    ) {
        self.upsert_peripheral(name, base, size, irq, dev, false);
    }

    /// Replace the first peripheral with `name` **or** `base`, or append when
    /// neither exists.
    ///
    /// The core-tied ARM blocks (SCB, NVIC, DWT, ITM) are discovered either by
    /// the name a previous builder gave them or by their architectural
    /// address. Matching both here keeps that decision in one place instead of
    /// repeating `iter_mut().find(...)` + `p.dev = ...` at every call site,
    /// where forgetting `rebuild_peripheral_ranges` leaves the routing and
    /// tick indices pointing at the old device.
    pub fn replace_or_add_peripheral_at(
        &mut self,
        name: &str,
        base: u64,
        size: u64,
        irq: Option<u32>,
        dev: Box<dyn Peripheral>,
    ) {
        self.upsert_peripheral(name, base, size, irq, dev, true);
    }

    fn upsert_peripheral(
        &mut self,
        name: &str,
        base: u64,
        size: u64,
        irq: Option<u32>,
        mut dev: Box<dyn Peripheral>,
        match_base: bool,
    ) {
        dev.attach_cycle_clock(self.cycle_clock.clone());
        dev.attach_irq_line(irq);
        dev.attach_cpu_hz(self.cpu_hz);
        dev.attach_bus_trace(name, &self.bus_trace);
        if let Some(idx) = self
            .peripherals
            .iter()
            .position(|p| p.name == name || (match_base && p.base == base))
        {
            let e = &mut self.peripherals[idx];
            e.name = name.to_string();
            e.base = base;
            e.size = size;
            e.irq = irq;
            e.dev = dev;
            e.ticks_remaining = 0;
            // A base-matched replacement (the core-tied SCB/NVIC/DWT/ITM
            // swap in `configure_cortex_m`) swaps the model behind an entry
            // whose clock gate `resolve_clock_gates` may already have
            // resolved. Keep that gate: dropping it silently ungates the
            // window (the pre-#1443 in-place swap never touched it). A
            // name-only replacement keeps its historical reset.
            if !match_base {
                e.clock_gate = None;
            }
        } else {
            self.peripherals.push(PeripheralEntry {
                name: name.to_string(),
                base,
                size,
                irq,
                dev,
                ticks_remaining: 0,
                clock_gate: None,
            });
        }
        // One rebuild for both branches: an upsert always changes the device
        // set the MMIO router, tick walk and scheduler indices were derived
        // from.
        self.rebuild_peripheral_ranges();
        self.restore_legacy_walk_if_active();
    }

    /// Look up a registered ROM thunk by absolute PC.
    ///
    /// Iterates the registered peripherals; if any is a `RomThunkBank` whose
    /// address range contains `pc`, asks it for a thunk at `pc`.  Returns
    /// `None` if no bank covers the PC or no thunk is registered.
    ///
    /// Used by the CPU's `BREAK 1, 14` dispatch in `xtensa_lx7.rs`.
    pub fn get_rom_thunk(
        &self,
        pc: u32,
    ) -> Option<crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkFn> {
        // First check the Bus-level flash thunk table (for thunks installed
        // outside any RomThunkBank's range — typically firmware functions
        // resident in flash that we want to intercept).
        if let Some(&thunk) = self.flash_thunks.get(&pc) {
            return Some(thunk);
        }
        for p in &self.peripherals {
            let base = p.base as u32;
            let end = base.wrapping_add(p.size as u32);
            if pc >= base && pc < end {
                if let Some(any) = p.dev.as_any() {
                    if let Some(bank) =
                        any.downcast_ref::<crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkBank>()
                    {
                        return bank.get(pc);
                    }
                }
            }
        }
        None
    }

    /// Install a thunk for `pc` outside any `RomThunkBank`. Writes
    /// `BREAK 1,14` at `pc` so instruction fetch dispatches to the
    /// CPU's break-handler path, where `get_rom_thunk(pc)` returns the
    /// supplied closure. Used to intercept firmware functions resident
    /// in flash (e.g. ESP-IDF's `multi_heap_register`).
    pub fn install_flash_thunk(
        &mut self,
        pc: u32,
        thunk: crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkFn,
    ) -> SimResult<()> {
        let bytes = crate::peripherals::esp_xtensa_common::rom_thunks::ROM_THUNK_BREAK_BYTES;
        for (i, b) in bytes.iter().enumerate() {
            self.write_u8(pc as u64 + i as u64, *b)?;
        }
        self.flash_thunks.insert(pc, thunk);
        Ok(())
    }

    /// Plan 3: look up the cpu0 IRQ slot the registered intmatrix has bound
    /// to peripheral source `source_id`. Returns None if no intmatrix is
    /// registered or no binding exists for the source.
    pub fn route_irq_source_to_cpu_irq(&self, source_id: u32) -> Option<u8> {
        self.route_irq_source_to_cpu_irq_core(source_id, 0)
    }

    /// Plan 3 (SMP): look up the IRQ slot `source_id` is bound to on
    /// `core_id` (0 = PRO_CPU, 1 = APP_CPU) via the registered interrupt
    /// matrix's per-core map table. None if unregistered or unbound.
    pub fn route_irq_source_to_cpu_irq_core(&self, source_id: u32, core_id: u8) -> Option<u8> {
        let idx = self.irq_fabric.esp32s3.intmatrix_idx?;
        self.peripherals
            .get(idx)?
            .dev
            .as_any()
            .and_then(|a| {
                a.downcast_ref::<crate::peripherals::esp32s3::intmatrix::Esp32s3IntMatrix>()
            })
            .and_then(|matrix| matrix.route_for_core(source_id, core_id))
    }

    /// Cross-core `FROM_CPU` IPI slots currently asserted for `core_id`,
    /// read live from the ESP32-classic DPORT interrupt matrix. Replaces the
    /// old test-harness IPI bridge that polled the same registers from
    /// outside the core. Returns 0 when no DPORT is mapped (non-ESP32 buses).
    pub(crate) fn dport_cross_core_pending(&self, core_id: u8) -> u32 {
        // O(1) via the index cached in `rebuild_peripheral_ranges`. No DPORT
        // (every ESP32-S3 bus) → no scan, just return 0.
        let Some(idx) = self.dport_idx else { return 0 };
        // A direct vtable call, not `as_any()` + `downcast_ref`. Same O(1)
        // index lookup as before; what goes away is the `TypeId` comparison,
        // which this per-instruction path was paying on every classic-ESP32
        // instruction. See `Peripheral::cross_core_pending`.
        self.peripherals
            .get(idx)
            .map(|p| p.dev.cross_core_pending(core_id))
            .unwrap_or(0)
    }

    /// Record `manifest.external_devices` on the bus so
    /// [`crate::Machine::inspect`] can name the live models it finds.
    ///
    /// The ONE home for this. Every path that attaches manifest-declared
    /// external devices must call it, and there are exactly three:
    /// [`Self::from_config`] (descriptor-built MCU platforms),
    /// [`crate::system::xtensa::attach_esp32_external_devices`] (the classic
    /// ESP32 programmatic peripheral bank), and
    /// [`Self::attach_manifest_external_devices`] (other programmatic platforms).
    /// `record_external_devices_has_one_home` in
    /// `crates/core/tests/inspect_external_devices.rs` guards these callers.
    ///
    /// Idempotent: recording replaces, so a bus built through both paths does
    /// not list a device twice.
    pub fn record_external_devices(&mut self, manifest: &labwired_config::SystemManifest) {
        self.external_device_decls = manifest
            .external_devices
            .iter()
            .map(crate::bus::ExternalDeviceDecl::from_manifest)
            .collect();
    }

    /// Set or clear the TX capture sink on a classic ESP32 UART (`Esp32Uart`).
    /// Shared by the named and unnamed console paths so they do not each add a
    /// `downcast_mut` token — the downcast ratchet's ceiling must not rise.
    fn try_set_esp32_uart_sink(
        any: &mut dyn std::any::Any,
        sink: Option<Arc<Mutex<Vec<u8>>>>,
        echo_stdout: bool,
    ) -> bool {
        if let Some(uart) = any.downcast_mut::<crate::peripherals::esp32::uart::Esp32Uart>() {
            uart.set_console_echo(echo_stdout);
            uart.set_sink(sink);
            return true;
        }
        false
    }

    /// Attach a UART TX capture sink to any UART peripherals on this bus.
    ///
    /// When `echo_stdout` is false, UART writes will no longer be printed to stdout.
    pub fn attach_uart_tx_sink(&mut self, sink: Arc<Mutex<Vec<u8>>>, echo_stdout: bool) {
        use crate::peripherals::esp_uart::EspUart;
        use crate::peripherals::nrf52::uarte::Nrf52Uarte;
        use crate::peripherals::nrf54l::uarte::Nrf54lUarte;
        for p in &mut self.peripherals {
            // A UART hosting a protocol peer (an inter-chip cross-link, an
            // IO-Link master) must stay OFF the console sink. Every node UART
            // shares one capture buffer, so attaching a link UART here splices
            // its octets into the console text: a two-C3 run printed
            // `pPiInNgGer up` and no serial assertion could be trusted.
            //
            // Asked as a capability, not per model. The previous code tested
            // this only inside the generic-`Uart` arm, so ESP UARTs -- the ones
            // that made two C3s linkable at all -- were never covered.
            if p.dev
                .as_uart_stream_host()
                .is_some_and(|u| u.hosts_protocol_peer())
            {
                continue;
            }
            if p.dev
                .as_uart_stream_host()
                .is_some_and(|u| u.attach_console_sink(Some(sink.clone()), echo_stdout))
            {
                continue;
            }
            // A USB device controller with a scripted host (ESP32-S3 USB-OTG,
            // TinyUSB CDC `Serial`): the console is its bulk IN data.
            if p.dev.attach_usb_cdc_console(Some(sink.clone())) {
                continue;
            }
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            // STM32-layout generic UART.
            if let Some(uart) = any.downcast_mut::<Uart>() {
                uart.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
            // i.MX RT LPUART.
            if let Some(uart) = any.downcast_mut::<crate::peripherals::imxrt::lpuart::ImxrtLpuart>()
            {
                uart.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
            // Classic ESP32 and ESP8266 UART.
            if Self::try_set_esp32_uart_sink(any, Some(sink.clone()), echo_stdout) {
                continue;
            }
            // nRF52 UARTE console (EasyDMA): captured/echoed the same way.
            if let Some(uarte) = any.downcast_mut::<Nrf52Uarte>() {
                uarte.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
            // nRF54L UARTE console (EasyDMA in the DMA.TX cluster). A separate
            // model from the nRF52 one — same console role, different silicon
            // register map — so it needs its own downcast arm here.
            if let Some(uarte) = any.downcast_mut::<Nrf54lUarte>() {
                uarte.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
            // Microchip SERCOM in USART mode — the SAM console. Its own model
            // (one block that is also the SPI and I2C controller), so it needs
            // its own arm: without it a SAM board runs, prints to the host
            // stdout, and captures an EMPTY uart.log, so every serial
            // assertion in `labwired test` silently has nothing to match.
            if let Some(sercom) =
                any.downcast_mut::<crate::peripherals::sam::sercom_usart::SamSercomUsart>()
            {
                sercom.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
            // ESP32-S3 UART0 — the faithful ROM-boot console. The real mask ROM
            // and 2nd-stage bootloader print their banner/progress here, and
            // esp-hal's default `esp_println` targets UART0 too. Without this the
            // faithful S3 boot produces no captured serial (uart.log stays empty).
            // The same model backs the ESP32-C3's UART0/1 (identical IP), so this
            // arm also carries the C3's Arduino `Serial` console.
            if let Some(uart) = any.downcast_mut::<EspUart>() {
                uart.set_sink(Some(sink.clone()));
                // Capture-only callers (the browser bridge, `--no-uart-stdout`)
                // must not also get a host-console echo; a quiet instance stays
                // quiet either way.
                uart.silence_stdout_echo_if(echo_stdout);
                continue;
            }
            // RP2040 USB CDC: an Arduino Mbed-OS sketch's default `Serial` is
            // USB CDC, so the console text arrives on the USB bulk-IN endpoint,
            // not UART0. Route it into the same capture sink.
            if let Some(usb) = any.downcast_mut::<crate::peripherals::rp2040::usb::Rp2040Usb>() {
                usb.set_sink(Some(sink.clone()));
                continue;
            }
            // i.MX RT USB1 device CDC (Teensy 4.x `Serial`): the console is
            // the bulk IN endpoint once the scripted host has enumerated.
            if let Some(usb) = any.downcast_mut::<crate::peripherals::imxrt::usb::ImxrtUsb>() {
                usb.set_sink(Some(sink.clone()));
                continue;
            }
            // ESP32-C3/S3 USB-Serial-JTAG: native-USB boards compile Arduino
            // `Serial` to this block, not UART0. Same generic tap as RP2040 USB
            // CDC — the twin finds the console, firmware does not special-case
            // the board.
            if let Some(jtag) =
                any.downcast_mut::<crate::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag>()
            {
                jtag.set_sink(Some(sink.clone()), echo_stdout);
                continue;
            }
        }
    }

    /// Register the SEGGER RTT pseudo-peripheral. `control_block` is the
    /// `_SEGGER_RTT` address resolved from the firmware ELF; `None` enables the
    /// RAM magic-scan fallback. The sentinel base is never addressed by
    /// firmware — the model only reads/writes emulated RAM.
    pub fn attach_segger_rtt(&mut self, control_block: Option<u32>) {
        const SENTINEL_BASE: u64 = 0xE00F_F000;
        let mut ranges = vec![(self.ram.base_addr, self.ram.data.len() as u64)];
        for m in &self.extra_mem {
            ranges.push((m.base_addr, m.data.len() as u64));
        }
        // Xtensa IRAM/DRAM are `RamPeripheral`s, not `bus.ram`. A symbol that
        // resolves into DRAM would otherwise fail the range gate, and the scan
        // would never see an ID that lives only there.
        for p in &self.peripherals {
            if p.dev
                .as_any()
                .and_then(|any| any.downcast_ref::<crate::system::xtensa::RamPeripheral>())
                .is_some()
            {
                ranges.push((p.base, p.size));
            }
        }
        self.add_peripheral(
            "segger_rtt",
            SENTINEL_BASE,
            0x1000,
            None,
            Box::new(crate::peripherals::segger_rtt::SeggerRtt::new(
                control_block,
                ranges,
            )),
        );
    }

    /// Give the RTT model an output sink and/or stdout echo.
    /// Returns false when no RTT model is on this bus.
    pub fn attach_rtt_sink(
        &mut self,
        sink: Option<Arc<Mutex<Vec<u8>>>>,
        echo_stdout: bool,
    ) -> bool {
        for p in &mut self.peripherals {
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            if let Some(rtt) = any.downcast_mut::<crate::peripherals::segger_rtt::SeggerRtt>() {
                rtt.set_sink(sink, echo_stdout);
                return true;
            }
        }
        false
    }

    /// The attached SEGGER RTT pseudo-peripheral, if any. One walk and one
    /// downcast shared by the status/drain accessors.
    fn rtt_ref(&self) -> Option<&crate::peripherals::segger_rtt::SeggerRtt> {
        self.peripherals.iter().find_map(|p| {
            p.dev
                .as_any()
                .and_then(|any| any.downcast_ref::<crate::peripherals::segger_rtt::SeggerRtt>())
        })
    }

    /// Final-state RTT diagnostics for `result.json`. `None` when no RTT model
    /// is attached.
    pub fn segger_rtt_status(&self) -> Option<crate::peripherals::segger_rtt::RttStatus> {
        self.rtt_ref().map(|rtt| rtt.status())
    }

    /// Drain bytes the FIRST attached RTT model has captured into its sink,
    /// matching the single-model semantics of `attach_rtt_sink` and
    /// `segger_rtt_status`. Empty when no RTT model or sink is attached. The
    /// streaming sibling of `segger_rtt_status`: the browser polls this every
    /// frame to fill the RTT console.
    pub fn drain_rtt_output(&self) -> Vec<u8> {
        match self.rtt_ref() {
            Some(rtt) => rtt.drain_captured(),
            None => Vec::new(),
        }
    }

    /// Take semihosting bytes captured since the last drain. Empty when firmware
    /// has not trapped `bkpt #0xAB`, or when a previous drain already took them.
    /// Never mixed into the UART, RTT, or ITM sinks.
    pub fn drain_semihosting_output(&self) -> Vec<u8> {
        self.semihost.drain()
    }

    /// Bytes currently sitting in the semihosting sink, without removing them.
    /// Assertions and `semihosting.log` read this; wasm streaming uses the drain.
    pub fn semihost_captured(&self) -> Vec<u8> {
        self.semihost.captured()
    }

    /// Total bytes appended to the semihosting stream, including ones already drained.
    pub fn semihost_bytes_appended(&self) -> u64 {
        self.semihost.bytes_appended()
    }

    /// True once any `bkpt #0xAB` has retired on this bus.
    pub fn semihosting_attached(&self) -> bool {
        self.semihost.is_attached()
    }

    /// Queue host bytes for `SYS_READ` (handle 0). A single call is capped at
    /// 64 KiB, and so is the queued total.
    pub fn write_semihosting_input(&self, data: &[u8]) {
        self.semihost.push_input(data);
    }

    fn itm_ref(&self) -> Option<&crate::peripherals::itm::Itm> {
        self.peripherals.iter().find_map(|p| {
            p.dev
                .as_any()
                .and_then(|any| any.downcast_ref::<crate::peripherals::itm::Itm>())
        })
    }

    /// Point port 0 at a capture sink and/or stdout. False when this bus has
    /// no ITM (RISC-V, Xtensa, AVR). `sink == None` does not retain bytes.
    pub fn attach_itm_output(
        &mut self,
        sink: Option<Arc<Mutex<Vec<u8>>>>,
        echo_stdout: bool,
    ) -> bool {
        for p in &mut self.peripherals {
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            if let Some(itm) = any.downcast_mut::<crate::peripherals::itm::Itm>() {
                itm.set_output(sink, echo_stdout);
                return true;
            }
        }
        false
    }

    /// Take port-0 bytes accumulated since the last call. Empty when ITM is
    /// not installed or nothing has been emitted into the retained buffer.
    pub fn drain_itm_output(&self) -> Vec<u8> {
        match self.itm_ref() {
            Some(itm) => itm.drain_captured(),
            None => Vec::new(),
        }
    }

    /// True once firmware has written TCR, TER, or any stimulus port.
    /// False when ITM is not installed.
    pub fn itm_attached(&self) -> bool {
        self.itm_ref().is_some_and(|itm| itm.attached())
    }

    pub fn itm_installed(&self) -> bool {
        self.itm_ref().is_some()
    }

    /// Bytes emitted on stimulus port 0. Not reduced by [`Self::drain_itm_output`].
    pub fn itm_bytes_emitted(&self) -> u64 {
        self.itm_ref().map(|itm| itm.bytes_emitted()).unwrap_or(0)
    }

    /// Queue host-to-target bytes for RTT down-channel 0 (`SEGGER_RTT_GetKey`).
    /// False when no RTT model is attached. The bytes enter the target ring on
    /// the next probe poll.
    pub fn write_rtt_input(&self, data: &[u8]) -> bool {
        match self.rtt_ref() {
            Some(rtt) => {
                rtt.queue_input(data);
                true
            }
            None => false,
        }
    }

    /// Store `data` into down-channel `channel` now. Returns how many bytes
    /// fit in the ring; the rest is discarded. Zero when no RTT model is
    /// attached, the control block is not identifiable, or the channel cannot
    /// be written. Does not scan RAM and does not write the target's `RdOff`.
    pub fn write_rtt_down(&mut self, channel: u32, data: &[u8]) -> usize {
        let Some(idx) = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .and_then(|any| any.downcast_ref::<crate::peripherals::segger_rtt::SeggerRtt>())
                .is_some()
        }) else {
            return 0;
        };
        // Same swap the bus-tick pass uses: the model has to borrow the bus
        // to store into guest RAM, and it currently lives inside that bus.
        let placeholder: Box<dyn crate::Peripheral> =
            Box::new(crate::peripherals::stub::StubPeripheral::new(0));
        let mut dev = std::mem::replace(&mut self.peripherals[idx].dev, placeholder);
        let accepted = match dev.as_any_mut() {
            Some(any) => match any.downcast_mut::<crate::peripherals::segger_rtt::SeggerRtt>() {
                Some(rtt) => rtt.write_down(self, channel, data),
                None => 0,
            },
            None => 0,
        };
        self.peripherals[idx].dev = dev;
        accepted
    }

    /// Wire a capture sink into any attached IO-Link master so it records what
    /// it received over IO-Link (`MASTER PD=`, `MASTER VERDICT`, `MASTER EVENT`)
    /// into the given buffer. Pass the same `Arc<Mutex<Vec<u8>>>` used for the
    /// UART-TX capture sink so `uart_contains` assertions can observe the
    /// MASTER side (not just the device console). No-op when no IO-Link master
    /// is attached.
    pub fn attach_iolink_master_log_sink(&mut self, sink: Arc<Mutex<Vec<u8>>>) {
        use crate::peripherals::components::IolinkMaster;
        for p in &mut self.peripherals {
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            let Some(uart) = any.downcast_mut::<Uart>() else {
                continue;
            };
            for stream in &mut uart.attached_streams {
                if let Some(sa) = stream.as_any_mut() {
                    if let Some(master) = sa.downcast_mut::<IolinkMaster>() {
                        master.set_log_sink(sink.clone());
                    }
                }
            }
        }
    }

    /// Attach the console capture sink to the console the board's USB socket is
    /// actually wired to — see [`crate::console`] for why that is a board fact
    /// and not a chip or firmware one.
    ///
    /// REFUSES rather than substitutes. The previous call sites all did
    /// `if !attach_uart_tx_sink_named(name) { attach_uart_tx_sink(any) }`, so a
    /// manifest naming a console this bus does not have quietly got a different
    /// console instead. That is the worst possible answer for a twin: the pane
    /// fills with plausible text while claiming `Serial` is on pins the board
    /// does not use. A board that declares a console it cannot have is a config
    /// error, and it says so.
    pub fn attach_host_console(
        &mut self,
        console: &crate::console::HostConsole,
        sink: Arc<Mutex<Vec<u8>>>,
    ) -> Result<(), String> {
        self.attach_host_console_echo(console, sink, false)
    }

    /// [`Self::attach_host_console`] that also echoes the console to the host's
    /// stdout when `echo_stdout` is set. Same resolution and the same errors;
    /// only the echo differs.
    pub fn attach_host_console_echo(
        &mut self,
        console: &crate::console::HostConsole,
        sink: Arc<Mutex<Vec<u8>>>,
        echo_stdout: bool,
    ) -> Result<(), String> {
        use crate::console::{HostConsole, USB_SERIAL_JTAG};
        match console {
            HostConsole::Undeclared => {
                self.attach_uart_tx_sink(sink, echo_stdout);
                Ok(())
            }
            HostConsole::Uart(name) => {
                if self.attach_uart_tx_sink_named(name, sink, echo_stdout) {
                    Ok(())
                } else {
                    Err(format!(
                        "run manifest declares the board console `debug_uart: {name}`, but this \
                         bus has no such UART. Fix the board's console declaration rather than \
                         letting the twin show a different console than the hardware."
                    ))
                }
            }
            HostConsole::UsbSerialJtag => {
                if self.attach_usb_serial_jtag_sink_echo(sink, echo_stdout) {
                    Ok(())
                } else {
                    Err(format!(
                        "run manifest declares the board console `debug_uart: {USB_SERIAL_JTAG}`, \
                         but this chip has no USB-Serial-JTAG block. Only the ESP32-C3 and -S3 \
                         have one; a classic ESP32 or a Cortex-M board must name its UART."
                    ))
                }
            }
        }
    }

    /// Attach the run's console capture by the rule the single-chip
    /// `labwired test` run applies for `path`. The CLI and a world node both
    /// call this, so a node captures exactly what the same firmware captures
    /// alone. Returns the fallbacks taken, for the caller to log.
    ///
    /// * [`ConsoleBootPath::Elf`]: the declared UART (else every UART), plus
    ///   Arduino USB-CDC `Serial` on USB-Serial-JTAG; undeclared folds UART0
    ///   and USB-Serial-JTAG through one merge so ROM-mirrored text prints once.
    /// * [`ConsoleBootPath::RomBoot`]: a declared UART stays UART-only (a
    ///   bridge-chip board must not mix CDC in); USB-Serial-JTAG is tapped when
    ///   declared, and merged with UART0 when undeclared.
    ///
    /// [`ConsoleBootPath::Elf`]: crate::console::ConsoleBootPath::Elf
    /// [`ConsoleBootPath::RomBoot`]: crate::console::ConsoleBootPath::RomBoot
    pub fn attach_run_console(
        &mut self,
        console: &crate::console::HostConsole,
        path: crate::console::ConsoleBootPath,
        sink: Arc<Mutex<Vec<u8>>>,
        echo_stdout: bool,
    ) -> Vec<String> {
        use crate::console::{ConsoleBootPath, HostConsole, USB_SERIAL_JTAG};
        let mut notes = Vec::new();
        let named_or_all = |bus: &mut Self, name: &str, notes: &mut Vec<String>| {
            if !bus.attach_uart_tx_sink_named(name, sink.clone(), echo_stdout) {
                notes.push(format!(
                    "debug_uart '{name}' did not resolve to a UART peripheral; falling back to all UARTs"
                ));
                bus.attach_uart_tx_sink(sink.clone(), echo_stdout);
            }
        };
        let undeclared = matches!(console, HostConsole::Undeclared);
        match path {
            ConsoleBootPath::Elf => {
                match console {
                    HostConsole::Undeclared => self.attach_uart_tx_sink(sink.clone(), echo_stdout),
                    named => named_or_all(self, named.label(), &mut notes),
                }
                let merged = undeclared && self.attach_merged_esp_console(sink.clone());
                if !merged {
                    self.attach_usb_serial_jtag_sink_echo(sink, echo_stdout);
                }
            }
            ConsoleBootPath::RomBoot => {
                match console {
                    HostConsole::UsbSerialJtag => {}
                    HostConsole::Uart(name) => named_or_all(self, name, &mut notes),
                    HostConsole::Undeclared => self.attach_uart_tx_sink(sink.clone(), echo_stdout),
                }
                let merged = undeclared && self.attach_merged_esp_console(sink.clone());
                let usj = matches!(console, HostConsole::UsbSerialJtag);
                let tapped = (usj || undeclared)
                    && !merged
                    && self.attach_usb_serial_jtag_sink(sink.clone());
                if usj && !tapped {
                    notes.push(format!(
                        "debug_uart '{USB_SERIAL_JTAG}' was declared but this machine has no \
                         USB-Serial-JTAG block; falling back to all UARTs"
                    ));
                    self.attach_uart_tx_sink(sink, echo_stdout);
                }
            }
        }
        notes
    }

    /// Fold UART0 and the USB-Serial-JTAG block into ONE console stream in
    /// `sink`, writing the bytes the ESP mask ROM mirrors onto both consoles
    /// once (see [`crate::console::ConsoleMerge`]). For run paths that show
    /// both consoles in one buffer. Returns false, attaching nothing, unless
    /// the bus has both an ESP `uart0` and a USB-Serial-JTAG block.
    pub fn attach_merged_esp_console(&mut self, sink: Arc<Mutex<Vec<u8>>>) -> bool {
        use crate::console::{ConsoleMerge, MERGE_UART0, MERGE_USB_SERIAL_JTAG, USB_SERIAL_JTAG};
        let (Some(uart0), Some(jtag)) = (
            self.find_peripheral_index_by_name("uart0"),
            self.find_peripheral_index_by_name(USB_SERIAL_JTAG),
        ) else {
            return false;
        };
        // A linked UART0 carries protocol octets: merging it would put them in
        // the console and could suppress matching USB console bytes. Refuse
        // before touching either block, so the caller taps USB-Serial-JTAG
        // alone.
        if self.hosts_link_peer(uart0) {
            return false;
        }
        let merge = ConsoleMerge::new(sink);
        // USB-Serial-JTAG first: if it cannot merge, UART0 is left untouched.
        self.peripherals[jtag]
            .dev
            .set_console_merge(merge.clone(), MERGE_USB_SERIAL_JTAG)
            && self.peripherals[uart0]
                .dev
                .set_console_merge(merge, MERGE_UART0)
    }

    /// True when peripheral `idx` is a UART hosting an inter-chip link (a
    /// protocol peer). Every console-capture path asks here, so none of them
    /// can put link octets into a console.
    fn hosts_link_peer(&mut self, idx: usize) -> bool {
        self.peripherals[idx]
            .dev
            .as_uart_stream_host()
            .is_some_and(|u| u.hosts_protocol_peer())
    }

    /// Route the ESP32-C3/S3 USB-Serial-JTAG block's TX into `sink`.
    /// Returns false when this bus carries no such block.
    pub fn attach_usb_serial_jtag_sink(&mut self, sink: Arc<Mutex<Vec<u8>>>) -> bool {
        self.attach_usb_serial_jtag_sink_echo(sink, false)
    }

    /// [`Self::attach_usb_serial_jtag_sink`] that also echoes the console to
    /// the host's stdout when `echo_stdout` is set.
    pub fn attach_usb_serial_jtag_sink_echo(
        &mut self,
        sink: Arc<Mutex<Vec<u8>>>,
        echo_stdout: bool,
    ) -> bool {
        use crate::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag;
        for p in &mut self.peripherals {
            if p.name != crate::console::USB_SERIAL_JTAG {
                continue;
            }
            let Some(any) = p.dev.as_any_mut() else {
                return false;
            };
            if let Some(jtag) = any.downcast_mut::<UsbSerialJtag>() {
                jtag.set_sink(Some(sink), echo_stdout);
                return true;
            }
            // A declarative register stub answering at 0x6004_3000 is NOT the
            // console — it never drains a byte. Saying "attached" here would be
            // the same silent lie the fallback used to tell.
            return false;
        }
        false
    }

    /// Attach a UART TX capture sink to one named UART peripheral.
    /// Returns false when no matching UART peripheral exists.
    pub fn attach_uart_tx_sink_named(
        &mut self,
        name: &str,
        sink: Arc<Mutex<Vec<u8>>>,
        echo_stdout: bool,
    ) -> bool {
        for p in &mut self.peripherals {
            // A named UART is the console: no USB CDC data joins it.
            p.dev.attach_usb_cdc_console(None);
            if p.dev
                .as_uart_stream_host()
                .is_some_and(|u| u.attach_console_sink(None, false))
            {
                continue;
            }
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            if let Some(uart) = any.downcast_mut::<Uart>() {
                uart.set_sink(None, false);
            } else if let Some(uart) =
                any.downcast_mut::<crate::peripherals::imxrt::lpuart::ImxrtLpuart>()
            {
                uart.set_sink(None, false);
            } else if Self::try_set_esp32_uart_sink(any, None, false) {
                // YAML `type: esp32_uart` installs this model (classic ESP32).
            } else if let Some(uart) = any.downcast_mut::<crate::peripherals::esp_uart::EspUart>() {
                uart.set_sink(None);
            } else if let Some(sercom) =
                any.downcast_mut::<crate::peripherals::sam::sercom_usart::SamSercomUsart>()
            {
                sercom.set_sink(None, false);
            }
        }

        // Resolve the manifest's name to ONE peripheral. An ESP32-S3 bus built
        // by `configure_xtensa_esp32s3` names UART0 `uart0_s3`; the manifest
        // (and the chip yaml) call it `uart0`. Without the alias, the S3 flash
        // boot path refused `debug_uart: uart0` although the UART is there.
        let index = self.uart_index_by_name(name);
        // A UART hosting an inter-chip link carries protocol octets, not
        // console text, even when the board names it as its console. The name
        // resolved, so report it as found and capture nothing; the
        // concrete-model arms below would otherwise re-attach the sink.
        if index.is_some_and(|i| self.hosts_link_peer(i)) {
            tracing::warn!(
                "debug_uart '{name}' hosts an inter-chip link; its bytes stay off the console"
            );
            return true;
        }
        if let Some(p) = index.map(|i| &mut self.peripherals[i]) {
            if p.dev.as_uart_stream_host().is_some_and(|u| {
                !u.hosts_protocol_peer() && u.attach_console_sink(Some(sink.clone()), echo_stdout)
            }) {
                return true;
            }
            let Some(any) = p.dev.as_any_mut() else {
                return false;
            };
            if let Some(uart) = any.downcast_mut::<Uart>() {
                uart.set_sink(Some(sink), echo_stdout);
                return true;
            }
            if let Some(uart) = any.downcast_mut::<crate::peripherals::imxrt::lpuart::ImxrtLpuart>()
            {
                uart.set_sink(Some(sink), echo_stdout);
                return true;
            }
            // The Espressif twin (S3 UART0/1/2, C3 UART0/1) decides at
            // construction whether it is a console, so `echo_stdout` can only
            // silence it here — same as the by-type `attach_uart_tx_sink` path.
            // Real ESP32-classic UART (`type: esp32_uart`). The unnamed
            // `attach_uart_tx_sink` path already knew this model; the named
            // console path (Session `debug_uart: uart0`) did not, so a board
            // whose YAML overlay replaced programmatic UART0 with Esp32Uart
            // was reported as "no such UART". Shared helper so this arm does
            // not add a second `downcast_mut` token.
            if Self::try_set_esp32_uart_sink(any, Some(sink.clone()), echo_stdout) {
                return true;
            }
            if let Some(uart) = any.downcast_mut::<crate::peripherals::esp_uart::EspUart>() {
                uart.set_sink(Some(sink));
                uart.silence_stdout_echo_if(echo_stdout);
                return true;
            }
            if let Some(jtag) =
                any.downcast_mut::<crate::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag>()
            {
                jtag.set_sink(Some(sink), echo_stdout);
                return true;
            }
            if let Some(sercom) =
                any.downcast_mut::<crate::peripherals::sam::sercom_usart::SamSercomUsart>()
            {
                sercom.set_sink(Some(sink), echo_stdout);
                return true;
            }
            return false;
        }
        false
    }

    /// Collect shared RX buffer handles from all UART peripherals on this bus.
    /// The caller can push bytes into these buffers to inject serial input.
    pub fn attach_uart_rx_source(&self) -> Vec<Arc<Mutex<VecDeque<u8>>>> {
        let mut sources = Vec::new();
        for p in &self.peripherals {
            if let Some(rx) = p.dev.uart_rx_source() {
                sources.push(rx);
                continue;
            }
            let Some(any) = p.dev.as_any() else {
                continue;
            };
            if let Some(uart) = any.downcast_ref::<Uart>() {
                sources.push(uart.rx_buffer());
            } else if let Some(uart) = any.downcast_ref::<crate::peripherals::esp_uart::EspUart>() {
                // The Espressif twin (ESP32-S3 UART0/1/2, and the ESP32-C3's
                // UART0/1, which are the same IP) exposes the same handle.
                sources.push(uart.rx_buffer());
            } else if let Some(uarte) =
                any.downcast_ref::<crate::peripherals::nrf52::uarte::Nrf52Uarte>()
            {
                sources.push(uarte.rx_buffer());
            } else if let Some(uarte) =
                any.downcast_ref::<crate::peripherals::nrf54l::uarte::Nrf54lUarte>()
            {
                sources.push(uarte.rx_buffer());
            } else if let Some(sercom) =
                any.downcast_ref::<crate::peripherals::sam::sercom_usart::SamSercomUsart>()
            {
                sources.push(sercom.rx_buffer());
            }
        }
        sources
    }

    /// Resolve a named UART consistently for console, RX and peer operations.
    /// Exact registered names win when both spellings are present. The fallback
    /// is the same bounded S3 instance table already used by console wiring.
    fn uart_index_by_name(&self, name: &str) -> Option<usize> {
        self.find_peripheral_index_by_name(name).or_else(|| {
            super::attach::ESP32S3_UART_INSTANCE_NAMES
                .iter()
                .find(|names| names.contains(&name))
                .and_then(|names| {
                    names
                        .iter()
                        .find_map(|alias| self.find_peripheral_index_by_name(alias))
                })
        })
    }

    /// Deliver `bytes` from the named UART's external peer and re-arm its
    /// scheduler wake. STM32v2 UARTs keep input on the wire until UE and RE
    /// are both enabled; other UART models keep their established queue path.
    ///
    /// Test-script `uart_injections` (and interactive serial) used to only
    /// `extend` the shared queue. Under the event-scheduler an idle EspUart
    /// never ticks and the write-side harvest never runs, so an IRQ-driven
    /// guest (Arduino `HardwareSerial` / ESP-IDF uart driver) never saw the
    /// bytes. Delivering through this path calls [`Self::collect_scheduled_events`]
    /// so `EspUart::take_scheduled_events` can wake, ingest, and raise
    /// `RXFIFO_TOUT` / `RXFIFO_FULL`.
    pub fn deliver_uart_rx_named(&mut self, name: &str, bytes: &[u8]) -> Result<usize, String> {
        let index = self.uart_index_by_name(name).ok_or_else(|| {
            format!("uart_injection: UART peripheral '{name}' not found on the bus")
        })?;
        let delivered = if let Some(result) = self.peripherals[index].dev.inject_uart_rx(bytes) {
            result.map_err(|e| format!("uart_injection '{name}': {e}"))?
        } else {
            let rx = self.attach_uart_rx_source_named(name).ok_or_else(|| {
                format!("uart_injection: UART peripheral '{name}' not found on the bus")
            })?;
            let mut guard = rx
                .lock()
                .map_err(|e| format!("uart_injection '{name}': RX buffer poisoned: {e}"))?;
            guard.extend(bytes.iter().copied());
            bytes.len()
        };
        self.collect_scheduled_events(index);
        self.reconcile_irq_levels_after_write(index);
        Ok(delivered)
    }

    /// Reconcile queue-fed RX interrupt levels after a host has filled shared
    /// UART RX queues. No guest register access or polling is needed to wake
    /// the IRQ.
    pub fn reconcile_rx_irq_levels(&self) {
        for (index, peripheral) in self.peripherals.iter().enumerate() {
            if peripheral.dev.reads_can_deassert_irq() {
                self.reconcile_irq_levels_after_write(index);
            }
        }
    }

    /// Give `bytes` to the far side of the external device `device` that is
    /// attached to the UART `uart` (see `UartStreamDevice::inject_remote`).
    pub fn inject_uart_peer_remote(
        &mut self,
        uart: &str,
        device: &str,
        bytes: &[u8],
    ) -> Result<(), String> {
        let index = self
            .uart_index_by_name(uart)
            .ok_or_else(|| format!("UART peripheral '{uart}' not found on the bus"))?;
        self.peripherals[index]
            .dev
            .as_uart_stream_host()
            .ok_or_else(|| format!("peripheral '{uart}' cannot host UART devices"))?
            .inject_peer_remote(device, bytes)
    }

    /// Check that the UART `uart` hosts an external device `device`.
    pub fn check_uart_peer(&mut self, uart: &str, device: &str) -> Result<(), String> {
        let index = self
            .uart_index_by_name(uart)
            .ok_or_else(|| format!("UART peripheral '{uart}' not found on the bus"))?;
        let ids = self.peripherals[index]
            .dev
            .as_uart_stream_host()
            .ok_or_else(|| format!("peripheral '{uart}' cannot host UART devices"))?
            .peer_ids();
        if ids.iter().any(|id| id == device) {
            return Ok(());
        }
        Err(format!(
            "no device '{device}' is attached to '{uart}' (attached: {})",
            if ids.is_empty() {
                "none".to_string()
            } else {
                ids.join(", ")
            }
        ))
    }

    /// Get the shared RX buffer handle for one named UART peripheral. Returns
    /// `None` when no matching UART peripheral exists on this bus — mirrors
    /// `attach_uart_tx_sink_named`'s by-name resolution. The caller can push
    /// bytes into the returned buffer to inject serial input at any time; a
    /// byte pushed before the firmware has configured or read the UART sits
    /// in the queue rather than being dropped (see `Uart::read`: RX presence
    /// is derived from the queue being non-empty, with no enable gating).
    pub fn attach_uart_rx_source_named(&self, name: &str) -> Option<Arc<Mutex<VecDeque<u8>>>> {
        let p = self.peripherals.get(self.uart_index_by_name(name)?)?;
        // Capability-based UARTs, including i.MX RT LPUART, use the same
        // instance resolution as the legacy concrete models below.
        if let Some(rx) = p.dev.uart_rx_source() {
            return Some(rx);
        }
        let any = p.dev.as_any()?;
        if let Some(uart) = any.downcast_ref::<Uart>() {
            return Some(uart.rx_buffer());
        }
        if let Some(uarte) = any.downcast_ref::<crate::peripherals::nrf52::uarte::Nrf52Uarte>() {
            return Some(uarte.rx_buffer());
        }
        if let Some(uarte) = any.downcast_ref::<crate::peripherals::nrf54l::uarte::Nrf54lUarte>() {
            return Some(uarte.rx_buffer());
        }
        if let Some(sercom) =
            any.downcast_ref::<crate::peripherals::sam::sercom_usart::SamSercomUsart>()
        {
            return Some(sercom.rx_buffer());
        }
        any.downcast_ref::<crate::peripherals::esp_uart::EspUart>()
            .map(|uart| uart.rx_buffer())
    }

    /// Whether this chip's core implements the Cortex-M bit-band feature.
    ///
    /// Bit-band aliasing is an optional feature of the Cortex-M3 and
    /// Cortex-M4 cores only — M0/M0+/M23/M33/M7 do not implement it.
    /// Chips without it may map real peripherals inside the would-be alias
    /// ranges (e.g. STM32H5/WBA M33 parts put GPIO at 0x4202_xxxx), so
    /// translating there would shadow those peripherals.
    ///
    /// A chip yaml without a `core` field keeps the historical default
    /// (enabled on Arm) so pre-existing third-party configs that rely on
    /// bit-band keep working; all in-tree Arm chip configs declare `core`.
    pub(crate) fn chip_has_bit_band(chip: &ChipDescriptor) -> bool {
        // Bit-banding is optional on M3/M4, and the SAMD51 (Cortex-M4F) does
        // not implement it: its APB-C/D bridges map real peripherals in the
        // would-be alias window (TC4/TC5, SERCOM4..7, DAC, QSPI at
        // 0x4200_0000..0x4400_0000, DS60001507F §9.2), so translating there
        // would redirect those registers onto PAC/OSCCTRL at 0x4000_xxxx.
        // Matched by part name so no other M3/M4 chip changes behaviour.
        if chip.name.to_ascii_lowercase().starts_with("atsamd51") {
            return false;
        }
        match chip.core.as_deref() {
            Some(core) => {
                let c = core.trim().to_ascii_lowercase();
                let c = c.strip_prefix("cortex-").unwrap_or(&c);
                matches!(c, "m3" | "m4" | "m4f")
            }
            None => matches!(chip.arch, labwired_config::Arch::Arm),
        }
    }

    /// True when the chip declares an ARMv6-M core (Cortex-M0, M0+, M1).
    /// An absent `core` keeps the ARMv7-M fault register file, as before.
    pub(crate) fn chip_is_armv6m(chip: &ChipDescriptor) -> bool {
        chip.core.as_deref().is_some_and(|core| {
            let c = core.trim().to_ascii_lowercase();
            let c = c.strip_prefix("cortex-").unwrap_or(&c);
            matches!(c, "m0" | "m0+" | "m0plus" | "m1")
        })
    }

    /// True for ARMv8-M Baseline cores, whose AIRCR does not implement
    /// PRIGROUP. The Cortex-M23 is the in-tree core in this profile.
    pub(crate) fn chip_is_armv8m_baseline(chip: &ChipDescriptor) -> bool {
        chip.core.as_deref().is_some_and(|core| {
            let c = core.trim().to_ascii_lowercase();
            let c = c.strip_prefix("cortex-").unwrap_or(&c);
            c == "m23"
        })
    }

    /// Decode an atomic register-alias access. Returns the aligned base
    /// register address and the atomic op when `addr` lands on a `+0x1000`,
    /// `+0x2000` or `+0x3000` alias of a peripheral register in the peripheral
    /// window; `None` for a normal (`+0x0000`) access or any address outside
    /// the window. Which alias is which op is the chip's
    /// [`AtomicAliasFlavour`]; the flavour is `None` for most parts, so this
    /// costs one enum test on their hot path.
    ///
    /// The window spans both the RP2040 APB/AHB-Lite range and the Silicon Labs
    /// Series-2 peripheral ranges, which are NOT one contiguous block: the RM's
    /// peripheral map puts the bulk at `0x4000_0000`, but RADIOAES/SMU at
    /// `0x4400_0000`, LETIMER0/IADC0/VDAC at `0x4900_0000`, HFXO at
    /// `0x4A00_0000`, I2C0/WDOG/EUSART0 at `0x4B00_0000`, SEMAILBOX at
    /// `0x4C00_0000` and MVP at `0x4D00_0000` (EFR32xG26 RM rev 1.0 §4.2.4.1).
    /// A range that stopped at `0x5040_0000` still covers all of them, and the
    /// non-secure aliases at `0x5xxx_xxxx` are a separate mapping this chip
    /// does not declare. The window runs to `0x5050_0000` so the RP2350's
    /// third PIO block (`PIO2_BASE = 0x5040_0000`, rp2350 addressmap.h) gets
    /// its aliases too: pico-sdk's `pio_sm_init` clears EXECCTRL bits through
    /// the `+0x3000` alias, which used to BusFault on PIO2.
    #[inline]
    ///
    /// The RP2040's XIP_SSI (`0x1800_0000`, AHB-Lite) has the aliases too:
    /// stock MicroPython's RAM-resident flash code clears SSIENR through
    /// `0x1800_3008`, which used to BusFault. Nothing else maps there.
    pub fn atomic_alias_redirect(&self, addr: u64) -> Option<(u64, AtomicAliasOp)> {
        const PERIPHERAL_WINDOW: std::ops::Range<u64> = 0x4000_0000..0x5050_0000;
        const XIP_SSI_WINDOW: std::ops::Range<u64> = 0x1800_0000..0x1800_4000;
        // Series-2 radio blocks have the same SET/CLR/TGL layout in both views.
        let radio = matches!(self.atomic_register_aliases, AtomicAliasFlavour::Efr32s2)
            && matches!(addr, 0xa800_4000..=0xa802_3fff | 0xb800_4000..=0xb802_3fff | 0xa802_8000..=0xa802_bfff | 0xb802_8000..=0xb802_bfff | 0xaa00_0000..=0xaa00_3fff | 0xba00_0000..=0xba00_3fff);
        if !radio && !PERIPHERAL_WINDOW.contains(&addr) && !XIP_SSI_WINDOW.contains(&addr) {
            return None;
        }
        let op = self
            .atomic_register_aliases
            .op_for_index((addr >> 12) & 0x3)?;
        Some((addr & !0x3000, op))
    }

    /// Whether the 8 bytes at `addr` form a plausible Cortex-M reset vector:
    /// word[0] (the initial SP) points into RAM and word[1] (the initial PC)
    /// points into flash. Used by `Machine::load_firmware` to decide whether a
    /// candidate vector table (flash base vs. post-stage-2 offset) is the real
    /// one, so a second-stage bootloader (RP2040 boot2) can be skipped.
    pub fn vector_pair_valid(&self, addr: u64) -> bool {
        // A probe: a missing table is an answer, not a fidelity gap.
        let (Some(sp), Some(pc)) = crate::fidelity::unrecorded(|| {
            (
                self.read_u32(addr).ok(),
                self.read_u32(addr.wrapping_add(4)).ok(),
            )
        }) else {
            return false;
        };
        let pc = pc & !1; // strip the Thumb bit
                          // A vector linked into a same-backing mirror (RT500 secure views) is
                          // as valid as one linked at the mirror's target.
        let sp = self.resolve_mem_alias(sp as u64) as u32;
        let pc = self.resolve_mem_alias(pc as u64) as u32;
        // The initial SP is the top of the full-descending stack, conventionally
        // one past the last RAM byte (ram.base + ram.size), so the upper bound
        // is inclusive.
        let in_ram = (sp as u64) >= self.ram.base_addr
            && (sp as u64) <= self.ram.base_addr + self.ram.data.len() as u64;
        let in_flash = (pc as u64) >= self.flash.base_addr
            && (pc as u64) < self.flash.base_addr + self.flash.data.len() as u64;
        in_ram && in_flash
    }

    /// Place a built peripheral on the bus using the descriptor's window size
    /// (default 4KB) and IRQ. Shared by the per-family factory dispatch and the
    /// generic-match path in [`Self::from_config`] so both stay in lockstep.
    pub(crate) fn push_peripheral(
        &mut self,
        p_cfg: &labwired_config::PeripheralConfig,
        mut dev: Box<dyn Peripheral>,
    ) -> anyhow::Result<()> {
        let size = match &p_cfg.size {
            Some(size) => parse_size(size)?,
            None => 0x1000,
        };
        // Attach choke point (walk-free plan Part 1): hand the peripheral the
        // bus's shared cycle clock before it is registered — the `from_config`
        // twin of the same attach in `add_peripheral`, so descriptor-built
        // models (SysTick et al.) get read-side lazy sync too. No-op for the
        // vast majority of models (the default `attach_cycle_clock` discards).
        dev.attach_cycle_clock(self.cycle_clock.clone());
        // Same choke point, same contract: tell the model whether its own-IRQ is
        // wired, so one whose only per-cycle wakeup holds a level-triggered IRQ
        // can stop scheduling itself on a bus where that pend is dropped.
        dev.attach_irq_line(p_cfg.irq);
        dev.attach_cpu_hz(self.cpu_hz);
        // Same choke point again: the ONE universal bus trace. A UART or CAN
        // model has no attachable slave to wrap, so it records for itself —
        // being registered is what gets it the shared ring.
        dev.attach_bus_trace(&p_cfg.id, &self.bus_trace);
        self.peripherals.push(PeripheralEntry {
            name: p_cfg.id.clone(),
            base: p_cfg.base_address,
            size,
            irq: p_cfg.irq,
            dev,
            ticks_remaining: 0,
            // Resolved in a post-pass once every peripheral (incl. the RCC) is
            // on the bus — see `resolve_clock_gates`.
            clock_gate: None,
        });
        Ok(())
    }

    /// Resolve every peripheral's optional `clock:` declaration into a concrete
    /// [`ResolvedClockGate`] — the list of live (controller, register offset, bit)
    /// triples that must all be set, plus an optional SAM GCLK channel. Run as a
    /// post-pass by `from_config` after all peripherals — crucially the clock
    /// controller — are on the bus, so the symbolic `reg` name can be mapped via
    /// [`Peripheral::clock_gate_reg_offset`] regardless of config order.
    ///
    /// A peripheral with no `clock` field is left ungated. A declared gate whose
    /// controller is missing or whose `reg` name the controller doesn't recognise
    /// is a hard config error (a silent "never gate" would mask a typo that lets
    /// unclocked firmware falsely pass), and so is an empty list (a `clock: []`
    /// that gates nothing reads as a gate but is a false pass waiting to happen).
    pub(crate) fn resolve_clock_gates(
        &mut self,
        peripherals: &[labwired_config::PeripheralConfig],
    ) -> anyhow::Result<()> {
        // Asked through `Peripheral::clock_gate_reg_offset`, not a downcast to
        // one concrete model: a downcast to `rcc::Rcc` silently answered `None`
        // for every other vendor's clock unit, so a Silicon Labs CMU or SAM PM
        // could declare gates that never resolved.
        for p_cfg in peripherals {
            let Some(gates) = &p_cfg.clock else { continue };
            let Some(idx) = self.find_peripheral_index_by_name(&p_cfg.id) else {
                continue;
            };
            let declared = gates.as_slice();
            if declared.is_empty() {
                return Err(anyhow::anyhow!(
                    "peripheral '{}' declares an empty clock gate; a gate that \
                     requires nothing gates nothing — drop the `clock:` key or \
                     list the RCC bits the peripheral really needs",
                    p_cfg.id
                ));
            }
            let mut requires = Vec::with_capacity(declared.len());
            for gate in declared {
                let controller_name = gate.controller.as_str();
                // Named controller first; default `"rcc"` still means "the chip's
                // clock controller" so EFR32 `cmu` / GD32 `rcu` configs keep
                // working without renaming the peripheral.
                let controller_idx =
                    self.find_peripheral_index_by_name(controller_name)
                        .or_else(|| {
                            if controller_name.eq_ignore_ascii_case("rcc") {
                                self.rcc_idx
                            } else {
                                None
                            }
                        });
                let Some(controller_idx) = controller_idx else {
                    return Err(anyhow::anyhow!(
                        "peripheral '{}' declares clock gate controller '{}' which is \
                         not registered on the bus",
                        p_cfg.id,
                        controller_name
                    ));
                };
                let Some(reg_offset) = self.peripherals[controller_idx]
                    .dev
                    .clock_gate_reg_offset(&gate.reg)
                else {
                    return Err(anyhow::anyhow!(
                        "peripheral '{}' declares clock gate reg '{}' which controller \
                         '{}' does not expose (no such enable register, or controller \
                         type is not a known clock model)",
                        p_cfg.id,
                        gate.reg,
                        controller_name
                    ));
                };
                requires.push(RccClockBit {
                    controller_idx,
                    reg_offset,
                    bit: gate.bit,
                    active_low: gate.active_low,
                });
            }
            let gclk_id = p_cfg
                .config
                .get("gclk_id")
                .and_then(|v| v.as_u64())
                .map(|n| n as u8);
            let gclk_idx = if gclk_id.is_some() {
                let by_name = self.find_peripheral_index_by_name("gclk");
                let by_type = self.peripherals.iter().position(|p| {
                    p.dev
                        .as_any()
                        .and_then(|a| a.downcast_ref::<crate::peripherals::sam_clock::SamGclk>())
                        .is_some()
                });
                let Some(gclk_idx) = by_name.or(by_type) else {
                    return Err(anyhow::anyhow!(
                        "peripheral '{}' declares config.gclk_id but no GCLK peripheral \
                         (id \"gclk\" or type sam_gclk) is registered on the bus",
                        p_cfg.id
                    ));
                };
                Some(gclk_idx)
            } else {
                None
            };
            self.peripherals[idx].clock_gate = Some(ResolvedClockGate {
                requires,
                gclk_id,
                gclk_idx,
                reset_asserted: false,
            });
        }
        Ok(())
    }

    /// Resolve every peripheral's optional `config.clock_select: { controller,
    /// reg }`: hand the model a live mirror of the controller register that
    /// selects its SOURCE clock (the ESP32-C6 LEDC reads
    /// `PCR.LEDC_SCLK_CONF`). Through [`Peripheral::clock_select_cell`] and
    /// [`Peripheral::attach_clock_select_cell`], not a downcast. A missing
    /// controller, an unknown register, or a model that takes no mirror is a
    /// hard config error: a silently unwired select reads as a 0 Hz source.
    pub(crate) fn resolve_clock_selects(
        &mut self,
        peripherals: &[labwired_config::PeripheralConfig],
    ) -> anyhow::Result<()> {
        for p_cfg in peripherals {
            let Some(sel) = p_cfg.config.get("clock_select") else {
                continue;
            };
            let field = |k: &str| sel.get(k).and_then(|v| v.as_str());
            let (Some(controller), Some(reg)) = (field("controller"), field("reg")) else {
                return Err(anyhow::anyhow!(
                    "peripheral '{}' config.clock_select needs string `controller` and `reg`",
                    p_cfg.id
                ));
            };
            let Some(idx) = self.find_peripheral_index_by_name(&p_cfg.id) else {
                continue;
            };
            let Some(ctl_idx) = self.find_peripheral_index_by_name(controller) else {
                return Err(anyhow::anyhow!(
                    "peripheral '{}' config.clock_select controller '{}' is not on the bus",
                    p_cfg.id,
                    controller
                ));
            };
            let Some(cell) = self.peripherals[ctl_idx].dev.clock_select_cell(reg) else {
                return Err(anyhow::anyhow!(
                    "peripheral '{}' config.clock_select: controller '{}' has no register '{}'",
                    p_cfg.id,
                    controller,
                    reg
                ));
            };
            if !self.peripherals[idx].dev.attach_clock_select_cell(cell) {
                return Err(anyhow::anyhow!(
                    "peripheral '{}' declares config.clock_select but its model takes none",
                    p_cfg.id
                ));
            }
        }
        Ok(())
    }

    pub fn signal_nvic_irq(&self, irq: u32) {
        if let Some(nvic) = &self.nvic {
            if irq >= 16 {
                let idx = (irq / 32) as usize;
                let bit = irq % 32;
                if idx < nvic.ispr.len() {
                    nvic.pend(idx, 1 << bit);
                }
            } else {
                // Core exceptions are handled differently if needed,
                // but signal_nvic_irq is mostly for external IRQs.
                tracing::warn!("signal_nvic_irq called for core exception {}", irq);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn drain_rtt_output_is_empty_without_a_model() {
        let bus = SystemBus::new();
        assert!(bus.drain_rtt_output().is_empty());
    }

    #[test]
    fn write_rtt_down_without_a_model_accepts_nothing() {
        let mut bus = SystemBus::new();
        assert_eq!(bus.write_rtt_down(0, b"x"), 0);
    }

    #[test]
    fn drain_rtt_output_forwards_the_attached_model_sink() {
        let mut bus = SystemBus::new();
        bus.attach_segger_rtt(None);
        let sink = Arc::new(Mutex::new(Vec::new()));
        assert!(bus.attach_rtt_sink(Some(sink.clone()), false));
        sink.lock().unwrap().extend_from_slice(b"rtt");
        assert_eq!(bus.drain_rtt_output(), b"rtt");
        assert!(bus.drain_rtt_output().is_empty());
    }

    #[test]
    fn replace_or_add_peripheral_at_replaces_by_base_and_rebuilds_routing() {
        use crate::peripherals::stub::StubPeripheral;

        let mut bus = SystemBus::new();
        // `SystemBus::new()` seeds four test peripherals; only the delta
        // matters here.
        let before = bus.peripherals.len();
        bus.add_peripheral(
            "placeholder",
            0x4000_0000,
            0x100,
            None,
            Box::new(StubPeripheral::new(0)),
        );
        assert_eq!(bus.peripherals.len(), before + 1);

        // The core-tied ARM blocks are matched by architectural address even
        // when an earlier builder gave them another name. A block that merely
        // appends would leave two devices on one window and the routing cache
        // pointing at the first.
        bus.replace_or_add_peripheral_at(
            "renamed",
            0x4000_0000,
            0x200,
            Some(7),
            Box::new(StubPeripheral::new(0xAA)),
        );

        assert_eq!(
            bus.peripherals.len(),
            before + 1,
            "base match must replace, not append"
        );
        let idx = bus
            .find_peripheral_index_by_name("renamed")
            .expect("the replacement kept its name");
        assert_eq!(bus.peripherals[idx].size, 0x200);
        assert_eq!(bus.peripherals[idx].irq, Some(7));
        // The widened window is only visible if `rebuild_peripheral_ranges`
        // ran after the replacement.
        assert_eq!(bus.find_peripheral_index(0x4000_01F0), Some(idx));
    }

    #[test]
    fn replace_or_add_peripheral_at_keeps_a_resolved_clock_gate() {
        use crate::bus::{RccClockBit, ResolvedClockGate};
        use crate::peripherals::stub::StubPeripheral;

        let mut bus = SystemBus::new();
        bus.add_peripheral(
            "gated",
            0x4000_0000,
            0x100,
            None,
            Box::new(StubPeripheral::new(0)),
        );
        let idx = bus.find_peripheral_index_by_name("gated").unwrap();
        bus.peripherals[idx].clock_gate = Some(ResolvedClockGate {
            requires: vec![RccClockBit {
                controller_idx: 0,
                reg_offset: 0x18,
                bit: 3,
                active_low: false,
            }],
            gclk_id: None,
            gclk_idx: None,
            reset_asserted: false,
        });

        // Gates are resolved before `configure_cortex_m` swaps the core-tied
        // models in by base; the swap must not silently ungate the window.
        bus.replace_or_add_peripheral_at(
            "gated",
            0x4000_0000,
            0x100,
            None,
            Box::new(StubPeripheral::new(0xAA)),
        );
        let idx = bus.find_peripheral_index_by_name("gated").unwrap();
        let gate = bus.peripherals[idx]
            .clock_gate
            .as_ref()
            .expect("base-matched replacement must keep the resolved clock gate");
        assert_eq!(gate.requires.len(), 1);
        assert_eq!(gate.requires[0].bit, 3);
    }
}
