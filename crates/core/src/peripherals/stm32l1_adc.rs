// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! STM32L1 12-bit ADC (RM0038 §12; offsets from ST CMSIS `stm32l151xd.h`).
//!
//! Not an `AdcRegisterLayout` variant: the L1 keeps the F2/F4 SR/CR1/CR2 bits
//! but moves every register after `SMPR2`: `SMPR3` @ 0x14 (IN0..9) to
//! `SMPR0` @ 0x5C (IN30/31), `SQR5` @ 0x40 (SQ1..6) to `SQR1` @ 0x30 (`L`,
//! SQ25..28), `DR` @ 0x58, the `SR.ADONS` ready flag, and the common
//! `CSR`/`CCR` at base + 0x300/0x304.
//!
//! Modelled: `CR2.ADON` sets `SR.ADONS` at once (no t_STAB delay; `RCNR`
//! reads 0) and clearing it aborts a conversion. `SWSTART` with `EXTEN` = 0
//! self-clears, sets `STRT` and converts SQ1, or SQ1..SQ(L+1) with
//! `CR1.SCAN`; `CONT` restarts the group, `DISCEN` converts `DISCNUM`+1
//! ranks per trigger. A conversion takes `SMP` + 12/11/9/7 ADC clocks for
//! `RES` 12/10/8/6 bits, on HSI16 / `CCR.ADCPRE`, counted in CPU cycles at
//! `cpu_hz`. `EOC` sets per conversion (`EOCS` = 1) or per group, and a
//! `DR` read clears it; a result on an unread `DR` with `DMA` or `EOCS` set
//! raises `OVR` (§12.3.13) and overwrites `DR`. `RES`/`ALIGN` shape `DR`;
//! the watchdog (`AWDEN`, `AWDSGL`, `AWDCH`, `HTR`, `LTR`) sets `AWD`.
//! `CR2.DMA` raises `<id>_rx` per result. The IRQ line is `EOC & EOCIE |
//! AWD & AWDIE | OVR & OVRIE`. `CSR` mirrors `SR[6:0]`.
//!
//! Inputs: pad channels take a board-driven voltage; an undriven channel
//! converts 0. With `CCR.TSVREFE`, IN17 is V_REFINT (DS8669: typ 1.224 V).
//! Bank B (`CR2.CFG`) inputs have no pads in any map, so they convert 0.
//!
//! Not modelled: the injected group (`JSWSTART` does nothing), hardware
//! triggers (`SWSTART` with `EXTEN` ≠ 0 waits forever), the temperature
//! sensor (IN16 converts 0), `DELS`, `PDD`/`PDI`, and the DMA stop after an
//! overrun. As in `stm32f0_adc.rs`, a conversion started while the wake of
//! an aborted one is still queued completes at the later of the two dues.

use crate::cycle_clock::CycleClock;
use crate::{Peripheral, PeripheralTickResult, SimResult};
use std::any::Any;
use std::cell::Cell;

const SR: u64 = 0x00;
const CR1: u64 = 0x04;
const CR2: u64 = 0x08;
const SMPR1: u64 = 0x0C;
const SMPR2: u64 = 0x10;
const SMPR3: u64 = 0x14;
const HTR: u64 = 0x28;
const LTR: u64 = 0x2C;
const SQR1: u64 = 0x30;
const SQR2: u64 = 0x34;
const SQR5: u64 = 0x40;
const JSQR: u64 = 0x44;
const DR: u64 = 0x58;
const SMPR0: u64 = 0x5C;
const CSR: u64 = 0x300;
const CCR: u64 = 0x304;

const SR_AWD: u32 = 1 << 0;
const SR_EOC: u32 = 1 << 1;
const SR_STRT: u32 = 1 << 4;
const SR_OVR: u32 = 1 << 5;
const SR_ADONS: u32 = 1 << 6;
/// The `rc_w0` flags AWD, EOC, JEOC, JSTRT, STRT, OVR.
const SR_W0_MASK: u32 = 0x3F;

const CR1_EOCIE: u32 = 1 << 5;
const CR1_AWDIE: u32 = 1 << 6;
const CR1_SCAN: u32 = 1 << 8;
const CR1_AWDSGL: u32 = 1 << 9;
const CR1_DISCEN: u32 = 1 << 11;
const CR1_AWDEN: u32 = 1 << 23;
const CR1_OVRIE: u32 = 1 << 26;
const CR1_MASK: u32 = 0x07C3_FFFF;

const CR2_ADON: u32 = 1 << 0;
const CR2_CONT: u32 = 1 << 1;
const CR2_CFG: u32 = 1 << 2;
const CR2_DMA: u32 = 1 << 8;
const CR2_EOCS: u32 = 1 << 10;
const CR2_ALIGN: u32 = 1 << 11;
const CR2_EXTEN: u32 = 0b11 << 28;
const CR2_SWSTART: u32 = 1 << 30;
const CR2_JSWSTART: u32 = 1 << 22;
const CR2_MASK: u32 = 0x3F3F_0F77;

const CCR_TSVREFE: u32 = 1 << 23;
const CCR_MASK: u32 = CCR_TSVREFE | (0b11 << 16);

const CHANNELS: usize = 32;
const VREFINT_CHANNEL: u8 = 17;
const HSI_HZ: u64 = 16_000_000;
const DEFAULT_VREF_MV: f64 = 3300.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
struct Conversion {
    channel: u8,
    /// Legacy walk: cycles left, counted down by `tick_elapsed`.
    remaining: u64,
    /// Scheduler mode: the cycle the conversion completes on.
    due: u64,
}

#[derive(Debug, serde::Serialize)]
pub struct Stm32L1Adc {
    sr: Cell<u32>,
    /// `CR1` @ 0x04 .. `SMPR0` @ 0x5C, indexed by offset / 4 (`SR` is
    /// `sr`; the injected data registers stay 0).
    regs: [u32; 24],
    ccr: u32,
    /// The conversion in progress.
    active: Option<Conversion>,
    /// Rank (0-based) the next conversion of the group takes.
    next_rank: usize,
    /// Ranks left in the current discontinuous subgroup.
    burst_left: usize,
    #[serde(skip)]
    dr_unread: Cell<bool>,
    #[serde(skip)]
    inputs_mv: [Option<u16>; CHANNELS],
    #[serde(skip)]
    reference_mv: f64,
    #[serde(skip)]
    cpu_hz: u64,
    #[serde(skip)]
    clock: Option<CycleClock>,
    #[serde(skip)]
    chain_live: bool,
}

impl Stm32L1Adc {
    pub fn new(cpu_hz: u64) -> Self {
        Self {
            sr: Cell::new(0),
            regs: std::array::from_fn(|i| if i as u64 * 4 == HTR { 0xFFF } else { 0 }),
            ccr: 0,
            active: None,
            next_rank: 0,
            burst_left: 0,
            dr_unread: Cell::new(false),
            inputs_mv: [None; CHANNELS],
            reference_mv: DEFAULT_VREF_MV,
            cpu_hz: cpu_hz.max(1),
            clock: None,
            chain_live: false,
        }
    }

    crate::cycle_clock::scheduler_mode!();

    fn now(&self) -> u64 {
        self.clock.as_ref().map_or(0, CycleClock::now)
    }

    fn reg(&self, offset: u64) -> u32 {
        self.regs[(offset / 4) as usize]
    }

    fn resolution_bits(&self) -> u32 {
        [12, 10, 8, 6][((self.reg(CR1) >> 24) & 0b11) as usize]
    }

    /// Ranks in the regular group: SQ1 alone without `SCAN`, else `L` + 1.
    fn group_len(&self) -> usize {
        if self.reg(CR1) & CR1_SCAN == 0 {
            1
        } else {
            // L is 0..27 (SQ1..SQ28); larger codes do not reach LTR.
            (((self.reg(SQR1) >> 20) & 0x1F) as usize + 1).min(28)
        }
    }

    /// Channel of 0-based `rank`: SQ1..6 in SQR5, SQ7..12 in SQR4, ...,
    /// SQ25..28 in SQR1, five bits each.
    fn rank_channel(&self, rank: usize) -> u8 {
        let sqr = SQR5 - 4 * (rank / 6) as u64;
        ((self.reg(sqr) >> ((rank % 6) * 5)) & 0x1F) as u8
    }

    /// Conversion time in CPU cycles: `SMP` sampling plus the resolution's
    /// conversion clocks (RM0038 §12.6), on HSI16 / `ADCPRE`.
    fn conversion_cycles(&self, channel: u8) -> u64 {
        const SMP_CLOCKS: [u64; 8] = [4, 9, 16, 24, 48, 96, 192, 384];
        let smpr = [SMPR3, SMPR2, SMPR1, SMPR0][channel as usize / 10];
        let smp = ((self.reg(smpr) >> ((channel as usize % 10) * 3)) & 0b111) as usize;
        let conversion = [12, 11, 9, 7][((self.reg(CR1) >> 24) & 0b11) as usize];
        let prescaler = [1, 2, 4, 4][((self.ccr >> 16) & 0b11) as usize];
        ((SMP_CLOCKS[smp] + conversion) * prescaler * self.cpu_hz).div_ceil(HSI_HZ)
    }

    fn channel_mv(&self, channel: u8) -> f64 {
        match self.inputs_mv[channel as usize] {
            Some(mv) if self.reg(CR2) & CR2_CFG == 0 => f64::from(mv),
            _ if channel == VREFINT_CHANNEL && self.ccr & CCR_TSVREFE != 0 => 1224.0,
            _ => 0.0,
        }
    }

    fn convert(&self, channel: u8) -> u32 {
        let count12 = (self.channel_mv(channel) * 4095.0 / self.reference_mv)
            .floor()
            .clamp(0.0, 4095.0) as u32;
        count12 >> (12 - self.resolution_bits())
    }

    fn aligned(&self, code: u32) -> u32 {
        if self.reg(CR2) & CR2_ALIGN == 0 {
            return code;
        }
        match self.resolution_bits() {
            // 6-bit left alignment is on the byte (RM0038 §12.5).
            6 => code << 2,
            bits => code << (16 - bits),
        }
    }

    fn awd_watches(&self, channel: u8) -> bool {
        self.reg(CR1) & CR1_AWDEN != 0
            && (self.reg(CR1) & CR1_AWDSGL == 0 || (self.reg(CR1) & 0x1F) as u8 == channel)
    }

    fn begin(&mut self, rank: usize) {
        let channel = self.rank_channel(rank);
        let remaining = self.conversion_cycles(channel);
        self.next_rank = rank + 1;
        self.sr.set(self.sr.get() | SR_STRT);
        self.active = Some(Conversion {
            channel,
            remaining,
            due: self.now() + remaining,
        });
    }

    fn trigger(&mut self) {
        if self.next_rank >= self.group_len() {
            self.next_rank = 0;
        }
        self.burst_left = if self.reg(CR1) & CR1_DISCEN != 0 {
            ((self.reg(CR1) >> 13) & 0b111) as usize + 1
        } else {
            usize::MAX
        };
        self.begin(self.next_rank);
    }

    /// Finish the active conversion. Returns whether to raise a DMA request.
    fn complete(&mut self, channel: u8) -> bool {
        let code = self.convert(channel);
        let mut sr = self.sr.get();
        if self.dr_unread.get() && self.reg(CR2) & (CR2_DMA | CR2_EOCS) != 0 {
            sr |= SR_OVR;
        }
        self.regs[(DR / 4) as usize] = self.aligned(code);
        self.dr_unread.set(true);
        if self.awd_watches(channel) {
            let code12 = code << (12 - self.resolution_bits());
            if code12 > self.reg(HTR) || code12 < self.reg(LTR) {
                sr |= SR_AWD;
            }
        }
        let end_of_group = self.next_rank >= self.group_len();
        self.burst_left = self.burst_left.saturating_sub(1);
        if self.reg(CR2) & CR2_EOCS != 0 || end_of_group {
            sr |= SR_EOC;
        }
        self.sr.set(sr);
        self.active = None;
        if self.burst_left > 0 && !end_of_group {
            self.begin(self.next_rank);
        } else if end_of_group {
            self.next_rank = 0;
            if self.reg(CR2) & CR2_CONT != 0 && self.reg(CR1) & CR1_DISCEN == 0 {
                self.begin(0);
            }
        }
        self.reg(CR2) & CR2_DMA != 0
    }

    fn write_cr2(&mut self, value: u32) {
        let was_on = self.reg(CR2) & CR2_ADON != 0;
        self.regs[(CR2 / 4) as usize] = value & CR2_MASK & !(CR2_SWSTART | CR2_JSWSTART);
        if value & CR2_ADON == 0 {
            self.active = None;
            self.next_rank = 0;
            self.sr.set(self.sr.get() & !SR_ADONS);
            return;
        }
        if !was_on {
            self.sr.set(self.sr.get() | SR_ADONS);
        }
        if value & CR2_SWSTART != 0 && value & CR2_EXTEN == 0 && self.active.is_none() {
            self.trigger();
        }
    }

    fn irq_level(&self) -> bool {
        let sr = self.sr.get();
        (sr & SR_EOC != 0 && self.reg(CR1) & CR1_EOCIE != 0)
            || (sr & SR_AWD != 0 && self.reg(CR1) & CR1_AWDIE != 0)
            || (sr & SR_OVR != 0 && self.reg(CR1) & CR1_OVRIE != 0)
    }

    fn read_reg(&self, offset: u64) -> u32 {
        match offset {
            SR => self.sr.get(),
            CR1..=SMPR0 => self.reg(offset),
            CSR => self.sr.get() & 0x7F,
            CCR => self.ccr,
            _ => {
                crate::census_reg!("adc:Stm32L1Adc", offset, "read");
                0
            }
        }
    }

    fn write_reg(&mut self, offset: u64, value: u32) {
        let mask = match offset {
            SR => return self.sr.set(self.sr.get() & (value | !SR_W0_MASK)),
            CR2 => return self.write_cr2(value),
            CCR => return self.ccr = value & CCR_MASK,
            CR1 => CR1_MASK,
            SMPR1..=SMPR3 | SQR2..=SQR5 => 0x3FFF_FFFF,
            // JOFR1..4, HTR, LTR.
            0x18..=LTR => 0xFFF,
            SQR1 => 0x01FF_FFFF,
            JSQR => 0x003F_FFFF,
            SMPR0 => 0x3F,
            // JDR1..4, DR and CSR are read-only.
            0x48..=DR | CSR => return,
            _ => return crate::census_reg!("adc:Stm32L1Adc", offset, "write"),
        };
        self.regs[(offset / 4) as usize] = value & mask;
    }

    fn read_dr(&self) {
        self.sr.set(self.sr.get() & !SR_EOC);
        self.dr_unread.set(false);
    }
}

impl Peripheral for Stm32L1Adc {
    fn read(&self, offset: u64) -> SimResult<u8> {
        let reg_offset = offset & !3;
        if reg_offset == DR {
            self.read_dr();
        }
        Ok(((self.read_reg(reg_offset) >> ((offset % 4) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let reg_offset = offset & !3;
        let shift = (offset % 4) * 8;
        let merged = match reg_offset {
            // rc_w0: bytes this write does not touch must not clear flags.
            SR => (u32::from(value) << shift) | !(0xFF << shift),
            // SWSTART/JSWSTART read back 0; a byte write must not replay them.
            _ => (self.read_reg(reg_offset) & !(0xFF << shift)) | (u32::from(value) << shift),
        };
        self.write_reg(reg_offset, merged);
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let reg_offset = offset & !3;
        if reg_offset == DR {
            self.read_dr();
        }
        Ok(self.read_reg(reg_offset))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_reg(offset & !3, value);
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        Some(((self.read_reg(offset & !3) >> ((offset % 4) * 8)) & 0xFF) as u8)
    }

    fn tick(&mut self) -> PeripheralTickResult {
        self.tick_elapsed(1)
    }

    fn uses_scheduler(&self) -> bool {
        self.scheduler_mode()
    }

    fn needs_legacy_walk(&self) -> bool {
        !self.scheduler_mode()
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        match self.active {
            Some(conv) if self.scheduler_mode() && !self.chain_live => {
                self.chain_live = true;
                vec![(conv.due.saturating_sub(self.now()).saturating_sub(1), 0)]
            }
            _ => Vec::new(),
        }
    }

    fn on_event(
        &mut self,
        _event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        let mut result = crate::sched::EventResult::default();
        if !self.scheduler_mode() {
            return result;
        }
        let now = self.now();
        let Some(conv) = self.active else {
            self.chain_live = false;
            return result;
        };
        if now < conv.due {
            result.reschedule_delay = Some(conv.due - now);
            return result;
        }
        if self.complete(conv.channel) {
            result.dma_signals = vec![crate::DMA_SIGNAL_RX];
        }
        result.raise_own_irq = self.irq_level();
        result.reschedule_delay = self.active.map(|next| next.due.saturating_sub(now).max(1));
        self.chain_live = result.reschedule_delay.is_some();
        result
    }

    /// At most one result per call: a late tick must not overrun results
    /// the firmware (or the DMA) would have read in between.
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        let mut result = PeripheralTickResult::default();
        if self.scheduler_mode() {
            return result;
        }
        let Some(mut conv) = self.active else {
            return result;
        };
        if conv.remaining > cycles {
            conv.remaining -= cycles;
            self.active = Some(conv);
            return result;
        }
        if self.complete(conv.channel) {
            result.dma_signals = Some(vec![crate::DMA_SIGNAL_RX]);
        }
        result
    }

    fn irq_line_level(&self) -> Option<bool> {
        Some(self.irq_level())
    }

    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        let slot = self.inputs_mv.get_mut(channel as usize);
        slot.map(|slot| *slot = Some(millivolts)).is_some()
    }

    fn clear_adc_channel_input(&mut self, channel: u8) -> bool {
        let slot = self.inputs_mv.get_mut(channel as usize);
        slot.map(|slot| *slot = None).is_some()
    }

    fn adc_channel_count(&self) -> Option<u8> {
        Some(CHANNELS as u8)
    }

    fn supports_adc_reference_voltage(&self) -> bool {
        true
    }

    fn set_adc_reference_voltage_v(&mut self, volts: f64) -> bool {
        if !volts.is_finite() || volts <= 0.0 {
            return false;
        }
        self.reference_mv = volts * 1000.0;
        true
    }

    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "stm32l1_adc_tests.rs"]
mod tests;
