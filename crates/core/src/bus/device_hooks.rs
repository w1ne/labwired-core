// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! External-device tick service and GPIO write-hooks (HC-SR04, TM1637, SPI D/C) + clock-gating probe.

use super::*;

impl SystemBus {
    /// Earliest waveform deadline, recomputed against the current grid.
    pub(crate) fn next_resident_edge_deadline_cycle(&self) -> Option<u64> {
        // `min()` over an empty iterator is `None`, so this is the same answer
        // without the interval lookup. Worth the line because the plan path
        // lost its `#[cfg(feature = "event-scheduler")]` guard and now asks
        // this once per instruction in step mode.
        if self.gpio_devices.is_empty() {
            return None;
        }
        let interval = DevicePins::peripheral_tick_interval(self);
        self.gpio_devices
            .iter()
            .filter_map(|device| device.next_edge_deadline_cycle(self.current_cycle, interval))
            .min()
    }

    /// The single due-edge service point, independent of ordinary tick work
    /// (`Machine::advance` runs it at every boundary; tests driving a bare bus
    /// call it after the tick).
    pub fn service_resident_scheduled_edges(&mut self) {
        let now = self.current_cycle;
        let interval = DevicePins::peripheral_tick_interval(self);
        self.with_gpio_devices(|bus, devices| {
            for device in devices {
                device.service_scheduled_edges(bus, now, interval);
            }
        });
    }

    /// Service every bus-resident GPIO-stimulus device (DHT22 / rotary encoder /
    /// keypad — the [`BusResidentDevice`](crate::bus::BusResidentDevice)s) for
    /// one tick, in registration order, driving each device's input-register
    /// pins for `self.current_cycle`. Each device touches the bus only on a
    /// level transition (via [`drive_idr_bit`](Self::drive_idr_bit)), so an idle
    /// device costs no bus accesses. No-op when none are wired.
    ///
    /// The devices need `&mut self` (the bus) to reach register IO while they
    /// themselves live in `self.gpio_devices`, so the list is `mem::take`-n out
    /// for the pass and put back afterwards — nothing serviced here mutates
    /// `gpio_devices`, so the swap is transparent.
    ///
    /// Replaces the former three separate passes (`service_dht22` /
    /// `service_rotary_encoders` / `service_keypads`); the three device types
    /// drive DISJOINT pins, so merging their passes into one insertion-ordered
    /// pass leaves every register's final value unchanged.
    /// **Tier-2 device pin drive.** Collect every declarative I²C / SPI device's
    /// queued `(role, level)` transitions and put them on their pads.
    ///
    /// Two phases on purpose. Phase one walks the controllers, which each hand
    /// back what their attached devices queued; phase two writes the pads. They
    /// cannot be one loop because both borrow the bus — and keeping them apart
    /// is also what makes the pad write go through the ordinary
    /// [`DevicePins`](crate::bus::DevicePins) methods rather than a second,
    /// wider path into the peripheral table.
    ///
    /// Early-outs on a bus with no such device, which is almost every bus.
    #[inline]
    pub(crate) fn service_device_pin_drives(&mut self) {
        if self.has_device_pin_destinations() {
            self.service_bound_device_pin_drives();
        }
    }

    /// A direct device-to-device wire needs the same queue drain as an MCU pad.
    #[inline]
    pub(crate) fn has_device_pin_destinations(&self) -> bool {
        !self.device_pin_pads.is_empty() || !self.device_output_observers.is_empty()
    }

    // Keep the common path for systems without device-output bindings small.
    // Bound systems still service their outputs on every tick.
    #[cold]
    #[inline(never)]
    fn service_bound_device_pin_drives(&mut self) {
        let mut drives: Vec<(String, String, bool)> = Vec::new();
        for entry in self.peripherals.iter_mut() {
            entry.dev.drain_attached_pin_drives(&mut drives);
        }
        if drives.is_empty() {
            return;
        }
        for (device_id, role, raw_level) in drives {
            // Device-to-device wires are first-class: notify every sink that
            // names this source role without inventing an MCU pad. One expander
            // output may fan out to several loads, exactly as one copper net can.
            let now = self.current_cycle;
            for binding in self.device_output_observers.iter_mut().filter(|binding| {
                binding.source_device_id == device_id && binding.source_role == role
            }) {
                let from = binding.previous_level;
                binding.previous_level = raw_level;
                if from != raw_level {
                    binding
                        .observer
                        .on_pin_change(binding.observer_pin, from, raw_level, now);
                }
            }

            // The same source role may also be connected to one or more MCU
            // input pads. Resolve each destination independently.
            let pads: Vec<_> = self
                .device_pin_pads
                .iter()
                .filter(|p| p.device_id == device_id && p.role == role)
                .cloned()
                .collect();
            let driver = crate::bus::open_drain::OpenDrainDriver { device_id, role };
            for pad in pads {
                let pad_level = if self
                    .device_open_drain_nets
                    .contains_pad((pad.addr, pad.bit))
                {
                    self.device_open_drain_nets
                        .drive((pad.addr, pad.bit), &driver, raw_level)
                        .expect("open-drain pad bindings register every driver")
                } else {
                    raw_level
                };
                // BOTH SEAMS: STM32 samples its input register; the read-only-IN
                // models (EFR32, SAM, ESP32-C3) sample the external input seam.
                let _ = crate::bus::DevicePins::drive_input_bit(self, pad.addr, pad.bit, pad_level);
                crate::bus::DevicePins::drive_idr_bit(self, pad.addr, pad.bit, pad_level);
            }
        }
    }

    /// Hand every timer-input edge the GPIO port at `gpio_idx` recorded to its
    /// timer, stamped with `current_cycle` — the engine cycle at which the
    /// outside world moved the pad. A scheduled device edge (HC-SR04 ECHO,
    /// a `timing: exact` schedule) is serviced AT its deadline cycle, so the
    /// timer latches CNT as of the edge itself, not as of the next firmware
    /// read.
    ///
    /// The timer is scheduler-synced first (processing any filtered edge due
    /// by now), then its fresh event deadline is harvested: a capture with
    /// CCxIE set pends the NVIC line one cycle later, exactly like an MMIO
    /// write that arms an interrupt.
    pub fn deliver_timer_input_edges(&mut self, gpio_idx: usize) {
        if !self.timer_capture_wired || gpio_idx >= self.peripherals.len() {
            return;
        }
        let edges = self.peripherals[gpio_idx].dev.take_timer_input_edges();
        for edge in edges {
            if edge.timer >= self.peripherals.len() {
                continue;
            }
            // Scheduler sync without a feature fork: `sync_to` is a no-op on a
            // walk-driven timer.
            let now = self.current_cycle;
            if self.peripherals[edge.timer].dev.uses_scheduler() {
                self.peripherals[edge.timer].dev.sync_to(now);
            }
            if self.peripherals[edge.timer]
                .dev
                .timer_input_edge(edge.ti, edge.level, now)
            {
                self.collect_scheduled_events(edge.timer);
            }
        }
    }

    /// Level reconcile at the READ choke, for the sources whose status flag a
    /// READ clears (an STM32 timer channel in input-capture mode: reading
    /// CCRx clears CCxIF). Mirrors the write-choke reconcile: without it the
    /// event chain's last per-cycle re-pend, set while the handler was still
    /// running, survives the read that deasserted the line and re-enters the
    /// handler once. Only a DROP is applied here — a read never pends.
    #[inline]
    pub(crate) fn reconcile_level_after_read(&self, idx: usize) {
        let p = &self.peripherals[idx];
        if !p.dev.reads_can_deassert_irq() {
            return;
        }
        if let Some(irq) = p.irq {
            if p.dev.irq_line_level() == Some(false) && !self.route_irq_input_level(idx, irq, false)
            {
                self.reconcile_line_level(idx, irq, false);
            }
        }
        p.dev.irq_line_levels(&mut |irq, level| {
            if !level {
                self.reconcile_line_level(idx, irq, false);
            }
        });
    }

    /// Drive an external input level on `pin` of the GPIO peripheral at bus
    /// index `idx`; see [`Self::set_pad_external`]. Every caller that holds a
    /// peripheral index instead of an input-register address (browser board
    /// I/O, session bindings, motor feedback, a world `gpio_net`) goes through
    /// here so edge sinks and a timer on that pad see the edge.
    pub fn set_peripheral_gpio_input(&mut self, idx: usize, pin: u8, level: bool) -> bool {
        self.set_pad_external(idx, pin, crate::pins::External::Level(level))
            .is_some()
    }

    /// Present `ext` to `pin` of the pin port at bus index `idx`
    /// ([`PinPort::set_external`](crate::pins::PinPort::set_external)), then
    /// fan the input change out: to every edge sink by the port's
    /// [`PortId`](crate::pins::PortId) (STM32 EXTI through
    /// [`Peripheral::gpio_input_edge`](crate::Peripheral::gpio_input_edge)),
    /// to a timer input routed to the pad, to a peripheral line routed to the
    /// pad, and to the port's own scheduler-driven interrupt logic (the
    /// ESP32-family GPIO matrix line, RP2040 IO_BANK0 through the SIO's wake
    /// owner). `None` when the pad cannot take input.
    pub fn set_pad_external(
        &mut self,
        idx: usize,
        pin: u8,
        ext: crate::pins::External,
    ) -> Option<crate::pins::InputChange> {
        let p = self.peripherals.get_mut(idx)?;
        let change = match p.dev.pins_mut() {
            Some(port) => port.set_external(pin, ext),
            // A peripheral that takes input levels without owning pads
            // through the pin interface (none in tree; kept so a plugin that
            // only implements the old hook keeps working).
            None => {
                let level = ext.level()?;
                let before = p.dev.read_gpio_input(pin);
                p.dev.set_gpio_input(pin, level).then(|| {
                    let after = p.dev.read_gpio_input(pin).unwrap_or(level);
                    crate::pins::InputChange {
                        before: before.unwrap_or(after),
                        after,
                    }
                })
            }
        };
        if let (Some(change), Some(port)) = (change, self.pin_port_id(idx)) {
            if change.changed() {
                self.fan_out_pad_edge(port, pin, change);
            }
        }
        self.deliver_timer_input_edges(idx);
        // A GPIO model whose interrupt is delivered by the event scheduler
        // arms it here, exactly as after an MMIO write: an edge from outside
        // is not a write, and nothing else would.
        if change.is_some() {
            self.collect_scheduled_events(idx);
        }
        self.observe_gpio_edges_if_live();
        self.deliver_wire_input_edges(idx);
        // A GPIO pad transition may latch a peripheral-local level interrupt
        // (CMSDK AHB GPIO INTSTATUS is the current user). Unlike a timer event,
        // this source is fully determined by the new pad state, so reconcile
        // it at the same boundary as an MMIO write instead of waiting for a
        // per-cycle peripheral walk.
        if change.is_some() {
            self.reconcile_irq_levels_after_write(idx);
            self.service_physical_pad_watchers();
        }
        change
    }

    /// Hand the output edges the peripheral at `idx` produced (a comparator
    /// changing state) to every EXTI as internal-line edges. One length test
    /// on chips without such a peripheral.
    pub(crate) fn deliver_exti_line_edges(&mut self, idx: usize) {
        if self.exti_line_driver_indices.is_empty() || !self.exti_line_driver_indices.contains(&idx)
        {
            return;
        }
        let mut edges = Vec::new();
        self.peripherals[idx].dev.take_exti_line_edges(&mut edges);
        for (line, before, after) in edges {
            for sink in 0..self.peripherals.len() {
                if self.peripherals[sink]
                    .dev
                    .exti_internal_line_edge(line, before, after)
                {
                    self.peripherals[sink].ticks_remaining = 0;
                    self.collect_scheduled_events(sink);
                    self.refresh_bus_tick_index(sink);
                    self.refresh_legacy_tick_index(sink);
                }
            }
        }
    }

    /// Drive the analog level on pad `pad` (a chip `pins:` label), in
    /// millivolts, into everything that samples it: the ADC channel the chip
    /// descriptor's `analog_pins:` assigns, and every peripheral that takes
    /// the pad continuously ([`crate::Peripheral::set_analog_pad_input`], an
    /// analog comparator). A comparator output edge this causes reaches the
    /// EXTI at once. Returns whether anything took the level.
    pub fn set_analog_pad_mv(&mut self, pad: &str, millivolts: u16) -> bool {
        let pad = pad.to_ascii_uppercase();
        let mut took = match self.analog_pin_map.get(&pad).cloned() {
            Some((adc, channel)) => self.seed_adc_channel(&adc, channel, millivolts),
            None => false,
        };
        for idx in 0..self.peripherals.len() {
            if self.peripherals[idx]
                .dev
                .set_analog_pad_input(&pad, millivolts)
            {
                took = true;
                self.deliver_exti_line_edges(idx);
            }
        }
        took
    }

    /// The [`PortId`](crate::pins::PortId) the port at bus index `idx` was
    /// given when it was attached (see `rebuild_peripheral_ranges`).
    pub fn pin_port_id(&self, idx: usize) -> Option<crate::pins::PortId> {
        self.pin_port_ids.get(idx).copied().flatten()
    }

    /// Hand an input change of pad `pin` of port `port` to every edge sink.
    fn fan_out_pad_edge(
        &mut self,
        port: crate::pins::PortId,
        pin: u8,
        change: crate::pins::InputChange,
    ) {
        // The F1/F4 EXTI takes its port select from AFIO / SYSCFG; asked once
        // per edge, only for pads EXTI can see.
        let line_source = if pin < 16 {
            self.peripherals
                .iter()
                .find_map(|p| p.dev.exti_line_source(pin))
        } else {
            None
        };
        for sink in 0..self.peripherals.len() {
            let pending = self.peripherals[sink].dev.gpio_input_edge(
                port.0,
                pin,
                change.before,
                change.after,
                line_source,
            );
            if pending {
                self.collect_scheduled_events(sink);
            }
            // A sink may defer the edge to `tick_with_bus` (the SAMD51 EIC
            // checks clocks and the pad mux there). An edge is not an MMIO
            // write, so nothing else would add it to the bus-tick set.
            self.refresh_bus_tick_index(sink);
        }
    }

    /// Hand the outside levels GPIO port `gpio_idx` collected on pads routed
    /// to peripheral lines to the peripherals owning those lines
    /// ([`crate::Peripheral::wire_input_edge`]). Inert (one flag test) until
    /// a world `gpio_net` puts a pad on a net.
    pub fn deliver_wire_input_edges(&mut self, gpio_idx: usize) {
        if !self.wire_inputs_live || gpio_idx >= self.peripherals.len() {
            return;
        }
        let edges = self.peripherals[gpio_idx].dev.take_wire_input_edges();
        if edges.is_empty() {
            return;
        }
        // An owner may answer an edge on the same pad within this cycle (an
        // I²C master starting on a bus it just saw go free, a target
        // stretching the SCL it just saw fall). The port has already
        // reported the pad's new input at the tap's provisional clock, which
        // can be a cycle past `now`; bracket the answers so the port
        // reports the pad's drive again after them, or the net would take
        // the earlier report as the last word.
        if let Some(port) = self.peripherals[gpio_idx].dev.pins_mut() {
            crate::pins::watch_begin(port);
        }
        for edge in edges {
            let owner = self.peripherals.iter().position(|p| {
                p.dev
                    .wire_lines()
                    .is_some_and(|lines| std::ptr::eq(lines, &*edge.cell))
            });
            let Some(owner) = owner else {
                continue;
            };
            let now = self.current_cycle;
            // A scheduler-driven owner catches up to now first. Only under the
            // scheduler: on the walk the owner is already ticked to now, and a
            // second advance would run its engine twice.
            #[cfg(feature = "event-scheduler")]
            self.sync_scheduler_peripheral(owner);
            if self.peripherals[owner]
                .dev
                .wire_input_edge(edge.line, edge.level, now)
            {
                self.collect_scheduled_events(owner);
            }
            // The edge may have given the owner EasyDMA work (an nRF slave
            // ending a transaction): keep the bus-tick set in step.
            self.refresh_bus_tick_index(owner);
        }
        if let Some(port) = self.peripherals[gpio_idx].dev.pins_mut() {
            crate::pins::watch_end(port);
        }
    }

    /// Borrow `self.gpio_devices` out of the bus for a pass so devices can
    /// access `&mut Self` through [`DevicePins`], restoring the list afterwards
    /// and flushing any deferred physical-pad watcher notifications raised
    /// while the list was borrowed.
    pub(crate) fn with_gpio_devices(
        &mut self,
        f: impl FnOnce(&mut Self, &mut [Box<dyn BusResidentDevice>]),
    ) {
        if self.gpio_devices.is_empty() {
            return;
        }
        let mut devices = std::mem::take(&mut self.gpio_devices);
        let was_borrowed = self.gpio_devices_borrowed;
        self.gpio_devices_borrowed = true;
        f(self, &mut devices);
        self.gpio_devices = devices;
        self.gpio_devices_borrowed = was_borrowed;
        if !self.gpio_devices_borrowed && self.physical_pad_watchers_dirty {
            self.service_physical_pad_watchers_cold();
        }
    }

    pub(crate) fn service_gpio_devices(&mut self) {
        let now = self.current_cycle;
        // Edge/stimulus-clocked residents (`needs_per_cycle_service == false`)
        // already run from the MMIO write hook and from `flush_gpio_device_inputs`.
        // Re-servicing them every tick was pure host cost with no behavioural
        // effect (displays, pybadge buttons). Open-drain matrix parts (keypad)
        // stay on this walk.
        self.with_gpio_devices(|bus, devices| {
            for device in devices {
                if device.needs_per_cycle_service() || device.watches_physical_pads() {
                    device.service(bus, now);
                }
            }
        });
    }

    /// Service passive physical-pad watchers after an external pad change,
    /// pad-claim route change, or routed peripheral wire event.
    /// Cheap half: a single check when no GPIO devices are attached.
    #[inline]
    pub(crate) fn service_physical_pad_watchers(&mut self) {
        if self.gpio_devices_borrowed {
            self.physical_pad_watchers_dirty = true;
            return;
        }
        if self.gpio_devices.is_empty() {
            return;
        }
        self.service_physical_pad_watchers_cold();
    }

    #[inline(never)]
    fn service_physical_pad_watchers_cold(&mut self) {
        self.physical_pad_watchers_dirty = false;
        if !self.gpio_devices.iter().any(|d| d.watches_physical_pads()) {
            return;
        }
        let now = self.current_cycle;
        let mut devices = std::mem::take(&mut self.gpio_devices);
        let was_borrowed = self.gpio_devices_borrowed;
        self.gpio_devices_borrowed = true;
        const MAX_WATCHER_SETTLE_PASSES: usize = 16;
        let max_passes = devices.len().max(MAX_WATCHER_SETTLE_PASSES);
        for _ in 0..max_passes {
            self.physical_pad_watchers_dirty = false;
            for device in &mut devices {
                if device.watches_physical_pads() {
                    device.service_edge(self, now);
                }
            }
            if !self.physical_pad_watchers_dirty {
                break;
            }
        }
        if self.physical_pad_watchers_dirty {
            tracing::warn!(
                "physical pad watchers did not settle within {max_passes} passes at cycle {now}"
            );
        }
        self.gpio_devices = devices;
        self.gpio_devices_borrowed = was_borrowed;
        self.physical_pad_watchers_dirty = false;
    }

    /// Write-hook for a bus-resident device that is clocked by FIRMWARE rather
    /// than by the tick: after an MMIO write to peripheral `idx`, service every
    /// device that named an output-register address this peripheral hosts.
    ///
    /// This is the generic form of the three bespoke hooks that preceded it —
    /// `maybe_clock_hx711`, `maybe_clock_tm1637` and `maybe_sample_seven_segment`,
    /// each one part's private copy of it, with its own typed `Vec` on the bus.
    /// All three are gone; see
    /// [`BusResidentDevice::edge_service_addrs`] for why a tick-only pass loses
    /// edges: the device sees the pad after firmware has already moved it back.
    ///
    /// The pads a device DRIVES still go out through the narrowed
    /// [`DevicePins`](crate::bus::DevicePins) port, exactly as they do on the
    /// tick pass — this changes WHEN `service` runs, not what it may touch.
    /// Cheap half, inlined into the write paths. See the note on
    /// `notify_peripheral_store`: with no GPIO devices attached the body was
    /// already unreachable and only the call remained.
    #[inline]
    pub(crate) fn maybe_service_edge_driven_gpio_devices(&mut self, idx: usize) {
        // A select pad of an analog mux may have moved: re-route before the
        // next instruction can start a conversion.
        self.route_analog_muxes_on_write(idx);
        // A chip-select pad may have moved: deliver the CS edge before the
        // next SPI frame.
        self.route_spi_cs_on_write(idx);
        // A write into a GPIO port can move its input word (OUT/DIR/PIN_CNF):
        // raise the edge for the pad now, not at the next tick.
        if self.gpio_edge_observers && self.is_edge_watched_gpio_port(idx) {
            self.observe_gpio_edges_if_live();
        }
        // A store to a GPIO input register (a device driving a pad through
        // `drive_idr_bit`) is an external edge like `set_gpio_input`.
        if self.timer_capture_wired {
            self.deliver_timer_input_edges(idx);
        }
        if self.wire_inputs_live {
            self.deliver_wire_input_edges(idx);
        }
        if self.gpio_devices.is_empty() {
            return;
        }
        self.service_edge_driven_gpio_devices_cold(idx);
    }

    /// The body. Outlined so a bus with no GPIO devices pays one length check.
    #[inline(never)]
    fn service_edge_driven_gpio_devices_cold(&mut self, idx: usize) {
        // Cheap gate: almost every bus has no edge-driven device at all, and
        // this runs on every MMIO write.
        if !self
            .gpio_devices
            .iter()
            .any(|d| d.service_on_any_peripheral_write() || !d.edge_service_addrs().is_empty())
        {
            return;
        }
        let now = self.current_cycle;
        let (base, size) = (self.peripherals[idx].base, self.peripherals[idx].size);
        self.with_gpio_devices(|bus, devices| {
            for device in devices {
                // An address outside the written peripheral's window cannot be
                // hosted by it; only an address inside it needs the routing
                // lookup (a narrower window may still own it). This keeps the
                // lookup off the writes to every other peripheral.
                let hosted = device.service_on_any_peripheral_write()
                    || device.edge_service_addrs().iter().any(|a| {
                        a.wrapping_sub(base) < size && bus.find_peripheral_index(*a) == Some(idx)
                    });
                if hosted {
                    device.service_edge(bus, now);
                }
            }
        });
    }

    /// Set or clear a single bit of a GPIO input (IDR) register, writing back
    /// only when the bit actually changes. Shared by every
    /// [`BusResidentDevice`](crate::bus::BusResidentDevice)'s `service` impl.
    pub(crate) fn drive_idr_bit(&mut self, idr_addr: u64, bit: u8, high: bool) {
        let idr = self.read_u32(idr_addr).unwrap_or(0);
        let new_idr = if high {
            idr | (1 << bit)
        } else {
            idr & !(1 << bit)
        };
        if new_idr != idr {
            let _ = self.write_u32(idr_addr, new_idr);
        }
    }

    /// Before an SPI transfer, refresh the D/C level of any attached
    /// display that observes a D/C GPIO line (e.g. the PCD8544 Nokia 5110)
    /// by reading the driving GPIO's output bit. No-op for non-SPI writes and
    /// for SPI peripherals with no D/C-observing device (one cheap downcast).
    pub(crate) fn maybe_latch_dc(&mut self, idx: usize) {
        // Was: `as_any()` then four `downcast_ref` attempts (Spi, Esp32Spi,
        // Esp32c3Spi, Esp32s3Spi) to discover whether this peripheral is an
        // SPI controller at all. This runs from all three MMIO WRITE paths,
        // so every write to every peripheral paid up to four `TypeId`
        // comparisons -- and the overwhelming majority of writes go to
        // something that is not an SPI, so all four failed.
        //
        // `Peripheral::spi_attached_devices` answers the same question in one
        // vtable call, and returns `None` immediately for everything else.
        // Measured on classic ESP32 at 10M steps: `maybe_latch_dc` was 1.63%
        // of the run inside `core::any`, and absent from nrf52840 and
        // esp32c3.

        // Phase 1: collect (attached_index, odr_addr, bit) — immutable borrow.
        let sources: Vec<(usize, u64, u8)> = {
            let Some(devs) = self.peripherals[idx].dev.spi_attached_devices() else {
                return;
            };
            devs.iter()
                .enumerate()
                .filter_map(|(i, d)| d.dc_source().map(|(a, b)| (i, a, b)))
                .collect()
        };
        if sources.is_empty() {
            return;
        }
        // Phase 2: sample the GPIO output bits via the bus.
        let levels: Vec<(usize, bool)> = sources
            .iter()
            .map(|&(i, addr, bit)| {
                let lvl = crate::Bus::read_u32(self, addr)
                    .map(|v| (v >> bit) & 1 != 0)
                    .unwrap_or(false);
                (i, lvl)
            })
            .collect();
        // Phase 3: push the latched levels into the devices — mutable borrow.
        if let Some(devs) = self.peripherals[idx].dev.spi_attached_devices_mut() {
            for (i, lvl) in levels {
                if let Some(d) = devs.get_mut(i) {
                    d.set_dc_level(lvl);
                }
            }
        }
    }

    /// Whether peripheral `idx` is currently clocked — **the one place in the
    /// engine that answers that question.**
    ///
    /// `true` (always-on) for any peripheral without a declared clock-gate — the
    /// safe default that keeps every existing config/firmware working. For a
    /// gated peripheral, reads the *live* controller register map: every bit the
    /// gate requires must be set right now. That is deliberately a read of the
    /// clock-controller model rather than a value latched at build time, so
    /// firmware that turns a clock back off silences the peripheral again
    /// mid-run, the way silicon does.
    ///
    /// A gate may require more than one bit because silicon can withhold a clock
    /// for more than one reason: the bus-enable bit in an `xxxENR` register, and
    /// — for a peripheral fed by its own kernel clock, e.g. the STM32L0 RNG on
    /// HSI48 — the source's ready bit. Both are entries in the same list, so a
    /// peripheral model never needs (and must never grow) a clock check of its
    /// own; see [`crate::bus::ResolvedClockGate`].
    ///
    /// When `gclk_id` is set, the SAM GCLK channel must also be enabled.
    /// If a controller register read fails, the peripheral is treated as clocked
    /// (fail-open: never wedge a chip that has no modelled clock unit).
    pub(crate) fn is_peripheral_clocked(&self, idx: usize) -> bool {
        // missing_clock fault: force the peripheral unclocked and count the
        // suppressed access as the runtime fired-observation. Checked before the
        // bypass so a fault is honoured even under measurement mode.
        //
        // This ran behind an `is_empty()` guard for one commit, on the stated
        // grounds that `HashMap::get` hashes its key even when the map is empty
        // — which it is on every bus outside a fault-injection test. MEASURED,
        // that claim is false: profiling esp32 at 10M steps with and without
        // the guard, on trees differing by nothing else, moved PROGRAM TOTAL by
        // 2,337 Ir out of 3,597,5xx,xxx. The guard bought 0.00006%, which is
        // startup noise, so the lookup was already short-circuiting on an empty
        // table without help.
        //
        // The guard did move 5,030,626 Ir INTO this function in the profile,
        // which is what made it look like a regression. That was inlining
        // re-attributing existing work, not new work: the two program totals
        // agree. A per-function delta is not a cost until the total moves with
        // it.
        if let Some(suppressed) = self.fault_unclocked.get(&idx) {
            suppressed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        if self.clock_gating_bypass {
            return true; // measurement mode: ignore gating (see set_clock_gating_bypass)
        }
        let Some(gate) = self
            .peripherals
            .get(idx)
            .and_then(|p| p.clock_gate.as_ref())
        else {
            return true; // ungated → always accessible
        };
        let bus_clocked = gate.requires.iter().all(|req| {
            if req.controller_idx >= self.peripherals.len() {
                return true; // stale index → don't gate
            }
            let controller = &self.peripherals[req.controller_idx].dev;
            match controller.read_u32(req.reg_offset) {
                // A held peripheral reset blocks access like a stopped clock.
                Ok(reg) => {
                    (((reg >> req.bit) & 1 != 0) ^ req.active_low)
                        && !controller.clock_gate_reset_asserted(req.reg_offset, req.bit)
                }
                Err(_) => true, // unreadable controller register → fail open
            }
        });
        if !bus_clocked {
            return false;
        }
        let Some(gclk_id) = gate.gclk_id else {
            return true; // PM/RCC bit alone (STM32 unchanged)
        };
        let Some(gclk_idx) = gate.gclk_idx else {
            return false; // gclk_id declared but GCLK was not resolved at build
        };
        if gclk_idx >= self.peripherals.len() {
            return false;
        }
        match self.peripherals[gclk_idx]
            .dev
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::peripherals::sam_clock::SamGclk>())
        {
            Some(g) => g.clk_enabled(gclk_id),
            None => false,
        }
    }
}
