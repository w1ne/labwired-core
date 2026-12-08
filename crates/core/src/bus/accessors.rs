// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The `Bus` trait impl for `SystemBus`: byte/half/word memory accessors with
//! address routing + bit-band translation. Split out of `bus/mod.rs`.

use super::*;
use crate::{SimResult, SimulationError};
use std::sync::atomic::Ordering;

impl SystemBus {
    /// Register a [`crate::SimulationObserver`] for the bus's own events
    /// (`on_memory_write`).
    ///
    /// Most callers want [`crate::Machine::add_observer`] instead, which
    /// registers for the CPU- and tick-shaped events as well; this entry
    /// point is for an observer that only wants bus traffic, or that is
    /// attached to a bus before a `Machine` owns it (the DAP memory
    /// tracker).
    pub fn add_observer(&mut self, observer: std::sync::Arc<dyn crate::SimulationObserver>) {
        self.observers.push(observer);
    }

    fn dma_tx_endpoint_index(&self, addr: u64) -> Option<usize> {
        self.dma_endpoint_index(addr, |p, off| p.dma_tx_request(off))
    }

    /// RX twin of [`Self::dma_tx_endpoint_index`]: a peripheral whose RX
    /// data register is its own address (an RP2040 PIO `RXFn`, distinct from
    /// `TXFn`) is an endpoint by answering `dma_rx_request` there. A shared
    /// TX/RX data register (a SERCOM `DATA`) still qualifies through its TX
    /// answer.
    fn dma_rx_endpoint_index(&self, addr: u64) -> Option<usize> {
        self.dma_endpoint_index(addr, |p, off| {
            p.dma_rx_request(off).or_else(|| p.dma_tx_request(off))
        })
    }

    fn dma_endpoint_index(
        &self,
        addr: u64,
        answers: impl Fn(&dyn crate::Peripheral, u64) -> Option<bool>,
    ) -> Option<usize> {
        // DMA endpoint admission must not bypass normal storage precedence.
        if self.resolve_ns_alias(addr) != addr
            || self.ram.read_u8(addr).is_some()
            || self.flash.read_u8(addr).is_some()
            || (self.flash_boot_alias
                && self.flash.base_addr != 0
                && addr < self.flash.data.len() as u64)
            || self.extra_mem.iter().any(|m| m.read_u8(addr).is_some())
        {
            return None;
        }
        let idx = self.find_peripheral_index(addr)?;
        let p = &self.peripherals[idx];
        if p.dev.scheduler_wake_owner().is_some() {
            return None; // Owner-alias windows are not separate TX endpoints.
        }
        answers(p.dev.as_ref(), addr - p.base)?;
        Some(idx)
    }

    /// Shared byte-MMIO choke; the const intent leaves CPU store semantics
    /// unchanged, including ordinary stores that return Ok while dropping data.
    fn store_mmio_byte<const DMA_TX: bool>(
        &mut self,
        idx: usize,
        off: u64,
        value: u8,
    ) -> SimResult<bool> {
        self.note_mmio_activity(idx, off);
        #[cfg(feature = "event-scheduler")]
        self.sync_scheduler_peripheral(idx);
        let motor_control_write = self.begin_motor_control_write(idx);
        if DMA_TX {
            // Synchronization can advance state: recheck the actual live gate
            // and readiness before latching or invoking the accepted-byte hook.
            if !self.is_peripheral_clocked(idx) {
                return Ok(false);
            }
            match self.peripherals[idx].dev.dma_tx_request(off) {
                Some(true) => {}
                Some(false) => return Ok(false),
                None => {
                    return Err(SimulationError::NotImplemented(
                        "TX DMA endpoint lost admission".into(),
                    ));
                }
            }
            // Refresh external control inputs before acceptance. An idle SPI
            // has no bus tick yet, so waiting until its first DATA-triggered
            // tick would notify CS selection after the first accepted byte.
            let placeholder: Box<dyn Peripheral> =
                Box::new(crate::peripherals::stub::StubPeripheral::new(0));
            let mut dev = std::mem::replace(&mut self.peripherals[idx].dev, placeholder);
            dev.prepare_dma_tx(self);
            self.peripherals[idx].dev = dev;
        }
        self.maybe_latch_dc(idx);
        let brackets = self.pad_brackets_present();
        let (c3_io_mux_capture, rp_io_bank0_capture, pad_control_capture) = if brackets {
            (
                self.begin_esp32c3_io_mux_write(idx),
                self.begin_rp2040_io_bank0_write(idx),
                self.begin_pad_control_write(idx),
            )
        } else {
            (None, None, false)
        };
        let pad_claim_capture = brackets && self.begin_pad_claim_write(idx);
        let rtc_io_capture = self.begin_rtc_io_write(idx);
        let r = if DMA_TX {
            self.peripherals[idx].dev.try_dma_write_tx_u8(off, value)
        } else {
            self.peripherals[idx].dev.write(off, value).map(|()| true)
        };
        if matches!(r, Ok(true)) && motor_control_write {
            self.finish_motor_control_write(idx);
        }
        if matches!(r, Ok(true)) && brackets {
            self.finish_esp32c3_io_mux_write(c3_io_mux_capture);
            self.finish_rp2040_io_bank0_write(rp_io_bank0_capture);
            self.finish_pad_control_write(idx, pad_control_capture, off, 1, u32::from(value));
            self.finish_pad_claim_write(pad_claim_capture);
        }
        if matches!(r, Ok(true)) {
            self.finish_rtc_io_write(rtc_io_capture);
        }
        self.maybe_service_edge_driven_gpio_devices(idx);
        #[cfg(feature = "event-scheduler")]
        self.collect_scheduled_events(idx);
        r
    }

    fn finish_byte_mmio_write(&mut self, idx: usize, mmio_addr: u64) {
        let base = self.peripherals[idx].base;
        self.sync_esp32c3_irq_cache_write(idx, mmio_addr - base);
        self.sync_esp32s3_irq_write(idx);
        self.sync_esp32c3_pms_write(idx, mmio_addr - base);
        self.peripherals[idx].ticks_remaining = 0;
        self.refresh_legacy_tick_index(idx);
        self.refresh_legacy_tick_peer_write_observers(idx);
        self.refresh_bus_tick_index(idx);
        self.sync_timer_kernel_clocks(idx);
        self.sync_peripheral_reset_holds(idx);
        self.deliver_exti_line_edges(idx);
        self.reconcile_irq_levels_after_write(idx);
    }

    /// Side-effect-free byte read used by the universal inspect `peek`.
    ///
    /// Mirrors `read_u8`'s routing (RAM, flash, extra windows, flash boot
    /// alias, then peripherals) but reads peripherals via
    /// [`crate::Peripheral::peek`] so read-to-clear registers are never
    /// perturbed. Returns `None` for any address that no memory region or
    /// peripheral window covers — the caller renders that as an explicit
    /// unmapped marker rather than a silent zero.
    pub fn peek_byte(&self, addr: u64) -> Option<u8> {
        if let Some(val) = self.ram.read_u8(addr) {
            return Some(val);
        }
        if let Some(val) = self.flash.read_u8(addr) {
            return Some(val);
        }
        for mem in &self.extra_mem {
            if let Some(val) = mem.read_u8(addr) {
                return Some(val);
            }
        }
        // Cortex-M boot alias: 0x0 mirrors flash start on many STM32 parts.
        if self.flash_boot_alias && self.flash.base_addr != 0 && addr < self.flash.data.len() as u64
        {
            if let Some(val) = self.flash.read_u8(self.flash.base_addr + addr) {
                return Some(val);
            }
        }
        let mmio_addr = self.resolve_ns_alias(addr);
        if let Some(idx) = self.find_peripheral_index(mmio_addr) {
            let p = &self.peripherals[idx];
            return p.dev.peek(mmio_addr - p.base);
        }
        None
    }

    /// Publish a completed **multi-byte peripheral store** to the bus
    /// observers as byte events, little-endian.
    ///
    /// `write_u8` already notifies on every successful store (RAM and MMIO
    /// alike), so a trace consumer expects one uniform byte stream and does
    /// not care which access width the firmware used. The wide accessors
    /// short-circuit into the peripheral before reaching their `write_u8`
    /// fallback, so without this their MMIO stores — GPIO BSRR, USART TDR,
    /// exactly the traffic a firmware trace exists for — are invisible.
    ///
    /// Callers pass `value.to_le_bytes()`: the event count is derived from
    /// the stored type rather than written out at the call site, so a
    /// half-word store can never emit word-shaped events.
    ///
    /// `old` is reported as 0 rather than read back: sampling a peripheral
    /// register to report its previous value can have side effects
    /// (read-to-clear status, USART RDR), and a trace must not perturb the
    /// run it observes.
    /// Cheap half, inlined into the write paths.
    ///
    /// Same lever as #54 and #55: on a bus with no observers the body was
    /// already unreachable, but the CALL still cost ~5 Ir per write. #54
    /// measured the distinction -- gating four bracket calls away took 211M Ir
    /// off esp32 where removing work inside them took 2.5M -- so the test has
    /// to sit on the caller's side of the call, not the callee's.
    #[inline]
    fn notify_peripheral_store(&self, addr: u64, bytes: &[u8]) {
        if self.observers.is_empty() {
            return;
        }
        self.notify_peripheral_store_cold(addr, bytes);
    }

    /// Debug-build holder for [`crate::Peripheral::is_plain_memory`]: every
    /// store hook the fast path skips is re-checked to be a no-op for `idx`,
    /// by the SAME condition that hook tests. Release builds compile the call
    /// away; the debug test suite, which boots real Xtensa images, runs it on
    /// every fast-path store.
    #[cfg(debug_assertions)]
    fn debug_check_plain_memory(&self, idx: usize) {
        let p = &self.peripherals[idx];
        let name = &p.name;
        // sync_scheduler_peripheral, collect_scheduled_events,
        // sync_esp32c3_irq_cache_write's first arm, sync_esp32s3_irq_write.
        debug_assert!(
            !p.dev.uses_scheduler(),
            "{name}: plain memory uses the scheduler"
        );
        debug_assert!(
            p.dev.scheduler_wake_owner().is_none(),
            "{name}: plain memory has a wake owner"
        );
        // maybe_latch_dc.
        debug_assert!(
            p.dev.spi_attached_devices().is_none(),
            "{name}: plain memory has SPI devices"
        );
        // refresh_bus_tick_index / refresh_legacy_tick_index: inactive AND not
        // already listed, so neither would change its list.
        debug_assert!(
            !p.dev.needs_bus_tick(),
            "{name}: plain memory needs a bus tick"
        );
        debug_assert!(
            !self.bus_tick_indices.contains(&idx),
            "{name}: plain memory is bus-ticked"
        );
        debug_assert!(
            !Self::legacy_tick_index_active(p),
            "{name}: plain memory legacy-ticks"
        );
        debug_assert!(
            !self.legacy_tick_indices.contains(&idx),
            "{name}: plain memory is legacy-ticked"
        );
        // The NVIC level reconcile.
        debug_assert!(
            p.dev.irq_line_level().is_none(),
            "{name}: plain memory drives an IRQ level"
        );
        let mut multi_level = false;
        p.dev.irq_line_levels(&mut |_, _| multi_level = true);
        debug_assert!(!multi_level, "{name}: plain memory drives IRQ levels");
        // Index-identity hooks: pad brackets, S3 intmatrix, C3 PMS, C3 INTC cache.
        debug_assert!(
            self.esp32c3_io_mux_idx != Some(idx),
            "{name}: plain memory is the C3 IO_MUX"
        );
        debug_assert!(
            self.rp2040_io_bank0_idx != Some(idx),
            "{name}: plain memory is RP2040 IO_BANK0"
        );
        debug_assert!(
            !self.pad_control_links.iter().any(|l| l.block == idx),
            "{name}: plain memory is a pad-control block"
        );
        debug_assert!(
            self.irq_fabric.esp32s3.intmatrix_idx != Some(idx),
            "{name}: plain memory is the S3 intmatrix"
        );
        debug_assert!(
            self.esp32c3_sensitive_idx != Some(idx),
            "{name}: plain memory is the C3 SENSITIVE block"
        );
        // sync_esp32c3_irq_cache_write's later arms key on these indices, not
        // on a declarative word at offset 0. A hole at offset 0 is not enough.
        debug_assert!(
            self.irq_fabric.esp32c3.interrupt_core0_idx != Some(idx),
            "{name}: plain memory is the C3/C6 interrupt matrix"
        );
        debug_assert!(
            self.irq_fabric.esp32c3.intpri_idx != Some(idx),
            "{name}: plain memory is the C6 interrupt priority block"
        );
        debug_assert!(
            self.irq_fabric.esp32c3.system_idx != Some(idx),
            "{name}: plain memory is the C3/C6 SYSTEM block"
        );
        debug_assert!(
            self.read_cached_declarative_u32(idx, 0).is_none(),
            "{name}: plain memory is declarative"
        );
    }

    /// The body. Outlined so an unobserved run pays one length check.
    #[inline(never)]
    fn notify_peripheral_store_cold(&self, addr: u64, bytes: &[u8]) {
        for (i, &byte) in bytes.iter().enumerate() {
            for observer in &self.observers {
                observer.on_memory_write(addr + i as u64, 0, byte);
            }
        }
    }

    /// Fast path for a CPU store into plain RAM while every optional store
    /// gate is inactive. The per-step perf fixture spends most of its stores
    /// here; the gate chain is only paid on buses that actually enable one.
    #[inline(always)]
    fn try_plain_ram_store(&mut self, addr: u64, width: u8, value: u32) -> bool {
        if self.ram.read_u8(addr).is_none()
            || !self.debug_watches.is_empty()
            || self.memory_policy.active()
            || self.esp32c3_pms_armed
            || !self.observers.is_empty()
        {
            return false;
        }
        let wrote = match width {
            1 => self.ram.write_u8(addr, value as u8),
            2 => self.ram.write_u16(addr, value as u16),
            4 => self.ram.write_u32(addr, value),
            _ => false,
        };
        if wrote {
            self.note_memory_write();
        }
        wrote
    }

    /// Exact committed RAM bytes, unlike peripheral callbacks' unknown old value.
    #[inline(never)]
    fn notify_ram_store_cold(&self, addr: u64, old: &[u8], new: &[u8]) {
        for (i, (&old, &new)) in old.iter().zip(new).enumerate() {
            for observer in &self.observers {
                observer.on_memory_write(addr + i as u64, old, new);
            }
        }
    }

    /// Offer a CPU store into the flash region to the peripheral that owns
    /// flash stores (a flash controller that latches addresses or programs
    /// pages through stores). Returns `Some(result)` when the store was consumed
    /// or programmed here, `None` when the caller commits it as usual (no owner,
    /// not a flash address, a device-originated write, or the owner said
    /// `Commit`). Inlined presence test, outlined body, like the U5 gate.
    #[inline]
    fn try_flash_owner_store(&mut self, addr: u64, width: u8, value: u32) -> Option<SimResult<()>> {
        self.flash_store_owner_idx?;
        self.flash_owner_store_cold(addr, width, value)
    }

    #[inline(never)]
    fn flash_owner_store_cold(
        &mut self,
        addr: u64,
        width: u8,
        value: u32,
    ) -> Option<SimResult<()>> {
        let idx = self.flash_store_owner_idx?;
        if self.device_write_bypass() {
            return None;
        }
        let off = if self.flash.read_u8(addr).is_some() {
            addr - self.flash.base_addr
        } else if self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr < self.flash.data.len() as u64
        {
            addr
        } else {
            return None;
        };
        let existing = (0..width as u64).fold(0u32, |acc, i| {
            let byte = self
                .flash
                .read_u8(self.flash.base_addr + off + i)
                .unwrap_or(0xFF);
            acc | (u32::from(byte) << (8 * i))
        });
        let outcome = self
            .peripherals
            .get_mut(idx)?
            .dev
            .flash_cpu_store(off, width, value, existing);
        match outcome {
            crate::FlashStoreOutcome::Commit => None,
            crate::FlashStoreOutcome::Consumed => Some(Ok(())),
            crate::FlashStoreOutcome::Unsupported(reason) => Some(Err(
                crate::SimulationError::Other(format!("flash store at {addr:#x}: {reason}")),
            )),
            crate::FlashStoreOutcome::Program => {
                for i in 0..width as u64 {
                    let a = self.flash.base_addr + off + i;
                    let existing = self.flash.read_u8(a).unwrap_or(0xFF);
                    self.flash.write_u8(a, existing & (value >> (8 * i)) as u8);
                }
                self.note_memory_write();
                self.notify_peripheral_store(addr, &value.to_le_bytes()[..width as usize]);
                Some(Ok(()))
            }
        }
    }

    /// Route a flash-region store through the U5 quad-word program machine when
    /// the opt-in U5 gate is on (`config: { error_flags: true }` on the U5
    /// FLASH). Mirrors the H5 gate in `write_u8`, but word-granular: U5 programs
    /// a 128-bit quad-word as four successive 32-bit stores, and a byte/half
    /// access while PG is set is a SIZERR (RM0456). The peripheral owns the
    /// status flags; the bus owns the backing store and does the AND-commit.
    ///
    /// Returns `Some(Ok/Err)` when the store was consumed (committed on a full
    /// quad-word, or dropped with the appropriate flag) and `None` when this bus
    /// has no U5 program gate or `addr` is outside the flash region — the caller
    /// then proceeds with the normal memory/MMIO path.
    /// Cheap half, inlined into the three write paths that call it.
    ///
    /// Splitting the presence test from the body is what makes the CALL go away
    /// on a bus with no U5 gate, which is every bus but one. #54 measured that
    /// distinction: gating four bracket calls away took 211M Ir off esp32,
    /// where removing work *inside* them had taken 2.5M. The cost of a hook
    /// that cannot apply is the call, so the test has to be on the caller's
    /// side of it.
    #[inline]
    fn try_u5_program_store(&mut self, addr: u64, width: u8, value: u32) -> Option<SimResult<()>> {
        self.u5_program_gate_idx?;
        self.u5_program_store_cold(addr, width, value)
    }

    /// The body. Outlined so the common "no U5 gate" path costs one test.
    /// The same index carries the F1 half-word gate (see [`f1_store`]).
    #[inline(never)]
    fn u5_program_store_cold(&mut self, addr: u64, width: u8, value: u32) -> Option<SimResult<()>> {
        let flash_idx = self.u5_program_gate_idx?;
        let entry = self.peripherals.get_mut(flash_idx)?;
        let ctrl_base = entry.base;
        let flash_dev = entry
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::peripherals::flash::Flash>())?;
        if flash_dev.f1_error_flags_enabled() {
            let outcome = f1_store(flash_dev, &mut self.flash, ctrl_base, addr, width, value)?;
            if outcome.memory_changed {
                self.note_memory_write();
            }
            if let Some(bytes) = outcome.programmed {
                self.notify_peripheral_store(addr, &bytes);
            }
            return Some(outcome.result);
        }
        // Resolve the flash-region offset this store targets, if any. The
        // backing buffer is addressed at `flash.base_addr`; the boot alias
        // (addr < buffer len) mirrors the same offset.
        let region_off = if self.flash.read_u8(addr).is_some() {
            Some(addr - self.flash.base_addr)
        } else if self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr < self.flash.data.len() as u64
        {
            Some(addr) // boot-alias write: offset is addr itself
        } else {
            None
        }?;
        match flash_dev.u5_program_store(region_off, width, value) {
            crate::peripherals::flash::U5ProgAction::Commit { base, bytes } => {
                for (i, &nb) in bytes.iter().enumerate() {
                    let qoff = base + i as u64;
                    let existing = self
                        .flash
                        .read_u8(self.flash.base_addr + qoff)
                        .unwrap_or(0xFF);
                    self.flash
                        .write_u8(self.flash.base_addr + qoff, existing & nb);
                }
                self.note_memory_write();
                self.notify_peripheral_store(addr, &value.to_le_bytes()[..width as usize]);
                Some(Ok(()))
            }
            // Buffered / SizeError / SequenceError / Locked / NotProgramming:
            // nothing stored (the machine already updated NSSR).
            _ => Some(Ok(())),
        }
    }

    /// [`crate::Bus::plain_memory_slice`] without mirror translation.
    fn plain_memory_slice_at(&self, addr: u64) -> Option<(u64, u64, &[u8])> {
        for mem in std::iter::once(&self.ram)
            .chain(std::iter::once(&self.flash))
            .chain(self.extra_mem.iter())
        {
            let end = mem.base_addr + mem.data.len() as u64;
            if addr >= mem.base_addr && addr < end {
                return Some((mem.base_addr, end, &mem.data));
            }
        }
        crate::Bus::fetch_slice(self, addr)
    }
}

impl crate::Bus for SystemBus {
    fn rp2350_dcp_mut(&mut self) -> Option<&mut crate::cpu::cortex_m::rp2350_dcp::Rp2350Dcp> {
        self.rp2350_dcp.as_deref_mut()
    }
    fn rp2350_gpioc(&self) -> bool {
        self.rp2350_gpioc
    }
    fn read_u64(&self, addr: u64) -> SimResult<u64> {
        // Watched like every other width: a 64-bit load is a CPU access on
        // cores that have one (Cortex-A7 `w=8`), so the latch is uniform.
        // Taken before routing, like the narrower reads; the machine discards
        // the latch if the access faults (see `Machine::advance`).
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_read(addr);
        }
        let (base, end, data) = self.plain_memory_slice_at(addr).ok_or_else(|| {
            SimulationError::NotImplemented(format!(
                "eight-byte physical access at {addr:#x} requires mapped memory; MMIO64 is unsupported"
            ))
        })?;
        let offset =
            usize::try_from(addr - base).map_err(|_| SimulationError::MemoryViolation(addr))?;
        let end_offset =
            usize::try_from(end - base).map_err(|_| SimulationError::MemoryViolation(addr))?;
        let bytes = offset
            .checked_add(8)
            .filter(|finish| *finish <= end_offset)
            .and_then(|finish| data.get(offset..finish))
            .ok_or(SimulationError::MemoryViolation(addr))?;
        self.note_memory_read();
        Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn write_u64(&mut self, addr: u64, value: u64) -> SimResult<()> {
        self.batch_stop.note_store(addr, 8);
        // Latch the watch BEFORE the memory-policy gate below: an attempted
        // store is what the debugger watches for, so a store a gate rejects
        // still latches — uniformly across all four widths. Unlike the
        // byte/half/word stores there is no C3 PMS gate on the 64-bit path.
        // An attempt-latch is delivered as the watch stop: on an erroring
        // step path `Machine::advance` discards the pending hit, but a CPU
        // that escalates the fault to a handler keeps it and the stop fires
        // on the window boundary (PC on the faulting store).
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_store(addr);
        }
        if let Some(r) = self.memory_policy_gate_store(addr) {
            return r;
        }
        let offset =
            addr.checked_sub(self.ram.base_addr)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|v| *v < self.ram.data.len())
                .ok_or_else(|| {
                    SimulationError::NotImplemented(format!(
                "eight-byte physical access at {addr:#x} requires RAM; MMIO64 is unsupported"))
                })?;
        // Validate the complete transaction before mutating any byte. Never
        // route an eight-byte device transaction through two 32-bit registers.
        let bytes = offset
            .checked_add(8)
            .and_then(|end| self.ram.data.get_mut(offset..end))
            .ok_or(SimulationError::MemoryViolation(addr))?;
        let old: [u8; 8] = bytes.try_into().unwrap();
        bytes.copy_from_slice(&value.to_le_bytes());
        self.note_memory_write();
        for (i, (old, new)) in old.into_iter().zip(value.to_le_bytes()).enumerate() {
            for observer in &self.observers {
                observer.on_memory_write(addr + i as u64, old, new);
            }
        }
        Ok(())
    }

    fn logic_tap(&self) -> Option<crate::logic_capture::LogicTap> {
        Some(self.logic_tap.clone())
    }

    fn requires_cycle_accurate(&self) -> bool {
        SystemBus::requires_cycle_accurate(self)
    }
    fn models_flash_ops(&self) -> bool {
        SystemBus::models_flash_ops(self)
    }
    fn has_pending_flash_op(&self) -> bool {
        SystemBus::has_pending_flash_op(self)
    }
    #[inline]
    fn commit_ram_store_spin(&mut self, addr: u32, value: u32, stores: u64) -> bool {
        SystemBus::commit_ram_store_spin(self, addr, value, stores)
    }
    #[inline]
    fn commit_plain_memory_store_spin(
        &mut self,
        addr: u32,
        value: u32,
        elided: u64,
    ) -> SimResult<bool> {
        SystemBus::commit_plain_memory_store_spin(self, addr, value, elided)
    }

    fn batch_stop_armed(&self) -> bool {
        self.batch_stop.armed()
    }

    fn batch_stop_hit(&self) -> bool {
        self.batch_stop.hit()
    }

    fn systick_ticks_until_fire(&self) -> Option<u64> {
        self.peripherals
            .iter()
            .find_map(|p| p.dev.systick_ticks_until_fire())
    }

    fn systick_consume_cycles(&mut self, n: u64) {
        for p in &mut self.peripherals {
            p.dev.systick_consume_cycles(n);
        }
    }

    fn arm_code_identity(&self) -> Option<u64> {
        Some(
            self.irq_fabric
                .armv7
                .as_ref()
                .map_or(self.native_code_identity, |fabric| fabric.code_identity()),
        )
    }
    fn arm_irq_fiq_levels(&self) -> Option<(bool, bool)> {
        if let Some(f) = self.irq_fabric.armv7.as_ref() {
            // The existing RX queue capability may be filled by host input
            // between instructions. Reconcile its live level before sampling
            // GIC pins; UART entries have no legacy NVIC IRQ number.
            // Only the registered ARM level sources, never a peripheral scan.
            let fixed = [(f.uart2_index, Some(59)), (f.uart4_index, f.uart4_irq)];
            let listed = f.level_sources.iter().map(|&(i, id)| (Some(i), Some(id)));
            for (index, intid) in fixed.into_iter().chain(listed) {
                if let (Some(intid), Some(level)) = (
                    intid,
                    index
                        .and_then(|i| self.peripherals.get(i))
                        .and_then(|p| p.dev.irq_line_level()),
                ) {
                    f.gic.lock().unwrap().set_level(intid as usize, level);
                }
            }
            return Some(f.gic.lock().unwrap().levels());
        }
        let vic_index = self.irq_fabric.lpc2294_vic?;
        let routes = &self.irq_fabric.lpc2294_irq_sources;
        let vic = self.peripherals.get(vic_index)?;
        for &(peripheral_index, source) in routes {
            let level = self
                .peripherals
                .get(peripheral_index)
                .and_then(|peripheral| peripheral.dev.irq_line_level())
                .unwrap_or(false);
            vic.dev.set_arm_irq_input_level(source, level);
        }
        vic.dev.arm_irq_fiq_levels()
    }
    fn arm_cp15_read(&self, key: u32, wide: bool) -> SimResult<u64> {
        self.irq_fabric
            .armv7
            .as_ref()
            .ok_or_else(|| SimulationError::NotImplemented("ARMv7 fabric".into()))?
            .timer
            .read(key, wide)
    }
    fn arm_cp15_write(&mut self, key: u32, wide: bool, value: u64) -> SimResult<()> {
        let f = self
            .irq_fabric
            .armv7
            .as_mut()
            .ok_or_else(|| SimulationError::NotImplemented("ARMv7 fabric".into()))?;
        f.synchronize(self.current_cycle, self.cpu_hz);
        f.timer.write(key, wide, value)?;
        f.sync_levels();
        Ok(())
    }
    fn next_cpu_interrupt_deadline_cycle(&self) -> Option<u64> {
        self.irq_fabric.armv7.as_ref()?.next_deadline()
    }
    fn read_u8(&self, addr: u64) -> SimResult<u8> {
        let addr = self.resolve_mem_alias(addr);
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_read(addr);
        }
        // RAM is always first (hot path, never overlaps a peripheral window).
        if let Some(val) = self.ram.read_u8(addr) {
            self.note_memory_read();
            return Ok(val);
        }
        // Cortex-M boot alias: 0x0000_0000 mirrors flash start on many STM32
        // parts so reset-vector fetch works with flash at 0x0800_0000.
        let flash_alias = |s: &Self| -> Option<u8> {
            if s.flash_boot_alias && s.flash.base_addr != 0 {
                let alias_end = s.flash.data.len() as u64;
                if addr < alias_end {
                    return s.flash.read_u8(s.flash.base_addr + addr);
                }
            }
            None
        };
        if self.config.optimized_bus_access {
            // Fast path: flash/extra_mem before peripherals.
            if let Some(val) = self.flash.read_u8(addr) {
                self.note_memory_read();
                return Ok(val);
            }
            if !self.extra_mem_surely_misses(addr, 1) {
                // Negative cache — see `SystemBus::extra_mem_gap`.
                let mut hit = None;
                for mem in &self.extra_mem {
                    if let Some(val) = mem.read_u8(addr) {
                        hit = Some(val);
                        break;
                    }
                }
                match hit {
                    Some(val) => {
                        self.note_memory_read();
                        return Ok(val);
                    }
                    None => self.note_extra_mem_miss(addr),
                }
            }
            if let Some(val) = flash_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0); // unclocked peripheral reads 0 (silicon gating)
                }
                let p = &self.peripherals[idx];
                let off = mmio_addr - p.base;
                self.note_mmio_read(idx, off);
                let r = p.dev.read(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
        } else {
            // Peripherals first so an MMU-translating FlashXip window overrides a
            // plain flash/extra_mem region claiming the same XIP address; flash/
            // extra_mem remain the fallback for addresses no peripheral covers.
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0); // unclocked peripheral reads 0 (silicon gating)
                }
                let p = &self.peripherals[idx];
                let off = mmio_addr - p.base;
                self.note_mmio_read(idx, off);
                let r = p.dev.read(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
            if let Some(val) = self.flash.read_u8(addr) {
                self.note_memory_read();
                return Ok(val);
            }
            if !self.extra_mem_surely_misses(addr, 1) {
                // Negative cache — see `SystemBus::extra_mem_gap`.
                let mut hit = None;
                for mem in &self.extra_mem {
                    if let Some(val) = mem.read_u8(addr) {
                        hit = Some(val);
                        break;
                    }
                }
                match hit {
                    Some(val) => {
                        self.note_memory_read();
                        return Ok(val);
                    }
                    None => self.note_extra_mem_miss(addr),
                }
            }
            if let Some(val) = flash_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
        }

        if std::env::var("LABWIRED_TRACE_VIOLATIONS").is_ok() {
            eprintln!("BUS_VIOLATION read_u8 addr=0x{:08X}", addr);
        }
        crate::fidelity::record_unmapped(addr, "read");
        Err(SimulationError::MemoryViolation(addr))
    }

    fn write_u8(&mut self, addr: u64, value: u8) -> SimResult<()> {
        let addr = self.resolve_mem_alias(addr);
        self.batch_stop.note_store(addr, 1);
        // Latch BEFORE the memory-policy and PMS gates below: uniform attempt
        // semantics across all four write widths — a store a gate rejects is
        // still an attempted access and latches; the machine discards the
        // latch if the step faults (see `Machine::advance`).
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_store(addr);
        }
        if self.try_plain_ram_store(addr, 1, value as u32) {
            return Ok(());
        }
        if let Some(r) = self.memory_policy_gate_store(addr) {
            return r;
        }
        // ESP32-C3 permission control (PMS): a store into a region the
        // SENSITIVE PMS marks non-writable is blocked on silicon and raises
        // ETS_CORE0_{I,D}RAM0_PMS_INTR_SOURCE. Inert (one bool test) unless
        // firmware has actually narrowed a region.
        if let Some(r) = self.esp32c3_pms_gate_store(addr) {
            return r;
        }
        // U5 quad-word programming gate (opt-in, U5 FLASH only): consumed here
        // so a byte access while PG is set raises SIZERR instead of committing.
        if let Some(r) = self.try_u5_program_store(addr, 1, value as u32) {
            return r;
        }
        if let Some(r) = self.try_flash_owner_store(addr, 1, value as u32) {
            return r;
        }
        if let Some(r) = self.try_samd51_storage_store(addr, 1, value as u32) {
            return r;
        }
        let flash_alias_old = if self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr < self.flash.data.len() as u64
        {
            self.flash.read_u8(self.flash.base_addr + addr)
        } else {
            None
        };

        // Avoid calling `read_u8` here since peripheral reads may carry side effects.
        let old_value = self
            .ram
            .read_u8(addr)
            .or_else(|| self.flash.read_u8(addr))
            .or(flash_alias_old)
            .or_else(|| self.extra_mem.iter().find_map(|m| m.read_u8(addr)))
            .or_else(|| {
                // Memory missed, so this is an MMIO (or unmapped) store: safe
                // to resolve the NS alias here too, so the observer reports the
                // register's real previous value.
                let mmio_addr = self.resolve_ns_alias(addr);
                self.find_peripheral_index(mmio_addr).and_then(|idx| {
                    let p = &self.peripherals[idx];
                    p.dev.peek(mmio_addr - p.base)
                })
            })
            .unwrap_or(0);

        // OPT-IN H5 program write-buffer fidelity gate. When a FLASH peripheral
        // has the gate enabled, a flash-region write feeds the silicon-true
        // quad-word write-buffer state machine instead of committing directly:
        // bytes accumulate into a 16-byte buffer (WBNE), commit only on a full
        // aligned quad-word as the bitwise AND of new & existing (flash flips
        // only 1→0, setting EOP), and a misaligned/inconsistent quad-word
        // raises INCERR alone with no commit. The peripheral owns the NSSR
        // status; the bus owns the flash backing memory, so the AND-commit is
        // done here. `None` (gate off) ⇒ this block is skipped and the write
        // commits as before — byte-identical to prior behaviour.
        if let Some(flash_idx) = self.flash_error_flags_idx {
            // Resolve the flash-region offset this write targets, if any. The
            // backing buffer is addressed at `flash.base_addr`; the boot alias
            // (addr < buffer len) mirrors the same offset.
            let region_off = if self.flash.read_u8(addr).is_some() {
                Some(addr - self.flash.base_addr)
            } else if self.flash_boot_alias
                && self.flash.base_addr != 0
                && addr < self.flash.data.len() as u64
            {
                Some(addr) // boot-alias write: offset is addr itself
            } else {
                None
            };
            if let Some(off) = region_off {
                use crate::peripherals::flash::H5ProgAction;
                let action = self
                    .peripherals
                    .get_mut(flash_idx)
                    .and_then(|p| p.dev.as_any_mut())
                    .and_then(|a| a.downcast_mut::<crate::peripherals::flash::Flash>())
                    .map(|f| f.h5_program_byte(off, value));
                match action {
                    // Quad-word complete: read the 16 existing bytes, AND each
                    // with the buffered value, write back. This is the only
                    // store on the gate-on path.
                    Some(H5ProgAction::Commit { base, bytes }) => {
                        for (i, &nb) in bytes.iter().enumerate() {
                            let qoff = base + i as u64;
                            let existing = self
                                .flash
                                .read_u8(self.flash.base_addr + qoff)
                                .unwrap_or(0xFF);
                            self.flash
                                .write_u8(self.flash.base_addr + qoff, existing & nb);
                        }
                        self.note_memory_write();
                        for observer in &self.observers {
                            observer.on_memory_write(addr, old_value, value);
                        }
                        return Ok(());
                    }
                    // Buffered / inconsistent / not-programming: nothing stored
                    // (NSSR status already updated by the state machine).
                    Some(_) => return Ok(()),
                    // Downcast failed (should not happen): fall through.
                    None => {}
                }
            }
        }

        // nRF52 NVMC write-enable gate (mirrors the H5 gate above, nRF52
        // rules): a flash-region store is DROPPED unless CONFIG.Wen is set —
        // silicon ignores program writes while the NVMC is not in write mode.
        // With Wen set, the store commits as `existing & new`: flash bits
        // only flip 1→0. `None` (non-nRF52 bus) ⇒ skipped, byte-identical.
        if let Some(nvmc_idx) = self.nrf52_nvmc_idx {
            let region_off = if self.flash.read_u8(addr).is_some() {
                Some(addr - self.flash.base_addr)
            } else if self.flash_boot_alias
                && self.flash.base_addr != 0
                && addr < self.flash.data.len() as u64
            {
                Some(addr) // boot-alias write: offset is addr itself
            } else {
                None
            };
            if let Some(off) = region_off {
                let allowed = self
                    .peripherals
                    .get(nvmc_idx)
                    .and_then(|p| p.dev.as_any())
                    .and_then(|a| a.downcast_ref::<crate::peripherals::nrf52::nvmc::Nrf52Nvmc>())
                    .is_some_and(|n| n.write_enabled());
                if !allowed {
                    // Dropped on silicon: no commit, no error, no observers.
                    return Ok(());
                }
                let existing = self
                    .flash
                    .read_u8(self.flash.base_addr + off)
                    .unwrap_or(0xFF);
                self.flash
                    .write_u8(self.flash.base_addr + off, existing & value);
                self.note_memory_write();
                for observer in &self.observers {
                    observer.on_memory_write(addr, old_value, value);
                }
                return Ok(());
            }
        }

        let flash_alias_write = self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr < self.flash.data.len() as u64
            && self.flash.write_u8(self.flash.base_addr + addr, value);

        // Address this store actually routes to: the translated NS alias when
        // (and only when) the store falls through to a peripheral. Memory is
        // checked first, so a RAM/flash mapping is never shadowed, and for a
        // memory store this stays `addr` (see `resolve_ns_alias`).
        let mut mmio_addr = addr;
        let res = if self.ram.write_u8(addr, value)
            || self.flash.write_u8(addr, value)
            || flash_alias_write
            || self.extra_mem.iter_mut().any(|m| m.write_u8(addr, value))
        {
            self.note_memory_write();
            Ok(())
        } else {
            // Dynamic Peripherals
            mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    // Unclocked peripheral: the write is dropped on real silicon
                    // (the bus access never reaches the gated block), so status
                    // bits never change and the firmware visibly stalls.
                    return Ok(());
                }
                let off = mmio_addr - self.peripherals[idx].base;
                self.store_mmio_byte::<false>(idx, off, value).map(|_| ())
            } else {
                if std::env::var("LABWIRED_TRACE_VIOLATIONS").is_ok() {
                    eprintln!(
                        "BUS_VIOLATION write_u8 addr=0x{:08X} val=0x{:02X}",
                        addr, value
                    );
                }
                crate::fidelity::record_unmapped(addr, "write");
                Err(SimulationError::MemoryViolation(addr))
            }
        };

        if res.is_ok() {
            // Wake up the peripheral
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                self.finish_byte_mmio_write(idx, mmio_addr);
            }

            // Trigger observers, with the address the firmware actually issued
            // (the NS alias on a translated access) rather than the window it
            // resolved to.
            for observer in &self.observers {
                observer.on_memory_write(addr, old_value, value);
            }
        }

        res
    }

    fn read_u16(&self, addr: u64) -> SimResult<u16> {
        let addr = self.resolve_mem_alias(addr);
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_read(addr);
        }
        if let Some(val) = self.ram.read_u16(addr) {
            self.note_memory_read();
            return Ok(val);
        }
        // See read_u32: with optimized_bus_access off, peripherals (FlashXip)
        // win over the plain flash region at the same XIP address. extra_mem
        // always gets a word path (IRAM etc. never conflict with XIP windows).
        let flash_and_alias = |s: &Self| -> Option<u16> {
            if let Some(val) = s.flash.read_u16(addr) {
                return Some(val);
            }
            if s.flash_boot_alias && s.flash.base_addr != 0 && addr + 1 < s.flash.data.len() as u64
            {
                return s.flash.read_u16(s.flash.base_addr + addr);
            }
            None
        };
        let extra_mem_half = |s: &Self| -> Option<u16> {
            // Negative cache: skip the per-window bounds tests when this
            // address is in a proven hole between windows. See
            // `SystemBus::extra_mem_gap`.
            if s.extra_mem_surely_misses(addr, 2) {
                return None;
            }
            for mem in &s.extra_mem {
                if let Some(val) = mem.read_u16(addr) {
                    return Some(val);
                }
            }
            s.note_extra_mem_miss(addr);
            None
        };
        if self.config.optimized_bus_access {
            // extra_mem (bootrom, IRAM, …) must win over the low-address flash
            // alias: `flash_and_alias` maps addr < flash.size into
            // flash.base+addr, which would shadow RP2040/ESP mask ROM at 0x0
            // with XIP contents at flash.base+addr (e.g. 0xa10 → 0x10000a10).
            if let Some(val) = extra_mem_half(self) {
                self.note_memory_read();
                return Ok(val);
            }
            if let Some(val) = flash_and_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0);
                }
                let off = mmio_addr - self.peripherals[idx].base;
                self.note_mmio_read(idx, off);
                let r = self.peripherals[idx].dev.read_u16(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
        } else {
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0);
                }
                let off = mmio_addr - self.peripherals[idx].base;
                self.note_mmio_read(idx, off);
                let r = self.peripherals[idx].dev.read_u16(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
            if let Some(val) = extra_mem_half(self) {
                self.note_memory_read();
                return Ok(val);
            }
            if let Some(val) = flash_and_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
        }
        // Fall-through counts via per-byte note_memory_read in read_u8.
        let b0 = self.read_u8(addr)? as u16;
        let b1 = self.read_u8(addr + 1)? as u16;
        Ok(b0 | (b1 << 8))
    }

    fn read_u32(&self, addr: u64) -> SimResult<u32> {
        let addr = self.resolve_mem_alias(addr);
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_read(addr);
        }
        // Debug (env-gated): trace the driver's reads of a freshly-injected RX
        // buffer, to RE the rx-control header format the RX callback parses.
        if crate::peripherals::esp32c3::wifi_mac::rxbuf_trace_enabled() {
            let base = crate::peripherals::esp32c3::wifi_mac::RX_DBG_BUF
                .load(std::sync::atomic::Ordering::Relaxed) as u64;
            // Trace from 0x100 BEFORE the buffer (to catch the descriptor-list
            // reads, e.g. the descriptor at buf-0x7c) through the buffer.
            if base != 0 && (base.saturating_sub(0x100)..base + 512).contains(&addr) {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 200 {
                    let v = self.ram.read_u32(addr).unwrap_or(0);
                    eprintln!("[rxrd] +{:#05x} ({addr:#010x}) = {v:#010x}", addr - base);
                }
            }
        }
        // Cortex-M bit-band alias: return 0 or 1 based on the physical bit.
        // Only when the aliased byte is really backed — a vendor that decodes
        // peripherals inside the alias window (SAMD51) must reach them.
        if self.bit_band_enabled {
            if let Some((phys_byte, bit)) = Self::bit_band_translate(addr) {
                if self.bit_band_target_is_mapped(phys_byte) {
                    let byte_val = self.read_u8(phys_byte)?;
                    return Ok(((byte_val >> bit) & 1) as u32);
                }
            }
        }
        // Atomic register aliases: every alias of a register reads back the
        // aligned base register (the op only affects writes). True for both
        // families — pico-sdk documents it, and the Series-2 RM says a read of
        // a SET/CLR/TGL alias returns the register's value.
        if self.atomic_register_aliases.is_enabled() {
            if let Some((base, _)) = self.atomic_alias_redirect(addr) {
                return self.read_u32(base);
            }
        }

        if let Some(val) = self.ram.read_u32(addr) {
            self.note_memory_read();
            return Ok(val);
        }
        // Flash region + boot alias, and peripherals. With optimized_bus_access
        // off (C3 rom-boot) peripherals win over the plain flash region so an
        // MMU-translating FlashXip window overrides the zero-filled flash at the
        // same XIP address — otherwise a 4-byte instruction fetch at an XIP
        // address reads 0, misdecodes as 2-byte and the PC drifts (mirrors the
        // read_u8 fix). Linear extra_mem (IRAM/ROM/RTC) never conflicts with
        // those XIP windows, so it always gets a word-sized fast path — the
        // previous fall-through did 4× find_peripheral via read_u8.
        let flash_and_alias = |s: &Self| -> Option<u32> {
            if let Some(val) = s.flash.read_u32(addr) {
                return Some(val);
            }
            if s.flash_boot_alias && s.flash.base_addr != 0 && addr + 3 < s.flash.data.len() as u64
            {
                return s.flash.read_u32(s.flash.base_addr + addr);
            }
            None
        };
        let extra_mem_word = |s: &Self| -> Option<u32> {
            // Negative cache — see `extra_mem_half` in `read_u16` above. This
            // is the one that matters most: on the ESP32-C3 every instruction
            // fetch lands in `flash` at 0x4200_0000 and probes all five
            // declared windows on the way there.
            if s.extra_mem_surely_misses(addr, 4) {
                return None;
            }
            for mem in &s.extra_mem {
                if let Some(val) = mem.read_u32(addr) {
                    return Some(val);
                }
            }
            s.note_extra_mem_miss(addr);
            None
        };
        if self.config.optimized_bus_access {
            // Same ordering as read_u16: bootrom/IRAM in extra_mem must win
            // over the low-address flash alias (RP2040 mask ROM @ 0x0).
            if let Some(val) = extra_mem_word(self) {
                self.note_memory_read();
                return Ok(val);
            }
            if let Some(val) = flash_and_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0);
                }
                let off = mmio_addr - self.peripherals[idx].base;
                self.note_mmio_read(idx, off);
                let r = self.peripherals[idx].dev.read_u32(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
        } else {
            let mmio_addr = self.resolve_ns_alias(addr);
            if let Some(idx) = self.find_peripheral_index(mmio_addr) {
                if !self.is_peripheral_clocked(idx) {
                    self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
                    return Ok(0);
                }
                let off = mmio_addr - self.peripherals[idx].base;
                self.note_mmio_read(idx, off);
                let r = self.peripherals[idx].dev.read_u32(off);
                self.reconcile_level_after_read(idx);
                return r;
            }
            // IRAM / ROM / RTC after peripherals so XIP FlashXip still wins on
            // 0x4200_0000 / 0x3C00_0000 over zero-filled extra_mem twins.
            if let Some(val) = extra_mem_word(self) {
                self.note_memory_read();
                return Ok(val);
            }
            if let Some(val) = flash_and_alias(self) {
                self.note_memory_read();
                return Ok(val);
            }
        }
        // Fall-through counts via per-byte note_memory_read in read_u8.
        let b0 = self.read_u8(addr)? as u32;
        let b1 = self.read_u8(addr + 1)? as u32;
        let b2 = self.read_u8(addr + 2)? as u32;
        let b3 = self.read_u8(addr + 3)? as u32;
        Ok(b0 | (b1 << 8) | (b2 << 16) | (b3 << 24))
    }

    fn repeat_stable_read_u32(&self, addr: u64, count: u32) -> Option<SimResult<u32>> {
        if count == 0 {
            return None;
        }
        // Keep every alias and memory-precedence rule on the ordinary path.
        // The ESP32-C3 path this serves routes peripherals before XIP memory.
        if self.bit_band_enabled
            || self.atomic_register_aliases.is_enabled()
            || self.config.optimized_bus_access
        {
            return None;
        }
        let mmio_addr = self.resolve_ns_alias(addr);
        let idx = self.find_peripheral_index(mmio_addr)?;
        if !self.is_peripheral_clocked(idx) {
            self.note_gated_read(idx, mmio_addr - self.peripherals[idx].base);
            return Some(Ok(0));
        }
        let off = mmio_addr - self.peripherals[idx].base;
        let value = self.peripherals[idx]
            .dev
            .repeat_stable_read_u32(off, count)?;
        self.note_mmio_activities(idx, off, count);
        Some(value)
    }

    fn write_u16(&mut self, addr: u64, value: u16) -> SimResult<()> {
        let addr = self.resolve_mem_alias(addr);
        self.batch_stop.note_store(addr, 2);
        // Latch BEFORE the memory-policy and PMS gates below: uniform attempt
        // semantics across all four write widths — a store a gate rejects is
        // still an attempted access and latches; the machine discards the
        // latch if the step faults (see `Machine::advance`).
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_store(addr);
        }
        if self.try_plain_ram_store(addr, 2, value as u32) {
            return Ok(());
        }
        if let Some(r) = self.memory_policy_gate_store(addr) {
            return r;
        }
        // ESP32-C3 permission control (PMS): a store into a region the
        // SENSITIVE PMS marks non-writable is blocked on silicon and raises
        // ETS_CORE0_{I,D}RAM0_PMS_INTR_SOURCE. Inert (one bool test) unless
        // firmware has actually narrowed a region.
        if let Some(r) = self.esp32c3_pms_gate_store(addr) {
            return r;
        }
        // U5 program gate: half-word accesses during programming set SIZERR.
        if let Some(r) = self.try_u5_program_store(addr, 2, value as u32) {
            return r;
        }
        if let Some(r) = self.try_flash_owner_store(addr, 2, value as u32) {
            return r;
        }
        if let Some(r) = self.try_samd51_storage_store(addr, 2, value as u32) {
            return r;
        }
        let observed_old = if self.config.observe_wide_ram_stores && !self.observers.is_empty() {
            self.ram.read_u16(addr)
        } else {
            None
        };
        let mut wrote = self.ram.write_u16(addr, value) || self.flash.write_u16(addr, value);
        if !wrote
            && self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr + 1 < self.flash.data.len() as u64
        {
            wrote = self.flash.write_u16(self.flash.base_addr + addr, value);
        }
        if wrote {
            self.note_memory_write();
            if let Some(old) = observed_old {
                self.notify_ram_store_cold(addr, &old.to_le_bytes(), &value.to_le_bytes());
            }
            return Ok(());
        }
        let mmio_addr = self.resolve_ns_alias(addr);
        if let Some(idx) = self.find_peripheral_index(mmio_addr) {
            if !self.is_peripheral_clocked(idx) {
                return Ok(()); // unclocked peripheral: write dropped (gating)
            }
            let off = mmio_addr - self.peripherals[idx].base;
            self.note_mmio_activity(idx, off);
            // Plain memory (Xtensa IRAM/DRAM): every hook below this branch
            // exists for a device with a scheduler, an IRQ line, a bus or
            // legacy tick, attached SPI devices or a pad bracket, and
            // `is_plain_memory` promises none of those. Kept, in their
            // original order: the activity accounting above,
            // `ticks_remaining`, the store, the GPIO edge service (keyed by
            // address, not device kind) and observer notification.
            if self.peripherals[idx].dev.is_plain_memory() {
                #[cfg(debug_assertions)]
                self.debug_check_plain_memory(idx);
                let r = {
                    let p = &mut self.peripherals[idx];
                    p.ticks_remaining = 0;
                    p.dev.write_u16(off, value)
                };
                self.maybe_service_edge_driven_gpio_devices(idx);
                if r.is_ok() {
                    self.notify_peripheral_store(addr, &value.to_le_bytes());
                }
                return r;
            }
            #[cfg(feature = "event-scheduler")]
            self.sync_scheduler_peripheral(idx);
            let motor_control_write = self.begin_motor_control_write(idx);
            self.maybe_latch_dc(idx);
            // One test instead of four calls. See `pad_brackets_present`.
            let brackets = self.pad_brackets_present();
            let (c3_io_mux_capture, rp_io_bank0_capture, pad_control_capture) = if brackets {
                (
                    self.begin_esp32c3_io_mux_write(idx),
                    self.begin_rp2040_io_bank0_write(idx),
                    self.begin_pad_control_write(idx),
                )
            } else {
                (None, None, false)
            };
            let pad_claim_capture = brackets && self.begin_pad_claim_write(idx);
            let rtc_io_capture = self.begin_rtc_io_write(idx);
            let r = {
                let p = &mut self.peripherals[idx];
                p.ticks_remaining = 0;
                p.dev.write_u16(off, value)
            };
            if r.is_ok() && motor_control_write {
                self.finish_motor_control_write(idx);
            }
            if r.is_ok() && brackets {
                self.finish_esp32c3_io_mux_write(c3_io_mux_capture);
                self.finish_rp2040_io_bank0_write(rp_io_bank0_capture);
                self.finish_pad_control_write(idx, pad_control_capture, off, 2, u32::from(value));
                self.finish_pad_claim_write(pad_claim_capture);
            }
            if r.is_ok() {
                self.finish_rtc_io_write(rtc_io_capture);
            }

            self.maybe_service_edge_driven_gpio_devices(idx);
            #[cfg(feature = "event-scheduler")]
            self.collect_scheduled_events(idx);
            if r.is_ok() {
                let base = self.peripherals[idx].base;
                self.sync_esp32c3_irq_cache_write(idx, mmio_addr - base);
                // Same write choke, ESP32-S3 interrupt matrix: a level moved by
                // this write (above all the FROM_CPU self-IPI that implements
                // `portYIELD_WITHIN_API`) must reach the core on the NEXT
                // instruction, not at the next peripheral tick.
                self.sync_esp32s3_irq_write(idx);
                // Same write choke, for the C3 permission-control unit: a
                // write into the SENSITIVE PMS span re-derives the permission
                // map (and honours a VIOLATE_CLR pulse).
                self.sync_esp32c3_pms_write(idx, mmio_addr - base);
                self.refresh_legacy_tick_index(idx);
                self.refresh_legacy_tick_peer_write_observers(idx);
                self.refresh_bus_tick_index(idx);
                self.sync_timer_kernel_clocks(idx);
                self.sync_peripheral_reset_holds(idx);
                self.deliver_exti_line_edges(idx);
                // Level reconcile at the write choke (single- and multi-line
                // level sources): see `reconcile_irq_levels_after_write`.
                self.reconcile_irq_levels_after_write(idx);
                self.notify_peripheral_store(addr, &value.to_le_bytes());
            }
            return r;
        }
        self.write_u8(addr, (value & 0xFF) as u8)?;
        self.write_u8(addr + 1, ((value >> 8) & 0xFF) as u8)?;
        Ok(())
    }

    fn write_u32(&mut self, addr: u64, value: u32) -> SimResult<()> {
        let addr = self.resolve_mem_alias(addr);
        self.batch_stop.note_store(addr, 4);
        // Latch BEFORE the memory-policy and PMS gates below: uniform attempt
        // semantics across all four write widths — a store a gate rejects is
        // still an attempted access and latches; the machine discards the
        // latch if the step faults (see `Machine::advance`).
        if !self.debug_watches.is_empty() && !self.debug_watch_host_bypass.get() {
            self.note_debug_watch_store(addr);
        }
        if self.try_plain_ram_store(addr, 4, value) {
            return Ok(());
        }
        if let Some(r) = self.memory_policy_gate_store(addr) {
            return r;
        }
        // ESP32-C3 permission control (PMS): a store into a region the
        // SENSITIVE PMS marks non-writable is blocked on silicon and raises
        // ETS_CORE0_{I,D}RAM0_PMS_INTR_SOURCE. Inert (one bool test) unless
        // firmware has actually narrowed a region.
        if let Some(r) = self.esp32c3_pms_gate_store(addr) {
            return r;
        }
        // U5 quad-word program gate (opt-in, U5 FLASH only): a 32-bit store in
        // the flash region feeds the 4-word buffer; the 4th word commits as
        // AND(existing, new) and sets EOP. Consumed before the direct flash
        // commit below (which would otherwise bypass the machine entirely).
        if let Some(r) = self.try_u5_program_store(addr, 4, value) {
            return r;
        }
        if let Some(r) = self.try_flash_owner_store(addr, 4, value) {
            return r;
        }
        if let Some(r) = self.try_samd51_storage_store(addr, 4, value) {
            return r;
        }
        // Atomic register aliases: a write to a +0x1000/0x2000/0x3000 alias of
        // a peripheral register is a read-modify-write on the aligned base
        // register. The base access recurses into the normal path (its alias
        // bits are clear), so there is no further alias.
        if self.atomic_register_aliases.is_enabled() {
            if let Some((base, op)) = self.atomic_alias_redirect(addr) {
                let cur = self.read_u32(base)?;
                let new = match op {
                    crate::bus::AtomicAliasOp::Xor => cur ^ value,
                    crate::bus::AtomicAliasOp::Set => cur | value,
                    crate::bus::AtomicAliasOp::Clr => cur & !value,
                };
                // Flag CLR so write-clear peripherals can accept an absolute
                // post-clear image (pico-sdk) without treating it as a W1C mask.
                // Every alias op hands the peripheral a computed FINAL image.
                // A register that is not plain read-write has to know that, or
                // it re-interprets the image as a mask — which is how an
                // EFR32 `IF_CLR` write turned into a no-op.
                return crate::bus::with_alias_absolute_write(|| {
                    if matches!(op, crate::bus::AtomicAliasOp::Clr) {
                        crate::bus::with_clr_alias_write(|| self.write_u32(base, new))
                    } else {
                        self.write_u32(base, new)
                    }
                });
            }
        }
        // Debug: trace WiFi MAC-window writes (env-gated) to RE the TX path.
        if (0x6003_3000..0x6003_6000).contains(&addr) && std::env::var("LABWIRED_MAC_TRACE").is_ok()
        {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 600 {
                eprintln!("[macw] {addr:#010x} <= {value:#010x}");
            }
        }
        // Cortex-M bit-band alias translation (peripheral: 0x42000000-0x43FFFFFF,
        // SRAM: 0x22000000-0x23FFFFFF).  Each alias word maps to one bit of the
        // physical address.  Writing 1 sets the bit; writing 0 clears it.
        // Same backing check as the read side: a vendor peripheral decoded in
        // the alias window is a peripheral, not an alias.
        if self.bit_band_enabled {
            if let Some((phys_byte, bit)) = Self::bit_band_translate(addr) {
                if self.bit_band_target_is_mapped(phys_byte) {
                    let old = self.read_u8(phys_byte)?;
                    let new_byte = if value & 1 != 0 {
                        old | (1 << bit)
                    } else {
                        old & !(1 << bit)
                    };
                    return self.write_u8(phys_byte, new_byte);
                }
            }
        }

        let observed_old = if self.config.observe_wide_ram_stores && !self.observers.is_empty() {
            self.ram.read_u32(addr)
        } else {
            None
        };
        let mut wrote = self.ram.write_u32(addr, value) || self.flash.write_u32(addr, value);
        if !wrote
            && self.flash_boot_alias
            && self.flash.base_addr != 0
            && addr + 3 < self.flash.data.len() as u64
        {
            wrote = self.flash.write_u32(self.flash.base_addr + addr, value);
        }
        if wrote {
            self.note_memory_write();
            if let Some(old) = observed_old {
                self.notify_ram_store_cold(addr, &old.to_le_bytes(), &value.to_le_bytes());
            }
            return Ok(());
        }
        let mmio_addr = self.resolve_ns_alias(addr);
        if let Some(idx) = self.find_peripheral_index(mmio_addr) {
            if !self.is_peripheral_clocked(idx) {
                return Ok(()); // unclocked peripheral: write dropped (gating)
            }
            let off = mmio_addr - self.peripherals[idx].base;
            self.note_mmio_activity(idx, off);
            // Plain memory (Xtensa IRAM/DRAM): every hook below this branch
            // exists for a device with a scheduler, an IRQ line, a bus or
            // legacy tick, attached SPI devices or a pad bracket, and
            // `is_plain_memory` promises none of those. Kept, in their
            // original order: the activity accounting above,
            // `ticks_remaining`, the store, the GPIO edge service (keyed by
            // address, not device kind) and observer notification.
            if self.peripherals[idx].dev.is_plain_memory() {
                #[cfg(debug_assertions)]
                self.debug_check_plain_memory(idx);
                let r = {
                    let p = &mut self.peripherals[idx];
                    p.ticks_remaining = 0;
                    p.dev.write_u32(off, value)
                };
                self.maybe_service_edge_driven_gpio_devices(idx);
                if r.is_ok() {
                    self.notify_peripheral_store(addr, &value.to_le_bytes());
                }
                return r;
            }
            #[cfg(feature = "event-scheduler")]
            self.sync_scheduler_peripheral(idx);
            let motor_control_write = self.begin_motor_control_write(idx);
            self.maybe_latch_dc(idx);
            // One test instead of four calls. See `pad_brackets_present`.
            let brackets = self.pad_brackets_present();
            let (c3_io_mux_capture, rp_io_bank0_capture, pad_control_capture) = if brackets {
                (
                    self.begin_esp32c3_io_mux_write(idx),
                    self.begin_rp2040_io_bank0_write(idx),
                    self.begin_pad_control_write(idx),
                )
            } else {
                (None, None, false)
            };
            let pad_claim_capture = brackets && self.begin_pad_claim_write(idx);
            let rtc_io_capture = self.begin_rtc_io_write(idx);
            let r = {
                let p = &mut self.peripherals[idx];
                p.ticks_remaining = 0;
                p.dev.write_u32(off, value)
            };
            if r.is_ok() && motor_control_write {
                self.finish_motor_control_write(idx);
            }
            if r.is_ok() && brackets {
                self.finish_esp32c3_io_mux_write(c3_io_mux_capture);
                self.finish_rp2040_io_bank0_write(rp_io_bank0_capture);
                self.finish_pad_control_write(idx, pad_control_capture, off, 4, value);
                self.finish_pad_claim_write(pad_claim_capture);
            }
            if r.is_ok() {
                self.finish_rtc_io_write(rtc_io_capture);
            }

            self.maybe_service_edge_driven_gpio_devices(idx);
            #[cfg(feature = "event-scheduler")]
            self.collect_scheduled_events(idx);
            if r.is_ok() {
                let base = self.peripherals[idx].base;
                self.sync_esp32c3_irq_cache_write(idx, mmio_addr - base);
                // Same write choke, ESP32-S3 interrupt matrix: a level moved by
                // this write (above all the FROM_CPU self-IPI that implements
                // `portYIELD_WITHIN_API`) must reach the core on the NEXT
                // instruction, not at the next peripheral tick.
                self.sync_esp32s3_irq_write(idx);
                // Same write choke, for the C3 permission-control unit: a
                // write into the SENSITIVE PMS span re-derives the permission
                // map (and honours a VIOLATE_CLR pulse).
                self.sync_esp32c3_pms_write(idx, mmio_addr - base);
                self.refresh_legacy_tick_index(idx);
                self.refresh_legacy_tick_peer_write_observers(idx);
                self.refresh_bus_tick_index(idx);
                self.sync_timer_kernel_clocks(idx);
                self.sync_peripheral_reset_holds(idx);
                self.deliver_exti_line_edges(idx);
                // Level reconcile at the write choke (single- and multi-line
                // level sources): see `reconcile_irq_levels_after_write`.
                self.reconcile_irq_levels_after_write(idx);
                self.notify_peripheral_store(addr, &value.to_le_bytes());
            }
            return r;
        }
        self.write_u8(addr, (value & 0xFF) as u8)?;
        self.write_u8(addr + 1, ((value >> 8) & 0xFF) as u8)?;
        self.write_u8(addr + 2, ((value >> 16) & 0xFF) as u8)?;
        self.write_u8(addr + 3, ((value >> 24) & 0xFF) as u8)?;
        Ok(())
    }

    /// Fast-path fetch slice for the CPU instruction-fetch cache
    /// (#119 Phase 1.2). Returns `Some((base, end, slice))` when `pc`
    /// lands inside a `RamPeripheral` we can serve directly; falls
    /// through to `None` (slow path) for any other peripheral kind or
    /// unmapped addresses.
    ///
    /// The returned slice borrows the peripheral's backing buffer for
    /// the duration of the call. The CPU stashes a raw pointer derived
    /// from it; the `RamPeripheral` INVARIANT (no resize) keeps that
    /// pointer valid until the peripheral is dropped, but the CPU MUST
    /// invalidate the cache on any bus write into the cached range
    /// and on snapshot restore. Reads from non-RAM peripherals (e.g.
    /// `RomThunkBank`, GPIO, declarative peripherals) keep going
    /// through the slow path so side effects fire as before.
    fn plain_memory_slice(&self, addr: u64) -> Option<(u64, u64, &[u8])> {
        // A mirror serves its target's bytes, clipped to the mirror window and
        // reported in the mirror's own address space.
        if !self.mem_aliases.is_empty() {
            if let Some(a) = self
                .mem_aliases
                .iter()
                .find(|a| addr >= a.start && addr < a.end)
            {
                let (base, end, data) = self.plain_memory_slice_at(a.target + (addr - a.start))?;
                let lo = base.max(a.target);
                let hi = end.min(a.target + (a.end - a.start));
                let slice = &data[(lo - base) as usize..(hi - base) as usize];
                return Some((a.start + (lo - a.target), a.start + (hi - a.target), slice));
            }
        }
        self.plain_memory_slice_at(addr)
    }

    fn plain_ram_store_unobserved(&self, addr: u64, len: u64) -> bool {
        // The conditions under which `try_plain_ram_store` commits a store
        // as a bare RAM write, plus the batch-stop watch every store notes
        // first. An aliased address is refused: the proof keys stores by the
        // address the core used.
        len > 0
            && self.resolve_mem_alias(addr) == addr
            && self.ram.read_u8(addr).is_some()
            && self.ram.read_u8(addr + len - 1).is_some()
            && self.debug_watches.is_empty()
            && !self.memory_policy.active()
            && !self.esp32c3_pms_armed
            && self.observers.is_empty()
            && !self.batch_stop.would_hit(addr, len)
    }

    fn fetch_slice(&self, pc: u64) -> Option<(u64, u64, &[u8])> {
        let idx = self.find_peripheral_index(pc)?;
        let entry = self.peripherals.get(idx)?;
        let any = entry.dev.as_any()?;
        let ram = any.downcast_ref::<crate::system::xtensa::RamPeripheral>()?;
        let (ptr, len) = ram.backing_ptr_len();
        // SAFETY: `RamPeripheral`'s backing `Vec` is fixed-size at
        // construction (see struct-level INVARIANT in
        // `system::xtensa::RamPeripheral`). The `&self` borrow on the
        // bus keeps the peripheral entry alive for the duration of
        // this borrow. We're only producing a read-only `&[u8]` from
        // a `*const u8`; no concurrent `borrow_mut` is in flight
        // because reads don't mutate.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some((entry.base, entry.base.saturating_add(entry.size), slice))
    }

    fn check_fetch_permission(&mut self, pc: u64) -> crate::FetchPermission {
        if !self.esp32c3_pms_armed {
            return crate::FetchPermission::Allowed;
        }
        match self.esp32c3_pms_check_fetch(pc) {
            crate::bus::pms::PmsOutcome::Allowed => crate::FetchPermission::Allowed,
            crate::bus::pms::PmsOutcome::BlockedFaultRaised => {
                crate::FetchPermission::DeniedFaultRaised
            }
            crate::bus::pms::PmsOutcome::BlockedUndeliverable => {
                crate::FetchPermission::DeniedUndeliverable
            }
        }
    }

    fn execute_dma(&mut self, requests: &[crate::DmaRequest]) -> SimResult<()> {
        for req in requests {
            self.execute_dma_request(req)?;
        }
        Ok(())
    }

    fn with_peripheral_mut(
        &mut self,
        name: &str,
        f: &mut dyn FnMut(&mut dyn crate::Peripheral),
    ) -> bool {
        let Some(idx) = self.find_peripheral_index_by_name(name) else {
            return false;
        };
        f(&mut *self.peripherals[idx].dev);
        self.refresh_legacy_tick_index(idx);
        self.refresh_legacy_tick_peer_write_observers(idx);
        self.collect_scheduled_events(idx);
        true
    }

    fn config(&self) -> &crate::SimulationConfig {
        &self.config
    }

    fn external_irq_lines(&self) -> u32 {
        self.irq_fabric.esp32c3.irq_lines
    }

    #[cfg(feature = "event-scheduler")]
    fn has_pending_schedule(&self) -> bool {
        !self.pending_schedule.is_empty()
    }

    #[cfg(feature = "event-scheduler")]
    fn earliest_pending_deadline(&self) -> Option<u64> {
        self.pending_schedule
            .iter()
            .map(|(_, deadline, _)| *deadline)
            .min()
    }

    fn current_cycle(&self) -> u64 {
        self.current_cycle
    }

    fn publish_cycle(&mut self, cycle: u64) {
        self.set_current_cycle(cycle);
    }

    /// Overridden so the hot path is one dispatch and one field update. The
    /// trait default would re-dispatch `current_cycle` and `publish_cycle`
    /// through the vtable, which is the cost this exists to remove.
    fn advance_cycle(&mut self, delta: u64) {
        self.set_current_cycle(self.current_cycle + delta);
    }

    fn peripheral_tick_interval(&self) -> u32 {
        self.config.peripheral_tick_interval.max(1)
    }

    fn block_cache_eligible(&self) -> bool {
        !self.requires_cycle_accurate() && self.debug_watches.is_empty()
    }

    fn read_flash_entry_word(&self, pc: u64) -> Option<u32> {
        self.read_flash_entry_word_impl(pc)
    }

    fn read_block_cache_code(&self, pc: u64, max_bytes: usize) -> Option<(Vec<u8>, bool, bool)> {
        self.read_block_cache_code_impl(pc, max_bytes)
    }

    fn ram_data_mut(&mut self) -> Option<&mut [u8]> {
        Some(&mut self.ram.data)
    }

    fn semihost_write(&mut self, bytes: &[u8]) {
        self.semihost.write(bytes);
    }

    fn semihost_read(&mut self, dst: &mut [u8]) -> usize {
        self.semihost.pop_input(dst)
    }

    fn semihost_note_attached(&mut self) {
        self.semihost.note_attached();
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn clock_parking_spi(&mut self, mosi: u8) -> u8 {
        Self::clock_parking_spi(self, mosi)
    }

    fn clock_parking_spi_on(&mut self, controller: &str, mosi: u8) -> u8 {
        Self::clock_parking_spi_on(self, controller, mosi)
    }

    fn sync_parking_spi_cs(&mut self) -> bool {
        Self::sync_parking_spi_cs(self)
    }

    fn parking_spi_accepts_clock(&self) -> bool {
        for entry in &self.peripherals {
            if let Some(devs) = entry.dev.spi_attached_devices() {
                if devs
                    .iter()
                    .any(|d| d.is_selected() || d.clocks_when_deselected())
                {
                    return true;
                }
            }
        }
        false
    }

    fn device_write_bypass(&self) -> bool {
        Self::device_write_bypass(self)
    }

    fn set_device_write_bypass(&mut self, on: bool) {
        Self::set_device_write_bypass(self, on)
    }

    fn read_gpio_output_by_label(&self, pin: &str) -> Option<bool> {
        let (addr, bit) = Self::resolve_pin_odr(self, pin)?;
        // Canonical routing, not the first window holding `addr`: the
        // ESP32-S3 `low_mmio` catch-all also spans the GPIO block.
        let peripheral = &self.peripherals[self.find_peripheral_index(addr)?];
        if peripheral.dev.gpio_routing(bit)?.mode != crate::peripherals::gpio::GpioMode::Output {
            return None;
        }
        peripheral.dev.read_gpio_output(bit)
    }

    fn has_mmio_window(&self, addr: u64) -> bool {
        self.find_peripheral_index(addr).is_some()
    }

    fn dma_rx_request(&self, addr: u64) -> Option<bool> {
        let idx = self.dma_rx_endpoint_index(addr)?;
        let p = &self.peripherals[idx];
        p.dev
            .dma_rx_request(addr - p.base)
            .map(|ready| self.is_peripheral_clocked(idx) && ready)
    }

    fn dma_triggers_at(&self, addr: u64) -> Option<(u32, u32)> {
        let idx = self.dma_tx_endpoint_index(addr)?;
        self.peripherals[idx].dev.dma_triggers()
    }

    fn take_dma_trigger(&mut self, source: u32) -> Option<bool> {
        // Trigger sources are unique per chip: the first peripheral raising it answers.
        self.peripherals
            .iter_mut()
            .find_map(|p| p.dev.take_dma_trigger(source))
    }

    fn dma_tx_request(&self, addr: u64) -> Option<bool> {
        let idx = self.dma_tx_endpoint_index(addr)?;
        let p = &self.peripherals[idx];
        p.dev
            .dma_tx_request(addr - p.base)
            .map(|ready| self.is_peripheral_clocked(idx) && ready)
    }

    fn try_dma_write_tx_u8(&mut self, addr: u64, value: u8) -> SimResult<bool> {
        let idx = self.dma_tx_endpoint_index(addr).ok_or_else(|| {
            SimulationError::NotImplemented(
                "TX DMA requires a canonical unshadowed endpoint".into(),
            )
        })?;
        if self.dma_tx_request(addr) != Some(true) {
            return Ok(false);
        }
        let off = addr - self.peripherals[idx].base;
        let old_value = self.peripherals[idx].dev.peek(off).unwrap_or(0);
        let accepted = self.store_mmio_byte::<true>(idx, off, value)?;
        if accepted {
            self.finish_byte_mmio_write(idx, addr);
            for observer in &self.observers {
                observer.on_memory_write(addr, old_value, value);
            }
        }
        Ok(accepted)
    }

    fn admits_ram_only_dma_extent(&self, start: u64, length: u64) -> bool {
        let contains = |base: u64, size: usize, address: u64| {
            address
                .checked_sub(base)
                .is_some_and(|offset| offset < size as u64)
        };
        (0..length).all(|offset| {
            let Some(address) = start.checked_add(offset) else {
                return false;
            };
            // Routing windows remain present while a bus-assisted model is
            // swapped out. Reject aliases and overlapping MMIO before RAM.
            if self.has_mmio_window(self.resolve_ns_alias(address)) {
                return false;
            }
            if contains(self.ram.base_addr, self.ram.data.len(), address) {
                return true;
            }
            !(contains(self.flash.base_addr, self.flash.data.len(), address)
                || (self.flash_boot_alias && address < self.flash.data.len() as u64)
                || self
                    .extra_mem
                    .iter()
                    .any(|memory| contains(memory.base_addr, memory.data.len(), address)))
        })
    }

    /// Hand the CPU-owned pull-up-disable switch to every pin port, each
    /// change bracketed for push capture (a pulled input that nothing outside
    /// holds moves, and so does a `gpio_net` member's own drive).
    fn set_pull_ups_disabled(&mut self, disabled: bool) {
        for p in &mut self.peripherals {
            let Some(port) = p.dev.pins_mut() else {
                continue;
            };
            crate::pins::watch_begin(port);
            port.set_pull_ups_disabled(disabled);
            crate::pins::watch_end(port);
        }
    }

    fn tick_peripherals(&mut self) -> Vec<u32> {
        let (interrupts, _costs) = self.tick_peripherals_fully();
        interrupts
    }

    fn clear_nvic_pending(&mut self, exception_num: u32) {
        if exception_num >= 16 {
            if let Some(nvic) = &self.nvic {
                let irq = exception_num - 16;
                let idx = (irq / 32) as usize;
                let bit = irq % 32;
                if idx < nvic.ispr.len() {
                    // Exception entry clears the pending bit outright. A level
                    // source that is still asserted re-pends through the bus
                    // level sampling, as the NVIC does at exception return;
                    // re-pending here re-entered the handler before it could
                    // clear the source (USART RXNE storm under the scheduler).
                    nvic.ispr[idx].fetch_and(!(1 << bit), Ordering::SeqCst);
                }
            }
            self.unpark_level_events(exception_num - 16);
        }
    }

    fn is_nvic_irq_pending(&self, exception_num: u32) -> bool {
        if exception_num < 16 {
            return true; // Non-NVIC exceptions (SysTick, PendSV, etc.) are always live.
        }
        if let Some(nvic) = &self.nvic {
            let irq = exception_num - 16;
            let idx = (irq / 32) as usize;
            let bit = irq % 32;
            if idx < nvic.ispr.len() {
                return (nvic.ispr[idx].load(Ordering::SeqCst) & (1 << bit)) != 0;
            }
        }
        true // No NVIC — assume pending (safe conservative default).
    }

    fn get_rom_thunk(
        &self,
        pc: u32,
    ) -> Option<crate::peripherals::esp_xtensa_common::rom_thunks::RomThunkFn> {
        let thunk = SystemBus::get_rom_thunk(self, pc);
        // A thunk is host code with effects of its own (an APP_CPU release,
        // a cross-core hand-off): an armed batch ends on it, as on a device.
        if thunk.is_some() {
            self.batch_stop.note_device_access();
        }
        thunk
    }

    fn route_irq_source_to_cpu_irq(&self, source_id: u32) -> Option<u8> {
        SystemBus::route_irq_source_to_cpu_irq(self, source_id)
    }

    fn pending_cpu_irqs(&self, core_id: u8) -> u32 {
        // Two cross-core delivery paths coexist after the dual-core merge:
        //   * ESP32-S3 (intmatrix registered): the aggregator routes every
        //     asserting source — including the FROM_CPU IPI sources
        //     79→core0 / 80→core1 — into this per-core array.
        //   * ESP32-classic (no intmatrix, DPORT instead): the array stays
        //     empty and cross-core FROM_CPU IPIs come from the DPORT matrix.
        // Each path contributes 0 on the other chip, so OR-ing is safe and
        // keeps both dual-core models working.
        self.pending_cpu_irqs[(core_id & 1) as usize] | self.dport_cross_core_pending(core_id)
    }

    fn clear_cpu_irq_pending(&mut self, core_id: u8, slot: u8) {
        self.pending_cpu_irqs[(core_id & 1) as usize] &= !(1u32 << slot);
    }

    fn resettle_cpu_irq_levels(&mut self) {
        // Walk-free ESP32-S3 only. Everywhere else the per-cycle aggregation
        // still rebuilds `pending_cpu_irqs` from the live source levels on the
        // next tick, so re-deriving here would be duplicated work — and on a
        // walk-ON bus it would recompute from `walk_sources` that the next
        // walk has not rebuilt yet, i.e. from stale input.
        //
        // Deliberately NOT `refresh_esp32s3_sched_sources()` first: a dispatch
        // changes the ROUTED bitmap, never the source levels behind it. The
        // recompute folds the sched-source bitmap the choke/event path already
        // maintains, so this costs an array walk over the asserting sources and
        // no peripheral poll at all. (The C3's per-tick aggregation does re-poll
        // each time; it can, because it only runs on buses that still tick.)
        #[cfg(feature = "event-scheduler")]
        if self.legacy_walk_disabled {
            if self.irq_fabric.esp32s3.routing {
                self.recompute_esp32s3_irq_lines();
            }
            // Classic ESP32 (DPORT matrix), walk-free the same way. A
            // scheduler-driven source (I2C0) lives only in `sched_sources`,
            // and with no per-cycle aggregation nothing else re-routes it
            // after dispatch. The ISR then read `RSR.INTERRUPT` as zero,
            // `_xt_lowint1` called no handler, and Arduino `Wire` on ESP32
            // timed out on every transfer (core#1712). The recompute folds the
            // stored sources and polls no peripheral; it returns early when no
            // DPORT owns the routing.
            self.recompute_esp32_classic_irq_lines();
        }
    }
}

/// What [`f1_store`] did, for the bus to report after the FLASH borrow ends.
struct F1StoreOutcome {
    result: SimResult<()>,
    /// The backing store changed (erase or program): invalidate decode caches.
    memory_changed: bool,
    /// The programmed half-word, for store observers.
    programmed: Option<[u8; 2]>,
}

/// STM32F1 FPEC gate (RM0008 §3.3, PM0075 §2.3). Two kinds of store reach it:
/// * a word store to FLASH_CR. The gate performs it, then applies the PER/MER
///   erase it starts to the backing store at once, so the erase is visible
///   before the next instruction (HAL programs right after it);
/// * a store to main flash, which goes through `Flash::f1_program_store`.
///
/// Every other store returns `None` and takes the normal path.
fn f1_store(
    flash_dev: &mut crate::peripherals::flash::Flash,
    mem: &mut crate::memory::LinearMemory,
    ctrl_base: u64,
    addr: u64,
    width: u8,
    value: u32,
) -> Option<F1StoreOutcome> {
    use crate::peripherals::flash::{F1ProgAction, FlashOp};
    if addr == ctrl_base + 0x10 && width == 4 {
        if let Err(e) = crate::Peripheral::write_u32(flash_dev, 0x10, value) {
            return Some(F1StoreOutcome {
                result: Err(e),
                memory_changed: false,
                programmed: None,
            });
        }
        let memory_changed = match flash_dev.drain_pending_op() {
            Some(FlashOp::EraseSector { sector, .. }) => {
                let (_, page) = flash_dev.flash_geometry();
                // A page outside the mapped flash erases nothing.
                mem.fill(u64::from(sector) * page, page, 0xFF);
                true
            }
            Some(_) => {
                let len = mem.data.len() as u64;
                mem.fill(0, len, 0xFF);
                true
            }
            None => false,
        };
        return Some(F1StoreOutcome {
            result: Ok(()),
            memory_changed,
            programmed: None,
        });
    }
    mem.read_u8(addr)?;
    let off = addr - mem.base_addr;
    let half = mem.base_addr + (off & !1);
    let existing = u16::from_le_bytes([
        mem.read_u8(half).unwrap_or(0xFF),
        mem.read_u8(half + 1).unwrap_or(0xFF),
    ]);
    Some(
        match flash_dev.f1_program_store(off, width, value, existing) {
            F1ProgAction::Commit { offset, value } => {
                let bytes = value.to_le_bytes();
                mem.write_u8(mem.base_addr + offset, bytes[0]);
                mem.write_u8(mem.base_addr + offset + 1, bytes[1]);
                F1StoreOutcome {
                    result: Ok(()),
                    memory_changed: true,
                    programmed: Some(bytes),
                }
            }
            F1ProgAction::Dropped => F1StoreOutcome {
                result: Ok(()),
                memory_changed: false,
                programmed: None,
            },
            F1ProgAction::NotHalfWord => F1StoreOutcome {
                result: Err(SimulationError::MemoryViolation(addr)),
                memory_changed: false,
                programmed: None,
            },
        },
    )
}
