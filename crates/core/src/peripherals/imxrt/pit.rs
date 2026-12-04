// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! i.MX RT1060 Periodic Interrupt Timer (PIT `0x4008_4000`, IMXRT1060RM
//! §53): four 32-bit down-counters on one shared interrupt line (IRQ 122).
//!
//! `MCR.MDIS` (set at reset) stops every channel. A channel counts while
//! `TCTRL.TEN` is set: it loads `LDVAL`, decrements once per PIT clock, and
//! when it passes 0 it sets `TFLG.TIF` (write 1 to clear) and reloads, so one
//! period is `LDVAL`+1 clocks. Setting `TEN` from 0 restarts the channel from
//! `LDVAL`. Writing `LDVAL` while a channel runs takes effect at the end of the
//! current period. The interrupt line is the OR over channels of
//! `TIF & TCTRL.TIE`. `CVAL` reads the live count. Counting is a pure function
//! of simulated time, as in the GPT model, so reads are exact.
//!
//! The PIT clock is chip configuration (`perclk_hz`), since the simulator does
//! not derive the CCM clock tree. The default, 24 MHz, is the clock Teensyduino
//! selects (`CCM_CSCMR1` PERCLK from the 24 MHz oscillator, divider 1) and the
//! rate its `IntervalTimer` computes `LDVAL` from.
//!
//! NOT modelled: chained mode (`TCTRL.CHN`, a channel counting the previous
//! channel's expiries) and the 64-bit lifetime timer (`LTMR64H/L` read 0).
//! `MCR.FRZ` (stop in debug mode) has no effect: the simulator has no debug halt.

use super::{byte_of, Timebase};
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::any::Any;
use std::cell::Cell;

const MCR: u32 = 0x00;
const LTMR64H: u32 = 0xE0;
const LTMR64L: u32 = 0xE4;
const CH_BASE: u32 = 0x100;
const CH_STRIDE: u32 = 0x10;
const LDVAL: u32 = 0x0;
const CVAL: u32 = 0x4;
const TCTRL: u32 = 0x8;
const TFLG: u32 = 0xC;

const MCR_FRZ: u32 = 1 << 0;
const MCR_MDIS: u32 = 1 << 1;
const TCTRL_TEN: u32 = 1 << 0;
const TCTRL_TIE: u32 = 1 << 1;
const TCTRL_CHN: u32 = 1 << 2;
const TFLG_TIF: u32 = 1 << 0;

/// Default PIT clock (Hz): Teensyduino's 24 MHz oscillator-sourced PERCLK.
pub const DEFAULT_PIT_CLK_HZ: u64 = 24_000_000;

const CHANNELS: usize = 4;

#[derive(Debug, Clone, Default)]
struct Channel {
    ldval: u32,
    tctrl: u32,
    tif: Cell<bool>,
    /// Counter period (LDVAL + 1) of the running segment.
    period: u64,
    /// PIT clock count (since the module clock epoch) the segment started at.
    start: u64,
    /// LDVAL written while running: takes over at the next period boundary.
    pending: Option<u32>,
    /// Expiries already folded into `tif` (relative to `start`).
    seen: Cell<u64>,
}

impl Channel {
    fn running(&self) -> bool {
        self.tctrl & TCTRL_TEN != 0 && self.tctrl & TCTRL_CHN == 0
    }
}

#[derive(Debug)]
pub struct ImxrtPit {
    mcr: u32,
    ch: [Channel; CHANNELS],
    clk_hz: u64,
    time: Timebase,
}

impl Default for ImxrtPit {
    fn default() -> Self {
        Self::new(DEFAULT_PIT_CLK_HZ)
    }
}

impl ImxrtPit {
    pub fn new(clk_hz: u64) -> Self {
        Self {
            mcr: MCR_MDIS,
            ch: Default::default(),
            clk_hz: clk_hz.max(1),
            time: Timebase::default(),
        }
    }

    fn enabled(&self) -> bool {
        self.mcr & MCR_MDIS == 0
    }

    /// PIT clocks elapsed since cycle 0 of the simulation.
    fn clocks(&self) -> u64 {
        (self.time.now() as u128 * self.clk_hz as u128 / self.time.cpu_hz().max(1) as u128) as u64
    }

    /// First core cycle at which the PIT clock count reaches `count`.
    fn cycle_of(&self, count: u64) -> u64 {
        let cpu = self.time.cpu_hz().max(1) as u128;
        (count as u128 * cpu).div_ceil(self.clk_hz as u128) as u64
    }

    /// Expiries of channel `c` from its segment start up to PIT clock `now`.
    /// A pending LDVAL applies from the first period boundary on.
    fn expiries(c: &Channel, now: u64) -> u64 {
        let dt = now.saturating_sub(c.start);
        match c.pending {
            Some(next) if dt >= c.period => 1 + (dt - c.period) / (next as u64 + 1),
            _ => dt / c.period.max(1),
        }
    }

    /// Fold expiries up to now into TIF.
    fn eval(&self) {
        if !self.enabled() {
            return;
        }
        let now = self.clocks();
        for c in &self.ch {
            if !c.running() || c.period == 0 {
                continue;
            }
            let n = Self::expiries(c, now);
            if n > c.seen.get() {
                c.tif.set(true);
                c.seen.set(n);
            }
        }
    }

    /// Start a new segment at the first boundary once a pending LDVAL has
    /// taken over. Call after `eval`, so the old segment's expiry is counted.
    fn settle(&mut self, now: u64) {
        for c in &mut self.ch {
            if let Some(next) = c.pending {
                if c.running() && now.saturating_sub(c.start) >= c.period {
                    c.start += c.period;
                    c.period = next as u64 + 1;
                    c.pending = None;
                    c.seen.set(c.seen.get().saturating_sub(1));
                }
            }
        }
    }

    fn cval(&self, i: usize) -> u32 {
        let c = &self.ch[i];
        if !self.enabled() || !c.running() || c.period == 0 {
            return c.ldval;
        }
        let now = self.clocks();
        let dt = now.saturating_sub(c.start);
        let (into, period) = match c.pending {
            Some(next) if dt >= c.period => ((dt - c.period) % (next as u64 + 1), next as u64 + 1),
            _ => (dt % c.period, c.period),
        };
        (period - 1 - into) as u32
    }

    fn restart(&mut self, i: usize) {
        let now = self.clocks();
        let c = &mut self.ch[i];
        c.start = now;
        c.period = c.ldval as u64 + 1;
        c.pending = None;
        c.seen.set(0);
    }

    pub fn read_reg(&self, off: u32) -> u32 {
        self.eval();
        match off {
            MCR => self.mcr,
            LTMR64H | LTMR64L => 0,
            o if (CH_BASE..CH_BASE + CH_STRIDE * CHANNELS as u32).contains(&o) => {
                let i = ((o - CH_BASE) / CH_STRIDE) as usize;
                let c = &self.ch[i];
                match (o - CH_BASE) % CH_STRIDE {
                    LDVAL => c.ldval,
                    CVAL => self.cval(i),
                    TCTRL => c.tctrl,
                    TFLG => c.tif.get() as u32,
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, off: u32, value: u32, mask: u32) {
        self.eval();
        let now = self.clocks();
        match off {
            MCR => {
                let was = self.enabled();
                self.mcr = ((self.mcr & !mask) | (value & mask)) & (MCR_FRZ | MCR_MDIS);
                if !was && self.enabled() {
                    // The timers resume from their load values (RM: MDIS
                    // disables the module clock; channels restart on enable).
                    for i in 0..CHANNELS {
                        if self.ch[i].running() {
                            self.restart(i);
                        }
                    }
                }
            }
            o if (CH_BASE..CH_BASE + CH_STRIDE * CHANNELS as u32).contains(&o) => {
                let i = ((o - CH_BASE) / CH_STRIDE) as usize;
                self.settle(now);
                let enabled = self.enabled();
                match (o - CH_BASE) % CH_STRIDE {
                    LDVAL => {
                        let c = &mut self.ch[i];
                        c.ldval = (c.ldval & !mask) | (value & mask);
                        if c.running() && enabled {
                            c.pending = Some(c.ldval);
                        }
                    }
                    TCTRL => {
                        let old = self.ch[i].tctrl;
                        let new =
                            ((old & !mask) | (value & mask)) & (TCTRL_TEN | TCTRL_TIE | TCTRL_CHN);
                        self.ch[i].tctrl = new;
                        if old & TCTRL_TEN == 0 && new & TCTRL_TEN != 0 {
                            self.restart(i);
                        }
                    }
                    TFLG if value & mask & TFLG_TIF != 0 => self.ch[i].tif.set(false),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn irq(&self) -> bool {
        self.eval();
        self.ch
            .iter()
            .any(|c| c.tif.get() && c.tctrl & TCTRL_TIE != 0)
    }

    /// Core cycle of the next expiry of a channel whose interrupt is enabled.
    fn next_event_cycle(&self) -> Option<u64> {
        if !self.enabled() {
            return None;
        }
        let now = self.clocks();
        self.ch
            .iter()
            .filter(|c| c.running() && c.tctrl & TCTRL_TIE != 0 && c.period > 0)
            .map(|c| {
                let dt = now.saturating_sub(c.start);
                let at = match c.pending {
                    Some(next) if dt >= c.period => {
                        let p = next as u64 + 1;
                        c.start + c.period + ((dt - c.period) / p + 1) * p
                    }
                    Some(_) => c.start + c.period,
                    None => c.start + (dt / c.period + 1) * c.period,
                };
                self.cycle_of(at)
            })
            .min()
    }

    fn refresh_irq(&self) {
        self.time.set_level(self.irq());
    }
}

impl Peripheral for ImxrtPit {
    /// Walked only while a channel with its interrupt enabled is counting or
    /// the line is asserted (so its deassert is reconciled); MMIO re-arms it.
    fn legacy_tick_active(&self) -> bool {
        (self.enabled()
            && self
                .ch
                .iter()
                .any(|c| c.running() && c.tctrl & TCTRL_TIE != 0))
            || self.time.level()
    }
    fn legacy_tick_dynamic(&self) -> bool {
        true
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        let v = byte_of(self.read_reg(offset as u32 & !3), offset);
        self.refresh_irq();
        Ok(v)
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let shift = (offset & 3) * 8;
        self.write_reg(offset as u32 & !3, (value as u32) << shift, 0xFF << shift);
        self.refresh_irq();
        Ok(())
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let v = self.read_reg(offset as u32);
        self.refresh_irq();
        Ok(v)
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_reg(offset as u32, value, u32::MAX);
        self.refresh_irq();
        Ok(())
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        self.time.advance(cycles);
        self.eval();
        let now = self.clocks();
        self.settle(now);
        self.refresh_irq();
        super::wake_hint(self.time.now(), self.next_event_cycle())
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.time.level())
    }
    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.time.attach_clock(clock);
    }
    fn attach_cpu_hz(&mut self, hz: u64) {
        self.time.attach_cpu_hz(hz);
    }
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CycleClock;

    const CH0: u32 = CH_BASE;
    const CH1: u32 = CH_BASE + CH_STRIDE;

    /// PIT at 24 MHz on a 600 MHz core: 25 core cycles per PIT clock.
    fn pit() -> (ImxrtPit, CycleClock) {
        let mut p = ImxrtPit::default();
        let c = CycleClock::default();
        p.attach_cycle_clock(c.clone());
        p.attach_cpu_hz(600_000_000);
        (p, c)
    }

    #[test]
    fn module_is_disabled_at_reset() {
        let (mut p, c) = pit();
        assert_eq!(p.read_reg(MCR), MCR_MDIS);
        p.write_reg(CH0 + LDVAL, 23, u32::MAX);
        p.write_reg(CH0 + TCTRL, TCTRL_TEN | TCTRL_TIE, u32::MAX);
        c.publish(1_000_000);
        assert_eq!(p.read_reg(CH0 + TFLG), 0, "MDIS stops the channels");
        assert!(!p.irq());
    }

    #[test]
    fn intervaltimer_1khz_period_and_flag() {
        // Teensyduino IntervalTimer.begin(f, 1000): LDVAL = 24 * 1000 - 1.
        let (mut p, c) = pit();
        p.write_reg(MCR, MCR_FRZ, u32::MAX);
        p.write_reg(CH0 + LDVAL, 23_999, u32::MAX);
        p.write_reg(CH0 + TCTRL, TCTRL_TEN | TCTRL_TIE, u32::MAX);
        // 1 ms = 600_000 core cycles = 24_000 PIT clocks.
        c.publish(599_975); // 23_999 clocks: not yet expired
        assert_eq!(p.read_reg(CH0 + TFLG), 0);
        assert_eq!(p.read_reg(CH0 + CVAL), 0);
        c.publish(600_000);
        assert_eq!(p.read_reg(CH0 + TFLG), 1);
        assert!(p.irq());
        assert_eq!(p.read_reg(CH0 + CVAL), 23_999, "reloaded");
        p.write_reg(CH0 + TFLG, TFLG_TIF, u32::MAX);
        assert!(!p.irq());
        c.publish(1_199_975);
        assert_eq!(p.read_reg(CH0 + TFLG), 0);
        c.publish(1_200_000);
        assert_eq!(p.read_reg(CH0 + TFLG), 1, "second period");
    }

    #[test]
    fn wake_hint_points_at_next_expiry() {
        let (mut p, _c) = pit();
        p.write_reg(MCR, 0, u32::MAX);
        p.write_reg(CH0 + LDVAL, 23_999, u32::MAX);
        p.write_reg(CH0 + TCTRL, TCTRL_TEN | TCTRL_TIE, u32::MAX);
        assert_eq!(p.next_event_cycle(), Some(600_000));
    }

    #[test]
    fn tie_gates_the_line_not_the_flag() {
        let (mut p, c) = pit();
        p.write_reg(MCR, 0, u32::MAX);
        p.write_reg(CH1 + LDVAL, 99, u32::MAX);
        p.write_reg(CH1 + TCTRL, TCTRL_TEN, u32::MAX);
        c.publish(100 * 25);
        assert_eq!(p.read_reg(CH1 + TFLG), 1);
        assert!(!p.irq(), "TIE = 0");
        p.write_reg(CH1 + TCTRL, TCTRL_TEN | TCTRL_TIE, u32::MAX);
        assert!(p.irq());
    }

    #[test]
    fn ldval_write_while_running_waits_for_the_period_end() {
        let (mut p, c) = pit();
        p.write_reg(MCR, 0, u32::MAX);
        p.write_reg(CH0 + LDVAL, 999, u32::MAX); // 1000 clocks
        p.write_reg(CH0 + TCTRL, TCTRL_TEN | TCTRL_TIE, u32::MAX);
        c.publish(500 * 25);
        p.write_reg(CH0 + LDVAL, 99, u32::MAX); // 100 clocks from the next period
        c.publish(999 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 0, "old period still running");
        c.publish(1000 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 1, "old period ended");
        p.write_reg(CH0 + TFLG, TFLG_TIF, u32::MAX);
        c.publish(1099 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 0);
        c.publish(1100 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 1, "new 100-clock period");
    }

    #[test]
    fn re_enable_restarts_from_ldval() {
        let (mut p, c) = pit();
        p.write_reg(MCR, 0, u32::MAX);
        p.write_reg(CH0 + LDVAL, 999, u32::MAX);
        p.write_reg(CH0 + TCTRL, TCTRL_TEN, u32::MAX);
        c.publish(700 * 25);
        p.write_reg(CH0 + TCTRL, 0, u32::MAX);
        p.write_reg(CH0 + TCTRL, TCTRL_TEN, u32::MAX);
        c.publish(1600 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 0, "restarted at 700");
        c.publish(1700 * 25);
        assert_eq!(p.read_reg(CH0 + TFLG), 1);
    }
}
