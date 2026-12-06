// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! SAM4S 12-bit ADC (SAM4S datasheet "Analog-to-Digital Converter (ADC)",
//! 0x40038000, peripheral id 29), software-triggered single-ended slice.
//!
//! CR.START converts every channel enabled in CHSR, lowest number first.
//! Each result lands in CDRn and LCDR (with the channel number in LCDR.CHNB
//! when EMR.TAG is set) and raises ISR.EOCn and ISR.DRDY; reading CDRn clears
//! EOCn, reading LCDR clears DRDY. A result that replaces an unread one sets
//! OVER.OVREn and ISR.GOVRE (both cleared by their read). The interrupt line
//! is `ISR & IMR` (IER/IDR/IMR). The code is floor(V * 4096 / ADVREF),
//! clamped to 4095; ADVREF is the board's `vref_mv` (default 3300).
//!
//! Timing: one channel takes 20 ADCCLK periods, where
//! ADCCLK = MCK / (2 * (PRESCAL + 1)) and MCK is the CPU clock. Startup,
//! tracking and transfer times are not added, and the figure is not checked
//! against silicon. PMC_PCSR0 bit 29 gates the converter: with the
//! peripheral clock off a started sequence does not advance (register stores
//! are still accepted, which silicon would drop).
//!
//! CR.AUTOCAL sets ISR.EOCAL at once (cleared by the ISR read); no
//! calibration is modelled. AD15 is the temperature sensor and is not an
//! input: enabling it is refused.
//!
//! Not modelled, refused on write: hardware triggers (MR.TRGEN), free-run
//! mode, MR bit 4, user sequences (MR.USEQ, SEQR1/2), the comparison window
//! (EMR, CWR), gains above 1 (CGR), offset and differential mode (COR),
//! write protection and the PDC. Byte stores are refused. Input voltages are
//! set by the host; no settling, noise or source impedance is modelled.

use crate::{Bus, Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::Cell;

/// NVIC line and PMC peripheral id of the ADC.
pub const SAM4S_ADC_IRQ: u32 = 29;
const PMC_PCSR0: u64 = 0x400e_0418;

/// AD0..AD14 are pads; AD15 is the temperature sensor.
const INPUTS: usize = 15;
const CONVERSION_ADCCLK: u64 = 20;

const CR_SWRST: u32 = 1;
const CR_START: u32 = 1 << 1;
const CR_AUTOCAL: u32 = 1 << 3;

const MR_TRGEN: u32 = 1;
const MR_BIT4: u32 = 1 << 4;
const MR_FREERUN: u32 = 1 << 7;
const MR_USEQ: u32 = 1 << 31;

const ISR_EOCAL: u32 = 1 << 23;
const ISR_DRDY: u32 = 1 << 24;
const ISR_GOVRE: u32 = 1 << 25;
/// EOC0..15, EOCAL, DRDY, GOVRE, COMPE, ENDRX, RXBUFF.
const INT_MASK: u32 = 0x1f80_ffff;

const EMR_TAG: u32 = 1 << 24;
/// ACR.TSON and ACR.IBCTL.
const ACR_MASK: u32 = 0x310;

#[derive(Debug)]
pub struct Sam4sAdc {
    vref_mv: u32,
    mr: u32,
    chsr: u16,
    emr: u32,
    cgr: u32,
    acr: u32,
    wpmr: u32,
    imr: u32,
    isr: Cell<u32>,
    over: Cell<u16>,
    lcdr: u32,
    cdr: [u16; INPUTS],
    inputs_mv: [u16; INPUTS],
    /// Channels of the running sequence that still have to convert.
    pending: u16,
    /// CPU cycles until the lowest pending channel completes.
    remaining: u64,
    /// PMC_PCSR0 bit 29, re-read from the bus while a sequence runs.
    clocked: bool,
    /// Set by START until the next bus tick has re-read the gate.
    gate_dirty: bool,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl Sam4sAdc {
    pub fn new(vref_mv: u32) -> Self {
        Self {
            vref_mv: vref_mv.max(1),
            mr: 0,
            chsr: 0,
            emr: 0,
            cgr: 0,
            acr: 0x100,
            wpmr: 0,
            imr: 0,
            isr: Cell::new(0),
            over: Cell::new(0),
            lcdr: 0,
            cdr: [0; INPUTS],
            inputs_mv: [0; INPUTS],
            pending: 0,
            remaining: 0,
            clocked: false,
            gate_dirty: false,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "sam4s ADC slice: {what}"
        )))
    }
    /// Register reset. The pad voltages, ADVREF and the PMC gate are not ADC
    /// register state and survive.
    fn reset(&mut self) {
        let mut fresh = Self::new(self.vref_mv);
        fresh.inputs_mv = self.inputs_mv;
        fresh.clocked = self.clocked;
        fresh.refusal = self.refusal.take();
        *self = fresh;
    }
    fn cycles_per_channel(&self) -> u64 {
        let prescal = u64::from((self.mr >> 8) & 0xff);
        CONVERSION_ADCCLK * 2 * (prescal + 1)
    }
    fn code(&self, channel: usize) -> u16 {
        let mv = u32::from(self.inputs_mv[channel]).min(self.vref_mv);
        (mv * 4096 / self.vref_mv).min(4095) as u16
    }
    fn complete(&mut self, channel: usize) {
        let bit = 1u32 << channel;
        let mut isr = self.isr.get();
        if isr & bit != 0 {
            self.over.set(self.over.get() | bit as u16);
        }
        if isr & ISR_DRDY != 0 {
            isr |= ISR_GOVRE;
        }
        let code = self.code(channel);
        self.cdr[channel] = code;
        let tag = if self.emr & EMR_TAG != 0 {
            (channel as u32) << 12
        } else {
            0
        };
        self.lcdr = tag | u32::from(code);
        self.isr.set(isr | bit | ISR_DRDY);
    }
    fn line(&self) -> bool {
        self.isr.get() & self.imr != 0
    }
    fn read_reg(&self, offset: u64, clear: bool) -> u32 {
        match offset {
            0x04 => self.mr,
            0x18 => u32::from(self.chsr),
            0x20 => {
                if clear {
                    self.isr.set(self.isr.get() & !ISR_DRDY);
                }
                self.lcdr
            }
            0x2c => self.imr,
            0x30 => {
                let isr = self.isr.get();
                if clear {
                    self.isr.set(isr & !(ISR_GOVRE | ISR_EOCAL));
                }
                isr
            }
            0x3c => {
                let over = self.over.get();
                if clear {
                    self.over.set(0);
                }
                u32::from(over)
            }
            0x40 => self.emr,
            0x48 => self.cgr,
            0x50..=0x88 => {
                let channel = ((offset - 0x50) / 4) as usize;
                if clear {
                    self.isr.set(self.isr.get() & !(1 << channel));
                }
                u32::from(self.cdr[channel])
            }
            0x94 => self.acr,
            0xe4 => self.wpmr,
            // CR, CHER, CHDR, IER and IDR are write-only; SEQR1/2, CWR, COR,
            // CDR15, WPSR and the PDC hold nothing in this slice.
            _ => 0,
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            0x00 => {
                if value & CR_SWRST != 0 {
                    self.reset();
                    return Ok(());
                }
                if value & CR_AUTOCAL != 0 {
                    self.isr.set(self.isr.get() | ISR_EOCAL);
                }
                if value & CR_START != 0 && self.pending == 0 && self.chsr != 0 {
                    self.pending = self.chsr;
                    self.remaining = self.cycles_per_channel();
                    self.gate_dirty = true;
                }
            }
            0x04 => {
                if value & MR_TRGEN != 0 {
                    return Self::refuse("hardware triggers (MR.TRGEN)");
                }
                if value & MR_BIT4 != 0 {
                    return Self::refuse("MR bit 4");
                }
                if value & MR_FREERUN != 0 {
                    return Self::refuse("free-run mode (MR.FREERUN)");
                }
                if value & MR_USEQ != 0 {
                    return Self::refuse("user sequences (MR.USEQ)");
                }
                self.mr = value;
            }
            0x08 | 0x0c if value != 0 => return Self::refuse("user sequences (SEQR)"),
            0x08 | 0x0c => {}
            0x10 => {
                if value & (1 << INPUTS) != 0 {
                    return Self::refuse("the temperature sensor channel (AD15)");
                }
                self.chsr |= value as u16;
            }
            0x14 => self.chsr &= !(value as u16),
            0x24 => self.imr |= value & INT_MASK,
            0x28 => self.imr &= !value,
            0x40 => {
                if value & !EMR_TAG != 0 {
                    return Self::refuse("the comparison window (EMR)");
                }
                self.emr = value;
            }
            0x44 if value != 0 => return Self::refuse("the comparison window (CWR)"),
            0x44 => {}
            0x48 => {
                // Field values 0 and 1 are both single-ended gain 1.
                if value & 0xaaaa_aaaa != 0 {
                    return Self::refuse("gains above 1 (CGR)");
                }
                self.cgr = value;
            }
            0x4c if value != 0 => return Self::refuse("offset and differential mode (COR)"),
            0x4c => {}
            0x94 => self.acr = value & ACR_MASK,
            0xe4 => {
                if value & 1 != 0 {
                    return Self::refuse("write protection (WPMR.WPEN)");
                }
                self.wpmr = value;
            }
            0x100..=0x124 => return Self::refuse("the PDC"),
            // Stores to the read-only registers are dropped.
            0x18 | 0x20 | 0x2c | 0x30 | 0x3c | 0x50..=0x8c | 0xe8 => {}
            _ => return Self::refuse("store outside the ADC slice"),
        }
        Ok(())
    }
    fn checked(&mut self, result: SimResult<()>) -> SimResult<()> {
        if let Err(e) = &result {
            self.refusal.get_or_insert_with(|| e.to_string());
        }
        result
    }
}

impl Peripheral for Sam4sAdc {
    fn on_system_reset(&mut self) {
        self.reset();
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        let aligned = offset & !3;
        // Only the low byte of a clear-on-read register clears it.
        let clear = offset == aligned;
        Ok((self.read_reg(aligned, clear) >> (8 * (offset - aligned))) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3, true))
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        let r = Self::refuse("byte stores (ADC registers are word-wide)");
        self.checked(r)
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let r = self.write_reg(offset, value);
        self.checked(r)
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        let aligned = offset & !3;
        Some((self.read_reg(aligned, false) >> (8 * (offset - aligned))) as u8)
    }
    fn reads_can_deassert_irq(&self) -> bool {
        self.imr != 0
    }
    fn needs_bus_tick(&self) -> bool {
        // PMC_PCDR0 can gate the converter off at any time and nothing
        // notifies this block, so the gate is re-read on every bus tick
        // while a sequence runs.
        self.pending != 0
    }
    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        let pcsr0 = bus.read_u32(PMC_PCSR0).unwrap_or(0);
        self.clocked = pcsr0 & (1 << SAM4S_ADC_IRQ) != 0;
        self.gate_dirty = false;
    }
    fn legacy_tick_dynamic(&self) -> bool {
        true
    }
    fn legacy_tick_active(&self) -> bool {
        self.pending != 0 || self.line()
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, mut cycles: u64) -> PeripheralTickResult {
        if self.clocked && !self.gate_dirty {
            while self.pending != 0 && cycles >= self.remaining {
                cycles -= self.remaining;
                let channel = self.pending.trailing_zeros() as usize;
                self.pending &= self.pending - 1;
                self.complete(channel);
                self.remaining = self.cycles_per_channel();
            }
            if self.pending != 0 {
                self.remaining -= cycles;
            }
        }
        PeripheralTickResult::with_irq(self.line())
    }
    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        match self.inputs_mv.get_mut(usize::from(channel)) {
            Some(input) => {
                *input = millivolts;
                true
            }
            None => false,
        }
    }
    fn adc_channel_count(&self) -> Option<u8> {
        Some(INPUTS as u8)
    }
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"peripheral": "sam4s_adc", "mr": self.mr, "chsr": self.chsr,
            "emr": self.emr, "imr": self.imr, "isr": self.isr.get(),
            "over": self.over.get(), "lcdr": self.lcdr, "cdr": self.cdr,
            "pending": self.pending, "clocked": self.clocked,
            "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CR: u64 = 0x00;
    const MR: u64 = 0x04;
    const CHER: u64 = 0x10;
    const LCDR: u64 = 0x20;
    const IER: u64 = 0x24;
    const ISR: u64 = 0x30;
    const OVER: u64 = 0x3c;
    const EMR: u64 = 0x40;
    const CDR0: u64 = 0x50;

    /// A clocked converter on 3.3 V with AD2 = 1.65 V and AD5 = 3.3 V.
    fn adc() -> Sam4sAdc {
        let mut adc = Sam4sAdc::new(3300);
        adc.clocked = true;
        assert!(adc.set_adc_channel_input(2, 1650));
        assert!(adc.set_adc_channel_input(5, 3300));
        adc
    }

    fn start(adc: &mut Sam4sAdc) {
        adc.write_u32(CR, CR_START).unwrap();
        // The bus tick that re-reads PMC_PCSR0.
        adc.gate_dirty = false;
    }

    #[test]
    fn sequence_converts_enabled_channels_lowest_first() {
        let mut adc = adc();
        adc.write_u32(EMR, EMR_TAG).unwrap();
        adc.write_u32(CHER, (1 << 2) | (1 << 5)).unwrap();
        start(&mut adc);
        // PRESCAL 0: 40 CPU cycles per channel.
        adc.tick_elapsed(39);
        assert_eq!(adc.read_u32(ISR).unwrap(), 0, "one cycle early");
        adc.tick_elapsed(1);
        assert_eq!(adc.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY);
        assert_eq!(adc.read_u32(LCDR).unwrap(), (2 << 12) | 2048);
        assert_eq!(adc.read_u32(ISR).unwrap(), 1 << 2, "LCDR read clears DRDY");
        adc.tick_elapsed(40);
        assert_eq!(adc.read_u32(LCDR).unwrap(), (5 << 12) | 4095);
        assert_eq!(adc.read_u32(CDR0 + 4 * 2).unwrap(), 2048);
        assert_eq!(adc.read_u32(CDR0 + 4 * 5).unwrap(), 4095);
        assert_eq!(adc.read_u32(ISR).unwrap(), 0, "CDR reads clear EOC");
        assert!(!adc.needs_bus_tick(), "the sequence is over");
    }

    #[test]
    fn prescaler_stretches_the_conversion() {
        let mut adc = adc();
        adc.write_u32(MR, 3 << 8).unwrap();
        adc.write_u32(CHER, 1 << 2).unwrap();
        start(&mut adc);
        adc.tick_elapsed(159);
        assert_eq!(adc.read_u32(ISR).unwrap(), 0);
        adc.tick_elapsed(1);
        assert_eq!(adc.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY);
    }

    #[test]
    fn pmc_gate_holds_the_sequence() {
        let mut adc = adc();
        adc.clocked = false;
        adc.write_u32(CHER, 1 << 2).unwrap();
        start(&mut adc);
        adc.tick_elapsed(10_000);
        assert_eq!(adc.read_u32(ISR).unwrap(), 0);
        adc.clocked = true;
        adc.tick_elapsed(40);
        assert_eq!(adc.read_u32(CDR0 + 4 * 2).unwrap(), 2048);
    }

    #[test]
    fn unread_results_report_overrun() {
        let mut adc = adc();
        adc.write_u32(CHER, 1 << 2).unwrap();
        start(&mut adc);
        adc.tick_elapsed(40);
        start(&mut adc);
        adc.tick_elapsed(40);
        assert_eq!(adc.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY | ISR_GOVRE);
        assert_eq!(adc.read_u32(ISR).unwrap() & ISR_GOVRE, 0, "cleared on read");
        assert_eq!(adc.read_u32(OVER).unwrap(), 1 << 2);
        assert_eq!(adc.read_u32(OVER).unwrap(), 0, "cleared on read");
    }

    #[test]
    fn interrupt_line_is_isr_and_imr() {
        let mut adc = adc();
        adc.write_u32(CHER, 1 << 2).unwrap();
        adc.write_u32(IER, ISR_DRDY).unwrap();
        start(&mut adc);
        assert!(adc.tick_elapsed(40).irq);
        assert_eq!(adc.irq_line_level(), Some(true));
        adc.read_u32(LCDR).unwrap();
        assert_eq!(adc.irq_line_level(), Some(false), "EOC2 is not enabled");
    }

    #[test]
    fn unmodelled_modes_are_refused_and_swrst_keeps_the_inputs() {
        let mut adc = adc();
        for (offset, value) in [
            (MR, MR_TRGEN),
            (MR, MR_BIT4),
            (MR, MR_FREERUN),
            (MR, MR_USEQ),
            (CHER, 1 << 15),
            (EMR, 1),
            (0x48, 2),
            (0x4c, 1),
            (0xe4, 0x4144_4301),
            (0x100, 0x2000_0000),
        ] {
            assert!(adc.write_u32(offset, value).is_err(), "{offset:#x}");
        }
        assert!(adc.write(MR, 0).is_err(), "byte store");
        assert!(!adc.set_adc_channel_input(15, 1000), "AD15 is not a pad");
        assert_eq!(adc.adc_channel_count(), Some(15));

        adc.write_u32(MR, 3 << 8).unwrap();
        adc.write_u32(CHER, 1 << 2).unwrap();
        adc.write_u32(CR, CR_SWRST).unwrap();
        assert_eq!(adc.read_u32(MR).unwrap(), 0);
        assert_eq!(adc.read_u32(0x18).unwrap(), 0);
        adc.write_u32(CHER, 1 << 2).unwrap();
        start(&mut adc);
        adc.tick_elapsed(40);
        assert_eq!(adc.read_u32(LCDR).unwrap(), 2048, "untagged, input kept");
    }
}
