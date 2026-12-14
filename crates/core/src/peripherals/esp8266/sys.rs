// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 system registers outside the `0x6000_0000` block.
//!
//! * [`Esp8266Dport`] at `0x3FF0_0000`: `TEIE` (offset `0x04`, edge-interrupt
//!   enable — bit 1 FRC1, bit 2 FRC2) gates the FRC timers' edge interrupts,
//!   and the eFuse words at `0x50..0x5C` give `system_get_chip_id()` its
//!   value. Everything else is register storage.
//! * [`Esp8266Wdev`] at `0x3FF2_0000`: the Wi-Fi MAC block. The SDK's
//!   `system_get_time()` (and so Arduino `micros()` / `millis()`) reads the
//!   free-running 1 MHz TSF counter at `0x3FF2_0C00`, and `RANDOM_REG32`
//!   (`0x3FF2_0E44`) is the hardware RNG. The rest of the MAC is not modelled
//!   and reads as stored values.

use crate::cycle_clock::CycleClock;
use crate::{Peripheral, SimResult};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// `TEIE` bits shared between DPORT (which owns the register) and the FRC
/// timer model (which gates its edge interrupt on them).
pub type EdgeIntEnable = Arc<AtomicU32>;

/// `TEIE1`: FRC1 edge interrupt enable.
pub const TEIE_FRC1: u32 = 1 << 1;
/// FRC2 edge interrupt enable (set by the SDK's `ets_timer_init`).
pub const TEIE_FRC2: u32 = 1 << 2;

const OFF_TEIE: u64 = 0x04;
/// eFuse words `0x3FF0_0050..0x3FF0_005C`. Fixed, plausible values; the
/// chip ID Arduino prints is `(efuse0 >> 24) | ((efuse1 & 0xFF_FFFF) << 8)`.
const EFUSE: [(u64, u32); 4] = [
    (0x50, 0x6A00_0000),
    (0x54, 0x0000_ABCD),
    (0x58, 0x0200_0000),
    (0x5C, 0x0000_0000),
];

/// DPORT register bank.
#[derive(Debug)]
pub struct Esp8266Dport {
    regs: [u32; 64],
    teie: EdgeIntEnable,
}

impl Esp8266Dport {
    pub fn new(teie: EdgeIntEnable) -> Self {
        let mut regs = [0u32; 64];
        for (off, v) in EFUSE {
            regs[off as usize / 4] = v;
        }
        Self { regs, teie }
    }

    fn reg(&self, off: u64) -> u32 {
        if off == OFF_TEIE {
            return self.teie.load(Ordering::Relaxed);
        }
        self.regs[(off as usize / 4) & 63]
    }

    fn set_reg(&mut self, off: u64, v: u32) {
        if off == OFF_TEIE {
            self.teie.store(v, Ordering::Relaxed);
        } else if !EFUSE.iter().any(|(o, _)| *o == off) {
            self.regs[(off as usize / 4) & 63] = v;
        }
    }
}

impl Peripheral for Esp8266Dport {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok((self.reg(offset & !3) >> ((offset & 3) * 8)) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.reg(offset & !3))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word = offset & !3;
        let shift = (offset & 3) * 8;
        let merged = (self.reg(word) & !(0xFF << shift)) | (u32::from(value) << shift);
        self.set_reg(word, merged);
        Ok(())
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.set_reg(offset & !3, value);
        Ok(())
    }
}

/// Offset of the TSF microsecond counter inside the WDEV window.
pub const WDEV_TSF: u64 = 0xC00;
/// Offset of `RANDOM_REG32` inside the WDEV window.
pub const WDEV_RNG: u64 = 0xE44;
/// WDEV window size mapped by the model.
pub const WDEV_SIZE: u64 = 0x1000;

/// Wi-Fi MAC window: TSF time base and RNG, storage elsewhere.
#[derive(Debug)]
pub struct Esp8266Wdev {
    clock: CycleClock,
    epoch: u64,
    cpu_hz: u64,
    regs: std::collections::BTreeMap<u64, u32>,
    rng: std::cell::Cell<u32>,
}

impl Esp8266Wdev {
    pub fn new() -> Self {
        Self {
            clock: CycleClock::default(),
            epoch: 0,
            cpu_hz: 80_000_000,
            regs: Default::default(),
            rng: std::cell::Cell::new(0x2545_F491),
        }
    }

    /// Microseconds since power-on, from the machine cycle count.
    fn tsf_us(&self) -> u32 {
        let mhz = (self.cpu_hz / 1_000_000).max(1);
        (self.clock.now().saturating_sub(self.epoch) / mhz) as u32
    }

    fn reg(&self, off: u64) -> u32 {
        match off {
            WDEV_TSF => self.tsf_us(),
            WDEV_RNG => {
                // xorshift32; the SDK only needs unpredictable-looking words.
                let mut x = self.rng.get();
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                self.rng.set(x);
                x
            }
            _ => self.regs.get(&off).copied().unwrap_or(0),
        }
    }
}

impl Default for Esp8266Wdev {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripheral for Esp8266Wdev {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = clock;
    }
    fn attach_cpu_hz(&mut self, hz: u64) {
        if hz > 0 {
            self.cpu_hz = hz;
        }
    }
    /// The TSF counter is a free-running time base: a `micros()` busy-wait
    /// polls it and nothing else, so the idle skip may coalesce that loop.
    fn mmio_access_class(&self, offset: u64) -> crate::MmioAccessClass {
        if offset & !3 == WDEV_TSF {
            crate::MmioAccessClass::FreerunningTimerPoll
        } else {
            crate::MmioAccessClass::SideEffecting
        }
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        if offset & !3 == WDEV_RNG {
            return Some(0);
        }
        self.read(offset).ok()
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok((self.reg(offset & !3) >> ((offset & 3) * 8)) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.reg(offset & !3))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word = offset & !3;
        let shift = (offset & 3) * 8;
        let old = self.regs.get(&word).copied().unwrap_or(0);
        self.regs
            .insert(word, (old & !(0xFF << shift)) | (u32::from(value) << shift));
        Ok(())
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if offset == WDEV_TSF && value == 0 {
            self.epoch = self.clock.now();
        } else {
            self.regs.insert(offset & !3, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teie_is_shared_and_efuse_is_read_only() {
        let teie = EdgeIntEnable::default();
        let mut d = Esp8266Dport::new(teie.clone());
        d.write_u32(OFF_TEIE, TEIE_FRC2).unwrap();
        assert_eq!(teie.load(Ordering::Relaxed), TEIE_FRC2);
        d.write_u32(0x50, 0).unwrap();
        assert_eq!(d.read_u32(0x50).unwrap(), 0x6A00_0000);
    }

    #[test]
    fn tsf_counts_microseconds_of_machine_time() {
        let mut w = Esp8266Wdev::new();
        let clock = CycleClock::default();
        w.attach_cycle_clock(clock.clone());
        w.attach_cpu_hz(80_000_000);
        clock.publish(80_000 * 3);
        assert_eq!(w.read_u32(WDEV_TSF).unwrap(), 3_000);
        assert_ne!(w.read_u32(WDEV_RNG).unwrap(), w.read_u32(WDEV_RNG).unwrap());
    }
}
