// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 FRC1 / FRC2 timers at `0x6000_0600` (`esp8266_peri.h` `T1*`/`T2*`).
//!
//! | off  | reg    | behaviour |
//! |------|--------|-----------|
//! | 0x00 | T1L    | FRC1 load (23-bit); a write reloads the counter |
//! | 0x04 | T1V    | FRC1 counter, counts DOWN; at 0 reloads (`TCAR`) or wraps to 0x7FFFFF |
//! | 0x08 | T1C    | control: `TCIT` b0 level/edge, `TCPD` b3:2 prescale 1/16/256, `TCAR` b6, `TCTE` b7, `TCIS` b8 status (RO) |
//! | 0x0C | T1I    | write clears the FRC1 interrupt status |
//! | 0x20 | T2L    | FRC2 load; a write sets the counter |
//! | 0x24 | T2V    | FRC2 counter, counts UP |
//! | 0x28 | T2C    | control, same bits |
//! | 0x2C | T2I    | write clears the FRC2 interrupt status |
//! | 0x30 | T2A    | FRC2 alarm: status set when the counter reaches it |
//!
//! Both count APB (80 MHz) cycles through the prescaler. FRC1 interrupts on
//! CPU line 9 and FRC2 on line 10; both are edge lines on the LX106 core.
//!
//! **Edge output.** In edge mode (`TCIT` = 0, the SDK and Arduino default) the
//! timer raises its line when the event happens and holds it until firmware
//! next writes that timer's registers (a new alarm, a reload, an INT clear),
//! gated by DPORT `TEIE`. The core latches the RISING edge into `INTERRUPT`
//! ([`crate::cpu::xtensa_lx7::XtensaCoreProfile::edge_irq_mask`]), so one event is one
//! interrupt however long the line stays up, and the next event is seen
//! because the re-arming write dropped the line first. In level mode the line
//! is the status bit itself.
//!
//! Time is lazy: the counters are derived from the machine cycle count, so
//! the model runs on the per-cycle walk (`tick_elapsed`) and on the event
//! scheduler (`sync_to` + deadline wakes) with the same arithmetic.

use super::sys::{EdgeIntEnable, TEIE_FRC1, TEIE_FRC2};
use super::{FRC1_INUM, FRC2_INUM};
use crate::cycle_clock::CycleClock;
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::sync::atomic::Ordering;

const T1L: u64 = 0x00;
const T1V: u64 = 0x04;
const T1C: u64 = 0x08;
const T1I: u64 = 0x0C;
const T2L: u64 = 0x20;
const T2V: u64 = 0x24;
const T2C: u64 = 0x28;
const T2I: u64 = 0x2C;
const T2A: u64 = 0x30;

const TCIT_LEVEL: u32 = 1 << 0;
const TCAR: u32 = 1 << 6;
const TCTE: u32 = 1 << 7;
const TCIS: u32 = 1 << 8;
const FRC1_MASK: u32 = 0x007F_FFFF;
const APB_HZ: u64 = 80_000_000;

/// One FRC channel's state at `anchor` (CPU cycles).
#[derive(Debug, Default, Clone, Copy)]
struct Frc {
    load: u32,
    count: u32,
    ctrl: u32,
    alarm: u32,
    /// APB cycles accumulated toward the next prescaled tick.
    rem: u64,
    status: bool,
    /// Edge output held high since the last event (see module doc).
    pulse: bool,
}

impl Frc {
    fn divider(&self) -> u64 {
        match (self.ctrl >> 2) & 3 {
            0 => 1,
            1 => 16,
            _ => 256,
        }
    }

    fn enabled(&self) -> bool {
        self.ctrl & TCTE != 0
    }

    fn level_mode(&self) -> bool {
        self.ctrl & TCIT_LEVEL != 0
    }

    /// Prescaled ticks in `apb` APB cycles, consuming the remainder.
    fn take_ticks(&mut self, apb: u64) -> u64 {
        if !self.enabled() {
            return 0;
        }
        let div = self.divider();
        let total = self.rem + apb;
        self.rem = total % div;
        total / div
    }

    /// FRC1: count down by `ticks`; return whether it reached zero.
    fn advance_down(&mut self, ticks: u64) -> bool {
        if ticks == 0 || !self.enabled() {
            return false;
        }
        let c = u64::from(self.count);
        if ticks < c {
            self.count = (c - ticks) as u32;
            return false;
        }
        let over = ticks - c;
        self.count = if self.ctrl & TCAR != 0 && self.load != 0 {
            let period = u64::from(self.load);
            (period - over % period) as u32
        } else {
            (FRC1_MASK as u64 - over % (FRC1_MASK as u64 + 1)) as u32
        };
        true
    }

    /// FRC2: count up by `ticks`; return whether the alarm value was reached.
    fn advance_up(&mut self, ticks: u64) -> bool {
        if ticks == 0 || !self.enabled() {
            return false;
        }
        let old = self.count;
        self.count = old.wrapping_add(ticks as u32);
        // Alarm in (old, old + ticks]; a window of 2^32 ticks always hits it.
        ticks > u64::from(u32::MAX)
            || u64::from(self.alarm.wrapping_sub(old).wrapping_sub(1)) < ticks
    }

    /// APB cycles until the next event, if the channel is counting.
    fn apb_until_event(&self, up: bool) -> Option<u64> {
        // A held output cannot create another edge until acknowledged.
        if !self.enabled() || self.pulse {
            return None;
        }
        let ticks = if up {
            match self.alarm.wrapping_sub(self.count) {
                0 => 1u64 << 32,
                t => u64::from(t),
            }
        } else {
            match self.count {
                0 => u64::from(self.load.max(1)),
                c => u64::from(c),
            }
        };
        Some((ticks * self.divider()).saturating_sub(self.rem).max(1))
    }
}

/// FRC1 + FRC2 timer block.
#[derive(Debug)]
pub struct Esp8266FrcTimer {
    frc1: Frc,
    frc2: Frc,
    /// CPU cycle the channel state above is valid at.
    anchor: u64,
    cpu_hz: u64,
    clock: Option<CycleClock>,
    teie: EdgeIntEnable,
    /// One exact alarm can remain queued across register writes.
    deadline: Option<u64>,
    dirty: bool,
    reported: (bool, bool),
}

impl Esp8266FrcTimer {
    pub fn new(teie: EdgeIntEnable) -> Self {
        Self {
            frc1: Frc::default(),
            frc2: Frc::default(),
            anchor: 0,
            cpu_hz: APB_HZ,
            clock: None,
            teie,
            deadline: None,
            dirty: false,
            reported: (false, false),
        }
    }

    fn apb_cycles(&self, cpu_cycles: u64) -> u64 {
        // The APB stays at 80 MHz when the CPU runs at 160 MHz.
        if self.cpu_hz == APB_HZ {
            return cpu_cycles;
        }
        let apb_at = |t: u64| u128::from(t) * u128::from(APB_HZ) / u128::from(self.cpu_hz);
        (apb_at(self.anchor.saturating_add(cpu_cycles)) - apb_at(self.anchor)) as u64
    }

    fn cpu_cycles(&self, apb: u64) -> u64 {
        let phase = u128::from(self.anchor) * u128::from(APB_HZ) % u128::from(self.cpu_hz);
        (u128::from(apb) * u128::from(self.cpu_hz) - phase).div_ceil(u128::from(APB_HZ)) as u64
    }

    /// Advance a channel pair by `apb` APB cycles, latching their events.
    fn advance_pair(frc1: &mut Frc, frc2: &mut Frc, apb: u64) {
        let t1 = frc1.take_ticks(apb);
        if frc1.advance_down(t1) {
            frc1.status = true;
            frc1.pulse = true;
        }
        let t2 = frc2.take_ticks(apb);
        if frc2.advance_up(t2) {
            frc2.status = true;
            frc2.pulse = true;
        }
    }

    /// Advance both channels by `cpu_cycles`.
    fn advance(&mut self, cpu_cycles: u64) {
        if cpu_cycles == 0 {
            return;
        }
        let apb = self.apb_cycles(cpu_cycles);
        self.anchor = self.anchor.wrapping_add(cpu_cycles);
        Self::advance_pair(&mut self.frc1, &mut self.frc2, apb);
    }

    /// Advance both channels to machine cycle `now` (never backwards).
    fn advance_to(&mut self, now: u64) {
        if now > self.anchor {
            self.advance(now - self.anchor);
        }
    }

    /// The machine clock, when time is lazy (event-scheduler builds). Without
    /// the scheduler the walk's `tick_elapsed` keeps the state current and the
    /// clock is not consulted, so the two paths never count a cycle twice.
    fn lazy_clock(&self) -> Option<&CycleClock> {
        self.clock.as_ref().filter(|c| c.scheduler_enabled())
    }

    /// Channel state at the published machine cycle, without mutating.
    fn now_view(&self) -> (Frc, Frc) {
        let (mut f1, mut f2) = (self.frc1, self.frc2);
        if let Some(clock) = self.lazy_clock() {
            let cycles = clock.now().saturating_sub(self.anchor);
            Self::advance_pair(&mut f1, &mut f2, self.apb_cycles(cycles));
        }
        (f1, f2)
    }

    fn line(frc: &Frc, teie: u32, teie_bit: u32) -> bool {
        if frc.level_mode() {
            frc.status
        } else {
            frc.pulse && teie & teie_bit != 0
        }
    }

    fn lines(&self) -> (bool, bool) {
        let teie = self.teie.load(Ordering::Relaxed);
        (
            Self::line(&self.frc1, teie, TEIE_FRC1),
            Self::line(&self.frc2, teie, TEIE_FRC2),
        )
    }

    fn sources(&self, out: &mut Vec<u32>) {
        let (l1, l2) = self.lines();
        if l1 {
            out.push(FRC1_INUM);
        }
        if l2 {
            out.push(FRC2_INUM);
        }
    }

    fn next_event_cycles(&self) -> Option<u64> {
        [
            self.frc1.apb_until_event(false),
            self.frc2.apb_until_event(true),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|apb| self.cpu_cycles(apb))
    }

    /// Keep a single long wake. If the SDK replaces it with an earlier alarm,
    /// reach that alarm via aligned checkpoints until the old wake drains.
    /// For each power of two only the next boundary can be pending. Token 0
    /// makes identical deadlines coalesce, including a next-cycle IRQ refresh.
    /// The heap therefore holds at most 1 long + 7 aligned wakes even when
    /// firmware alternates distant and imminent alarms on every write.
    fn next_wake(&mut self) -> Option<u64> {
        if self.deadline.is_some_and(|t| t <= self.anchor) {
            self.deadline = None;
        }
        let delay = self.next_event_cycles()?;
        if let Some(deadline) = self.deadline {
            if deadline - self.anchor <= delay {
                return None;
            }
            let quantum = 1u64 << delay.ilog2().min(6);
            return Some(quantum - self.anchor % quantum);
        }
        // Limit how long a superseded wraparound alarm can hold the slot.
        let delay = delay.min(65_536);
        self.deadline = Some(self.anchor.saturating_add(delay));
        Some(delay)
    }

    fn read_reg(&self, off: u64) -> u32 {
        let (f1, f2) = self.now_view();
        let ctrl = |f: &Frc| (f.ctrl & !TCIS) | if f.status { TCIS } else { 0 };
        match off {
            T1L => f1.load,
            T1V => f1.count,
            T1C => ctrl(&f1),
            T1I => u32::from(f1.status),
            T2L => f2.load,
            T2V => f2.count,
            T2C => ctrl(&f2),
            T2I => u32::from(f2.status),
            T2A => f2.alarm,
            _ => 0,
        }
    }

    fn write_reg(&mut self, off: u64, v: u32) {
        let frc = if off < T2L {
            &mut self.frc1
        } else {
            &mut self.frc2
        };
        // Any write to a channel ends its held edge output (module doc).
        frc.pulse = false;
        match off {
            T1L => {
                frc.load = v & FRC1_MASK;
                frc.count = frc.load;
            }
            T2L => {
                frc.load = v;
                frc.count = v;
            }
            T1C | T2C => {
                frc.ctrl = v & !TCIS;
                if !frc.enabled() {
                    frc.rem = 0;
                }
            }
            T1I | T2I => frc.status = false,
            T2A => frc.alarm = v,
            _ => {}
        }
        self.dirty = true;
    }
}

impl Peripheral for Esp8266FrcTimer {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }
    fn attach_cpu_hz(&mut self, hz: u64) {
        if hz > 0 {
            self.cpu_hz = hz;
        }
    }
    fn mmio_access_class(&self, offset: u64) -> crate::MmioAccessClass {
        match offset & !3 {
            T1V | T2V => crate::MmioAccessClass::FreerunningTimerPoll,
            _ => crate::MmioAccessClass::SideEffecting,
        }
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok((self.read_reg(offset & !3) >> ((offset & 3) * 8)) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word = offset & !3;
        let shift = (offset & 3) * 8;
        let old = self.read_reg(word);
        self.write_u32(word, (old & !(0xFF << shift)) | (u32::from(value) << shift))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        // Bring the channels to "now" before the write lands on them.
        if let Some(now) = self.lazy_clock().map(CycleClock::now) {
            self.advance_to(now);
        }
        self.write_reg(offset & !3, value);
        Ok(())
    }

    fn tick(&mut self) -> PeripheralTickResult {
        self.tick_elapsed(1)
    }

    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        match self.lazy_clock().map(CycleClock::now) {
            Some(now) => self.advance_to(now),
            None => self.advance(cycles),
        }
        let mut irqs = Vec::new();
        self.sources(&mut irqs);
        PeripheralTickResult {
            explicit_irqs: (!irqs.is_empty()).then_some(irqs),
            ..Default::default()
        }
    }

    fn uses_scheduler(&self) -> bool {
        true
    }

    fn sync_to(&mut self, now: u64) {
        self.advance_to(now);
    }

    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        self.sources(out);
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if !self.dirty && self.lines() == self.reported {
            return Vec::new();
        }
        // MMIO schedules relative to the next tick. Recompute the alarm
        // then, including both independent falling edges.
        self.dirty = false;
        vec![(0, 0)]
    }

    fn on_event(
        &mut self,
        _event_token: u32,
        sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        self.sync_to(sched.now());
        let mut irqs = Vec::new();
        self.sources(&mut irqs);
        self.reported = self.lines();
        crate::sched::EventResult {
            explicit_irqs: irqs,
            reschedule_delay: self.next_wake(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests;
