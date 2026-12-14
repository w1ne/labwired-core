// SPDX-License-Identifier: MIT
//! Timer0 and Timer2 share WGM, compare and flag semantics on the 644P
//! (DS40002071A §§12, 14) and 168 (DS40002074A §§15, 18). The prescalers,
//! registers, interrupt requests and pad drivers stay with their owners.

use super::{dual_dist, dual_from_phase, dual_phase, Avr, AvrModel};

/// A view of the current counting cycle. Delays are in prescaled clocks.
/// Both timers use TOV, OCFA, OCFB at bits 0, 1, 2 respectively.
pub(super) struct Cycle {
    phase: u64,
    period: u64,
    dual: bool,
    missed_top: bool,
    delays: [u64; 3],
}

impl Cycle {
    fn new(mode: u8, count: u8, down: bool, a: u8, b: u8, blocked: bool) -> Self {
        let top = if matches!(mode, 2 | 5 | 7) { a } else { 255 };
        // Lowering TOP below TCNT, or blocking the comparison that would
        // clear CTC, leaves one partial cycle counting through MAX.
        let missed_top = count > top || (mode == 2 && blocked && count == top);
        let top = if missed_top { 255 } else { u64::from(top) };
        let dual = matches!(mode, 1 | 5) && top != 0 && !missed_top;
        let period = if dual { 2 * top } else { top + 1 };
        let phase = if dual {
            dual_phase(u64::from(count), down, top)
        } else {
            u64::from(count)
        };
        // OCF is set as the counter *leaves* OCR, on either slope. If
        // TCNT was just written, skip equality at the starting phase.
        let compare = |ocr: u8| {
            let target = u64::from(ocr);
            if target > top {
                u64::MAX
            } else if count == ocr && !blocked {
                1
            } else if dual {
                dual_dist(phase, top, target).unwrap() + 1
            } else if target > phase {
                target - phase + 1
            } else {
                period - phase + target + 1
            }
        };
        let overflow = if mode == 2 && top < 255 {
            u64::MAX
        } else {
            period - phase
        };
        Self {
            phase,
            period,
            dual,
            missed_top,
            delays: [overflow, compare(a), compare(b)],
        }
    }

    /// Stop at a missed TOP's wrap to recompute the new counting period.
    pub(super) fn wake_cycles(&self, mask: u8, div: u64, acc: u32) -> Option<u64> {
        let mut ticks = self
            .delays
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, &delay)| delay)
            .min()?;
        if self.missed_top {
            ticks = ticks.min(self.period - self.phase);
        }
        (ticks != u64::MAX).then(|| ticks * div - u64::from(acc).min(div - 1))
    }

    fn advance(&self, ticks: &mut u64, flags: &mut u8) -> (u8, bool) {
        let n = if self.missed_top {
            (*ticks).min(self.period - self.phase)
        } else {
            *ticks
        };
        *ticks -= n;
        for (i, &delay) in self.delays.iter().enumerate() {
            if n >= delay {
                *flags |= 1 << i;
            }
        }
        let phase = (self.phase + n) % self.period;
        if self.dual {
            let (count, down) = dual_from_phase(phase, self.period / 2);
            (count as u8, down)
        } else {
            (phase as u8, false)
        }
    }
}

impl AvrModel {
    pub(super) fn uses_shared_timer8(self) -> bool {
        matches!(self, Self::Atmega644p | Self::Atmega168)
    }
}

pub(super) fn wgm(a: u8, b: u8) -> u8 {
    (a & 3) | ((b & 8) >> 1)
}

impl Avr {
    pub(super) fn timer0_cycle(&self) -> Cycle {
        // Preserve the fixed, single-slope Timer0 of earlier models.
        let mode = if self.model.uses_shared_timer8() {
            wgm(self.tccr0a, self.tccr0b)
        } else {
            0
        };
        Cycle::new(
            mode,
            self.tcnt0,
            self.t0_down,
            self.ocr0a,
            self.ocr0b,
            self.t0_match_blocked,
        )
    }

    pub(super) fn timer2_cycle(&self) -> Cycle {
        Cycle::new(
            wgm(self.tccr2a, self.tccr2b),
            self.tcnt2,
            self.t2_down,
            self.ocr2a,
            self.ocr2b,
            self.t2_match_blocked,
        )
    }

    pub(super) fn timer0_advance(&mut self, mut ticks: u64) {
        while ticks != 0 {
            (self.tcnt0, self.t0_down) = self.timer0_cycle().advance(&mut ticks, &mut self.tifr0);
            self.t0_match_blocked = false;
        }
        self.sync_timer0_irq();
    }

    pub(super) fn timer2_advance(&mut self, mut ticks: u64) {
        while ticks != 0 {
            (self.tcnt2, self.t2_down) = self.timer2_cycle().advance(&mut ticks, &mut self.tifr2);
            self.t2_match_blocked = false;
        }
        self.sync_timer2_irq();
    }
}
