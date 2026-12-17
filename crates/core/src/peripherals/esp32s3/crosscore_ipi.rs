// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-S3 cross-core software interrupt registers
//! (`SYSTEM_CPU_INTR_FROM_CPU_0..3`, `0x600C_0030..0x600C_0040`).
//!
//! These four registers are the SMP cross-core doorbell. ESP-IDF's
//! `crosscore_int_ll_trigger_interrupt(core)` writes a non-zero value to
//! `SYSTEM_CPU_INTR_FROM_CPU_{core}_REG`, which asserts the *level*
//! interrupt source `FROM_CPU_INTR{core}` on the **other** core. That
//! core's `esp_crosscore_isr` runs, clears the register (writes 0), and
//! services the reason mask (yield / IPC). Without this doorbell the
//! FreeRTOS SMP scheduler can never yield a remote core or run a pinned
//! task on it — the deadlock that strands `loopTask`.
//!
//! ## Faithful modeling
//!
//! Each register is a plain R/W latch. Because the sources are *level*
//! (held high while the register is non-zero, per `soc/interrupts.h`:
//! "interrupt N generated from a CPU, level"), we re-assert them every
//! tick: `tick()` emits source ID `79 + n` for every `FROM_CPU_n`
//! register that is currently non-zero. Routing to the correct core is
//! handled downstream by the interrupt matrix — core 0 binds source 79
//! on its CORE0 map half, core 1 binds source 80 on its CORE1 half (see
//! [`crate::peripherals::esp32s3::intmatrix`]). When the receiving core's
//! ISR writes 0, the next tick stops asserting the source.
//!
//! Source numbering (esp-idf `soc/esp32s3/interrupts.h`):
//!   FROM_CPU_INTR0 = 79, FROM_CPU_INTR1 = 80, INTR2 = 81, INTR3 = 82.

use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};

/// MMIO base: `SYSTEM_CPU_INTR_FROM_CPU_0_REG` (`DR_REG_SYSTEM_BASE + 0x30`).
pub const BASE: u64 = 0x600C_0030;
/// Covers FROM_CPU_0..3 (4 words).
pub const SIZE: u64 = 0x10;

/// `FROM_CPU_INTR0` interrupt source ID; `FROM_CPU_INTR{n}` = `BASE + n`.
const FROM_CPU_SOURCE_BASE: u32 = 79;

#[derive(Debug)]
pub struct Esp32s3CrossCoreIpi {
    /// Latched value of FROM_CPU_0..3. Non-zero = the source is asserting.
    from_cpu: [u32; 4],

    /// `FROM_CPU_INTR0` source ID (S3: 79; S2: 28, `ETS_FROM_CPU_INTR0_SOURCE`).
    source_base: u32,

    /// Bus-published cycle clock (walk-free level export).
    clock: Option<CycleClock>,
}

impl Default for Esp32s3CrossCoreIpi {
    fn default() -> Self {
        Self {
            from_cpu: [0; 4],
            source_base: FROM_CPU_SOURCE_BASE,
            clock: None,
        }
    }
}

impl Esp32s3CrossCoreIpi {
    pub fn new() -> Self {
        Self::default()
    }

    /// ESP32-S2: the same four `CPU_INTR_FROM_CPU_n` latches, at SYSTEM +
    /// 0x58 (`DPORT_CPU_INTR_FROM_CPU_0_REG`), raising sources 28..31. The
    /// single-core S2's FreeRTOS port yields through FROM_CPU_0.
    pub fn new_esp32s2() -> Self {
        Self {
            source_base: 28,
            ..Self::default()
        }
    }

    /// ESP32-S31: `HP_SYSTEM_CPU_INT_FROM_CPU_0..3_REG` at HP_SYSTEM + 0x10
    /// (`DR_REG_HP_SYS_BASE` 0x2058_6000, `hp_system_reg.h`), raising sources
    /// 65..68 (`ETS_CPU_INTR_FROM_CPU_0..3_SOURCE`, `soc/interrupts.h`).
    pub fn new_esp32s31() -> Self {
        Self {
            source_base: 65,
            ..Self::default()
        }
    }

    fn word(&self, offset: u64) -> u32 {
        let idx = ((offset & !3) / 4) as usize;
        self.from_cpu.get(idx).copied().unwrap_or(0)
    }
}

impl Peripheral for Esp32s3CrossCoreIpi {
    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.word(offset);
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let idx = ((offset & !3) / 4) as usize;
        if let Some(w) = self.from_cpu.get_mut(idx) {
            let byte_off = (offset & 3) * 8;
            *w &= !(0xFFu32 << byte_off);
            *w |= (value as u32) << byte_off;
        }
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.word(offset))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let idx = ((offset & !3) / 4) as usize;
        if let Some(w) = self.from_cpu.get_mut(idx) {
            let was = *w;
            *w = value;
            if std::env::var("LABWIRED_IPI_DEBUG").is_ok() && was == 0 && value != 0 {
                eprintln!(
                    "[ipi] FROM_CPU_{idx} doorbell rung (→ assert source {})",
                    self.source_base + idx as u32
                );
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> PeripheralTickResult {
        // Level sources: re-assert FROM_CPU_n's source every tick while its
        // doorbell register is non-zero. The intmatrix routes each to the
        // core that bound it; the receiving ISR clears the register.
        let mut irqs = Vec::new();
        for (n, &v) in self.from_cpu.iter().enumerate() {
            if v != 0 {
                irqs.push(self.source_base + n as u32);
            }
        }
        PeripheralTickResult {
            explicit_irqs: if irqs.is_empty() { None } else { Some(irqs) },
            ..PeripheralTickResult::default()
        }
    }

    /// Walk-free: once the bus attaches a cycle clock under `event-scheduler`,
    /// level IRQs export via [`Self::matrix_irq_sources_into`] and the per-cycle
    /// walk is unnecessary (work settles on MMIO writes / `tick_with_bus`).
    fn uses_scheduler(&self) -> bool {
        cfg!(feature = "event-scheduler") && self.clock.is_some()
    }

    fn needs_legacy_walk(&self) -> bool {
        !self.uses_scheduler()
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        for (n, &v) in self.from_cpu.iter().enumerate() {
            if v != 0 {
                out.push(self.source_base + n as u32);
            }
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_asserts_nothing() {
        let mut ipi = Esp32s3CrossCoreIpi::new();
        assert!(ipi.tick().explicit_irqs.is_none());
    }

    #[test]
    fn from_cpu0_asserts_source_79_until_cleared() {
        let mut ipi = Esp32s3CrossCoreIpi::new();
        // Trigger core-0 doorbell (offset 0x00 within the block).
        ipi.write_u32(0x00, 1).unwrap();
        assert_eq!(ipi.read_u32(0x00).unwrap(), 1, "latch round-trips");
        // Level source re-asserts every tick.
        assert_eq!(ipi.tick().explicit_irqs, Some(vec![79]));
        assert_eq!(ipi.tick().explicit_irqs, Some(vec![79]));
        // ISR clears the doorbell → source deasserts next tick.
        ipi.write_u32(0x00, 0).unwrap();
        assert!(ipi.tick().explicit_irqs.is_none());
    }

    #[test]
    fn from_cpu1_asserts_source_80() {
        let mut ipi = Esp32s3CrossCoreIpi::new();
        // FROM_CPU_1 is the second word (offset 0x04).
        ipi.write_u32(0x04, 1).unwrap();
        assert_eq!(ipi.tick().explicit_irqs, Some(vec![80]));
    }

    #[test]
    fn byte_writes_compose_a_word() {
        let mut ipi = Esp32s3CrossCoreIpi::new();
        ipi.write(0x00, 0x01).unwrap();
        assert_eq!(ipi.tick().explicit_irqs, Some(vec![79]));
    }
}

#[cfg(test)]
mod integration {
    use crate::bus::SystemBus;
    use crate::system::xtensa::{configure_xtensa_esp32s3, Esp32s3Opts};
    use crate::Bus;

    #[test]
    fn from_cpu_tick_sets_pending_when_mapped() {
        let mut bus = SystemBus::new();
        let _ = configure_xtensa_esp32s3(&mut bus, &Esp32s3Opts::default());
        assert!(
            bus.irq_fabric.esp32s3.routing,
            "S3 irq routing should be on"
        );
        // Program intmatrix: source 79 -> cpu0 irq 1, source 80 -> cpu1 irq 1
        // CORE0 map @ 0x600C2000 + 4*src
        // CORE1 map @ 0x600C2000 + 0x800 + 4*src
        bus.write_u32(0x600C_2000 + 79 * 4, 1).unwrap();
        bus.write_u32(0x600C_2000 + 0x800 + 80 * 4, 1).unwrap();
        // Ring doorbells
        bus.write_u32(0x600C_0030, 1).unwrap();
        bus.write_u32(0x600C_0034, 1).unwrap();
        // Tick peripherals
        let mut irqs = Vec::new();
        let mut costs = Vec::new();
        bus.tick_peripherals_fully_into(&mut irqs, &mut costs);
        let p0 = bus.pending_cpu_irqs(0);
        let p1 = bus.pending_cpu_irqs(1);
        eprintln!("pending after tick: p0={p0:#010x} p1={p1:#010x} raw_irqs={irqs:?}");
        assert_ne!(p0, 0, "core0 should see FROM_CPU_0 source 79");
        assert_ne!(p1, 0, "core1 should see FROM_CPU_1 source 80");
    }
}
