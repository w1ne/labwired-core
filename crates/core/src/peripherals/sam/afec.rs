// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! SAM E70/S70/V70/V71 Analog Front-End Controller (DS60001527J chapter 51,
//! "AFEC"), software-triggered single-ended 12-bit slice.
//!
//! CR.START converts every channel enabled in CHSR, lowest number first.
//! Each result lands in the channel's data register and LCDR (with the
//! channel number in LCDR.CHNB, bits 27:24, when EMR.TAG is set) and raises
//! ISR.EOCn and ISR.DRDY. CDR reads the channel CSELR.CSEL selects and clears
//! its EOC; reading LCDR clears DRDY. A result that replaces an unread one
//! sets OVER.OVREn; one that lands while DRDY is up sets ISR.GOVRE (both are
//! cleared by their register read, 51.6.4). The interrupt line is
//! `ISR & IMR`.
//!
//! Transfer function (51.7.4.2, Table 51-11, gain 1, DAC offset AOFF = 512):
//! code = round(4096 * VIN / VREFP) - 1, clamped to 0..=4095. VREFP is the
//! board's `vref_mv` (default 3300). The "- 1" follows the table's unsigned
//! column (0 V -> 0, VREFP / 2 -> 2047, VREFP -> 4095) and the differential
//! formula's "+ 2047" (51.7.4.1); the table's signed column implies 2048 at
//! mid scale instead, so the code is uncertain by 1 LSB. A START that would convert a channel
//! whose COCR.AOFF is not 512 is refused: other offsets shift VDAC, and the
//! data sheet gives no consistent LSB scale for them. ACR.PGA0EN and
//! ACR.PGA1EN must be set first (51.6.1), else START is refused.
//!
//! Timing: tAFE_conv = 23 AFE clocks per channel (51.6.1), with
//! fAFE = MCK / (PRESCAL + 1), where MCK is the CPU clock divided by
//! PMC_MCKR.MDIV (1, 2, 4 or 3). With PRESCAL = 0 no conversion is
//! performed (51.8.2). Startup, tracking and transfer times are not added.
//! The PMC_PCSR0/1 bit of the peripheral id gates the converter: with the
//! clock off a started sequence does not advance. PMC_MCKR and PMC_PCSRx are
//! re-read from the bus while a sequence runs.
//!
//! The temperature sensor is input 11 (51.6.13). On AFEC0 of the E70 it is
//! not a pad (`pads: 11`) and enabling it is refused; on AFEC1 input 11 is
//! the AFE1_AD11 pad (`pads: 12`).
//!
//! Not modelled, refused on write: hardware triggers (MR.TRGEN), free-run
//! mode, user sequences (MR.USEQ, SEQ1R/2R), the comparison window (EMR
//! CMP*, CWR), averaging (EMR.RES), signed results (EMR.SIGNMODE 1 and 3),
//! gains above 1 (CGR), differential inputs (DIFFR), the temperature sensor
//! (TEMPMR, TEMPCWR), dual sample-and-hold (SHMR), automatic error correction
//! (CECR) and write protection. Byte stores are refused. Input voltages are
//! set by the host; no settling, noise or source impedance is modelled.

use crate::{Bus, Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::Cell;

/// Inputs 0..=11; input 11 is the temperature sensor on AFEC0.
const CHANNELS: usize = 12;
const CONVERSION_AFE_CLOCKS: u64 = 23;
/// COCR.AOFF mid scale: VDAC = VREFP / 2.
const AOFF_MID: u16 = 512;

/// PMC register offsets from the PMC base.
const PMC_PCSR0: u64 = 0x18;
const PMC_MCKR: u64 = 0x30;
const PMC_PCSR1: u64 = 0x108;

const CR_SWRST: u32 = 1;
const CR_START: u32 = 1 << 1;

const MR_TRGEN: u32 = 1;
const MR_FREERUN: u32 = 1 << 7;
const MR_USEQ: u32 = 1 << 31;
/// Reset value: TRANSFER = 3.
const MR_RESET: u32 = 0x3000_0000;

const EMR_TAG: u32 = 1 << 24;
const EMR_STM: u32 = 1 << 25;
/// SIGNMODE = 2 (ALL_UNSIGNED); 0 (SE_UNSG_DF_SIGN) is unsigned too.
const EMR_SIGNMODE_ALL_UNSIGNED: u32 = 2 << 28;

const ISR_DRDY: u32 = 1 << 24;
const ISR_GOVRE: u32 = 1 << 25;
/// EOC0..11, DRDY, GOVRE, COMPE, TEMPCHG.
const INT_MASK: u32 = 0x4700_0fff;

const ACR_PGA0EN: u32 = 1 << 2;
const ACR_PGA1EN: u32 = 1 << 3;
/// PGA0EN, PGA1EN and IBCTL.
const ACR_MASK: u32 = 0x30c;
const ACR_RESET: u32 = 0x100;

#[derive(Debug)]
pub struct SamAfec {
    /// PMC peripheral id; also the NVIC line.
    pid: u32,
    /// Inputs that are pads; input `pads` (if < 12) is the sensor.
    pads: usize,
    vref_mv: u32,
    mr: u32,
    emr: u32,
    chsr: u16,
    imr: u32,
    isr: Cell<u32>,
    over: Cell<u16>,
    lcdr: u32,
    cselr: u32,
    cgr: u32,
    acr: u32,
    cosr: u32,
    cvr: u32,
    wpmr: u32,
    cdr: [u16; CHANNELS],
    aoff: [u16; CHANNELS],
    inputs_mv: [u16; CHANNELS],
    /// Channels of the running sequence that still have to convert.
    pending: u16,
    /// CPU cycles until the lowest pending channel completes.
    remaining: u64,
    /// The PMC_PCSR gate bit, re-read from the bus while a sequence runs.
    clocked: bool,
    /// Set by START until the next bus tick has re-read the gate.
    gate_dirty: bool,
    /// PMC base (the chip YAML's `pmc` window).
    pmc_base: u64,
    /// CPU cycles per MCK cycle, from PMC_MCKR.MDIV.
    mck_div: u64,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl SamAfec {
    pub fn new(pid: u32, pads: usize, vref_mv: u32, pmc_base: u64) -> Self {
        Self {
            pid,
            pads: pads.min(CHANNELS),
            vref_mv: vref_mv.max(1),
            mr: MR_RESET,
            emr: 0,
            chsr: 0,
            imr: 0,
            isr: Cell::new(0),
            over: Cell::new(0),
            lcdr: 0,
            cselr: 0,
            cgr: 0,
            acr: ACR_RESET,
            cosr: 0,
            cvr: 0,
            wpmr: 0,
            cdr: [0; CHANNELS],
            aoff: [0; CHANNELS],
            inputs_mv: [0; CHANNELS],
            pending: 0,
            remaining: 0,
            clocked: false,
            gate_dirty: false,
            pmc_base,
            mck_div: 1,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "SAM AFEC slice: {what}"
        )))
    }
    /// Register reset. The pad voltages, VREFP and the PMC gate are not
    /// AFEC register state and survive.
    fn reset(&mut self) {
        let mut fresh = Self::new(self.pid, self.pads, self.vref_mv, self.pmc_base);
        fresh.inputs_mv = self.inputs_mv;
        fresh.clocked = self.clocked;
        fresh.mck_div = self.mck_div;
        fresh.refusal = self.refusal.take();
        *self = fresh;
    }
    fn cycles_per_channel(&self) -> u64 {
        let prescal = u64::from((self.mr >> 8) & 0xff);
        CONVERSION_AFE_CLOCKS * (prescal + 1) * self.mck_div
    }
    /// Table 51-11 single-ended, gain 1, AOFF 512.
    fn code(&self, channel: usize) -> u16 {
        let mv = u64::from(self.inputs_mv[channel]);
        let vref = u64::from(self.vref_mv);
        let rounded = (mv * 4096 + vref / 2) / vref;
        rounded.saturating_sub(1).min(4095) as u16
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
            (channel as u32) << 24
        } else {
            0
        };
        self.lcdr = tag | u32::from(code);
        self.isr.set(isr | bit | ISR_DRDY);
    }
    fn line(&self) -> bool {
        self.isr.get() & self.imr != 0
    }
    fn selected(&self) -> Option<usize> {
        let csel = self.cselr as usize;
        (csel < CHANNELS).then_some(csel)
    }
    fn start(&mut self) -> SimResult<()> {
        if self.pending != 0 || self.chsr == 0 || self.mr & 0xff00 == 0 {
            // A running sequence ignores START; PRESCAL 0 converts nothing.
            return Ok(());
        }
        if self.acr & (ACR_PGA0EN | ACR_PGA1EN) != ACR_PGA0EN | ACR_PGA1EN {
            return Self::refuse("START with ACR.PGA0EN/PGA1EN clear (51.6.1)");
        }
        if let Some(ch) =
            (0..CHANNELS).find(|&ch| self.chsr & (1 << ch) != 0 && self.aoff[ch] != AOFF_MID)
        {
            return Self::refuse(&format!(
                "START with COCR.AOFF of channel {ch} = {}, not 512",
                self.aoff[ch]
            ));
        }
        self.pending = self.chsr;
        self.remaining = self.cycles_per_channel();
        self.gate_dirty = true;
        Ok(())
    }
    fn read_reg(&self, offset: u64, clear: bool) -> u32 {
        match offset {
            0x04 => self.mr,
            0x08 => self.emr,
            0x1c => u32::from(self.chsr),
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
                    self.isr.set(isr & !ISR_GOVRE);
                }
                isr
            }
            0x4c => {
                let over = self.over.get();
                if clear {
                    self.over.set(0);
                }
                u32::from(over)
            }
            0x54 => self.cgr,
            0x64 => self.cselr,
            0x68 => match self.selected() {
                Some(channel) => {
                    if clear {
                        self.isr.set(self.isr.get() & !(1 << channel));
                    }
                    u32::from(self.cdr[channel])
                }
                None => 0,
            },
            0x6c => self.selected().map_or(0, |ch| u32::from(self.aoff[ch])),
            0x94 => self.acr,
            0xd0 => self.cosr,
            0xd4 => self.cvr,
            0xe4 => self.wpmr,
            // CR, CHER, CHDR, IER and IDR are write-only; SEQ1R/2R, CWR,
            // DIFFR, TEMPMR, TEMPCWR, SHMR, CECR and WPSR hold nothing here.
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
                if value & CR_START != 0 {
                    self.start()?;
                }
            }
            0x04 => {
                if value & MR_TRGEN != 0 {
                    return Self::refuse("hardware triggers (MR.TRGEN)");
                }
                if value & MR_FREERUN != 0 {
                    return Self::refuse("free-run mode (MR.FREERUN)");
                }
                if value & MR_USEQ != 0 {
                    return Self::refuse("user sequences (MR.USEQ)");
                }
                self.mr = value;
            }
            0x08 => {
                if value & !(EMR_TAG | EMR_STM | EMR_SIGNMODE_ALL_UNSIGNED) != 0 {
                    return Self::refuse("comparison, averaging or signed results (EMR)");
                }
                self.emr = value;
            }
            0x0c | 0x10 if value != 0 => return Self::refuse("user sequences (SEQxR)"),
            0x14 => {
                let mask = value & ((1 << CHANNELS) - 1);
                if self.pads < CHANNELS && mask >> self.pads != 0 {
                    return Self::refuse("the temperature sensor channel");
                }
                self.chsr |= mask as u16;
            }
            0x18 => {
                // A disabled channel also leaves the running sequence.
                self.chsr &= !(value as u16);
                let lowest = self.pending & self.pending.wrapping_neg();
                self.pending &= !(value as u16);
                if self.pending & self.pending.wrapping_neg() != lowest {
                    self.remaining = self.cycles_per_channel();
                }
            }
            0x24 => self.imr |= value & INT_MASK,
            0x28 => self.imr &= !value,
            0x50 if value != 0 => return Self::refuse("the comparison window (CWR)"),
            0x54 => {
                if value & 0x00ff_ffff != 0 {
                    return Self::refuse("gains above 1 (CGR)");
                }
                self.cgr = value;
            }
            0x60 if value & 0xfff != 0 => return Self::refuse("differential inputs (DIFFR)"),
            0x64 => self.cselr = value & 0xf,
            0x6c => {
                if let Some(channel) = self.selected() {
                    self.aoff[channel] = (value & 0x3ff) as u16;
                }
            }
            0x70 | 0x74 if value != 0 => return Self::refuse("the temperature sensor (TEMPxR)"),
            0x94 => self.acr = value & ACR_MASK,
            0xa0 if value & 0xfff != 0 => return Self::refuse("dual sample-and-hold (SHMR)"),
            0xd0 => self.cosr = value & 1,
            0xd4 => self.cvr = value,
            0xd8 if value & 0xfff != 0 => return Self::refuse("error correction (CECR)"),
            0xe4 => {
                if value & 1 != 0 {
                    return Self::refuse("write protection (WPMR.WPEN)");
                }
                self.wpmr = value;
            }
            // Zero stores to the refused registers, and stores to the
            // read-only ones, are dropped.
            0x0c | 0x10 | 0x1c | 0x20 | 0x2c | 0x30 | 0x4c | 0x50 | 0x60 | 0x68 | 0x70 | 0x74
            | 0xa0 | 0xd8 | 0xe8 => {}
            _ => return Self::refuse("store outside the AFEC slice"),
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

impl Peripheral for SamAfec {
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
        let r = Self::refuse("byte stores (AFEC registers are word-wide)");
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
        // PMC_PCDRx can gate the converter off at any time and nothing
        // notifies this block, so the gate is re-read on every bus tick
        // while a sequence runs.
        self.pending != 0
    }
    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        let pcsr = if self.pid < 32 { PMC_PCSR0 } else { PMC_PCSR1 };
        let pcsr = bus.read_u32(self.pmc_base + pcsr).unwrap_or(0);
        self.clocked = pcsr & (1 << (self.pid % 32)) != 0;
        let mck_div = match (bus.read_u32(self.pmc_base + PMC_MCKR).unwrap_or(0) >> 8) & 3 {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 3,
        };
        if mck_div != self.mck_div {
            // Rescale the cycles left on the converting channel.
            self.remaining = self.remaining * mck_div / self.mck_div;
            self.mck_div = mck_div;
        }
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
        let channel = usize::from(channel);
        if channel >= self.pads {
            return false;
        }
        self.inputs_mv[channel] = millivolts;
        true
    }
    fn adc_channel_count(&self) -> Option<u8> {
        Some(self.pads as u8)
    }
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"peripheral": "sam_afec", "pid": self.pid, "mr": self.mr,
            "emr": self.emr, "chsr": self.chsr, "imr": self.imr, "isr": self.isr.get(),
            "over": self.over.get(), "lcdr": self.lcdr, "cselr": self.cselr,
            "acr": self.acr, "cdr": self.cdr, "aoff": self.aoff,
            "pending": self.pending, "clocked": self.clocked,
            "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CR: u64 = 0x00;
    const MR: u64 = 0x04;
    const EMR: u64 = 0x08;
    const CHER: u64 = 0x14;
    const CHSR: u64 = 0x1c;
    const LCDR: u64 = 0x20;
    const IER: u64 = 0x24;
    const ISR: u64 = 0x30;
    const OVER: u64 = 0x4c;
    const CSELR: u64 = 0x64;
    const CDR: u64 = 0x68;
    const COCR: u64 = 0x6c;
    const ACR: u64 = 0x94;
    /// PRESCAL = 1: 46 CPU cycles per channel.
    const MR_PRESCAL_1: u32 = MR_RESET | (1 << 8);

    /// A clocked, Zephyr-initialised AFEC0 on 3.3 V with AD2 = 1.65 V and
    /// AD5 = 3.3 V.
    fn zephyr_afec0() -> SamAfec {
        let mut afec = SamAfec::new(29, 11, 3300, 0);
        afec.clocked = true;
        assert!(afec.set_adc_channel_input(2, 1650));
        assert!(afec.set_adc_channel_input(5, 3300));
        afec.write_u32(MR, MR_PRESCAL_1).unwrap();
        for ch in 0..CHANNELS as u32 {
            afec.write_u32(CSELR, ch).unwrap();
            afec.write_u32(COCR, 512).unwrap();
        }
        afec.write_u32(ACR, ACR_RESET | ACR_PGA0EN | ACR_PGA1EN)
            .unwrap();
        afec
    }

    fn start(afec: &mut SamAfec) {
        afec.write_u32(CR, CR_START).unwrap();
        // The bus tick that re-reads PMC_PCSR.
        afec.gate_dirty = false;
    }

    #[test]
    fn sequence_converts_enabled_channels_lowest_first() {
        let mut afec = zephyr_afec0();
        afec.write_u32(EMR, EMR_TAG).unwrap();
        afec.write_u32(CHER, (1 << 2) | (1 << 5)).unwrap();
        start(&mut afec);
        afec.tick_elapsed(45);
        assert_eq!(afec.read_u32(ISR).unwrap(), 0, "one cycle early");
        afec.tick_elapsed(1);
        assert_eq!(afec.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY);
        // round(1650 * 4096 / 3300) - 1 = 2047 (Table 51-11 mid scale).
        assert_eq!(afec.read_u32(LCDR).unwrap(), (2 << 24) | 2047);
        assert_eq!(afec.read_u32(ISR).unwrap(), 1 << 2, "LCDR read clears DRDY");
        afec.tick_elapsed(46);
        assert_eq!(afec.read_u32(LCDR).unwrap(), (5 << 24) | 4095);
        afec.write_u32(CSELR, 2).unwrap();
        assert_eq!(afec.read_u32(CDR).unwrap(), 2047);
        assert_eq!(
            afec.read_u32(ISR).unwrap(),
            1 << 5,
            "CDR read clears EOC2 only"
        );
        afec.write_u32(CSELR, 5).unwrap();
        assert_eq!(afec.read_u32(CDR).unwrap(), 4095);
        assert_eq!(afec.read_u32(ISR).unwrap(), 0);
        assert!(!afec.needs_bus_tick(), "the sequence is over");
    }

    #[test]
    fn transfer_function_matches_table_51_11() {
        // VREFP = 3.0 V: 0 V -> 0, 1.5 V -> 2047, 3.0 V -> 4095.
        let mut afec = SamAfec::new(29, 11, 3000, 0);
        for (mv, code) in [(0, 0), (1500, 2047), (3000, 4095), (3300, 4095), (1, 0)] {
            afec.inputs_mv[0] = mv;
            assert_eq!(afec.code(0), code, "{mv} mV");
        }
    }

    #[test]
    fn prescaler_stretches_the_conversion_and_zero_converts_nothing() {
        let mut afec = zephyr_afec0();
        afec.write_u32(MR, MR_RESET | (3 << 8)).unwrap();
        afec.write_u32(CHER, 1 << 2).unwrap();
        start(&mut afec);
        afec.tick_elapsed(91);
        assert_eq!(afec.read_u32(ISR).unwrap(), 0);
        afec.tick_elapsed(1);
        assert_eq!(afec.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY);

        let mut afec = zephyr_afec0();
        afec.write_u32(MR, MR_RESET).unwrap();
        afec.write_u32(CHER, 1 << 2).unwrap();
        start(&mut afec);
        afec.tick_elapsed(100_000);
        assert_eq!(
            afec.read_u32(ISR).unwrap(),
            0,
            "PRESCAL 0 performs no conversion"
        );
        assert!(!afec.needs_bus_tick());
    }

    #[test]
    fn chdr_drops_a_pending_channel() {
        let mut afec = zephyr_afec0();
        afec.write_u32(CHER, (1 << 2) | (1 << 5)).unwrap();
        start(&mut afec);
        afec.write_u32(0x18, 1 << 2).unwrap();
        afec.tick_elapsed(46);
        assert_eq!(
            afec.read_u32(ISR).unwrap(),
            (1 << 5) | ISR_DRDY,
            "CH5 converts next"
        );
        assert!(!afec.needs_bus_tick());
    }

    #[test]
    fn pmc_gate_holds_the_sequence() {
        let mut afec = zephyr_afec0();
        afec.clocked = false;
        afec.write_u32(CHER, 1 << 2).unwrap();
        start(&mut afec);
        afec.tick_elapsed(10_000);
        assert_eq!(afec.read_u32(ISR).unwrap(), 0);
        afec.clocked = true;
        afec.tick_elapsed(46);
        afec.write_u32(CSELR, 2).unwrap();
        assert_eq!(afec.read_u32(CDR).unwrap(), 2047);
    }

    #[test]
    fn unread_results_report_overrun() {
        let mut afec = zephyr_afec0();
        afec.write_u32(CHER, 1 << 2).unwrap();
        start(&mut afec);
        afec.tick_elapsed(46);
        start(&mut afec);
        afec.tick_elapsed(46);
        assert_eq!(afec.read_u32(ISR).unwrap(), (1 << 2) | ISR_DRDY | ISR_GOVRE);
        assert_eq!(
            afec.read_u32(ISR).unwrap() & ISR_GOVRE,
            0,
            "cleared on read"
        );
        assert_eq!(afec.read_u32(OVER).unwrap(), 1 << 2);
        assert_eq!(afec.read_u32(OVER).unwrap(), 0, "cleared on read");
    }

    #[test]
    fn interrupt_line_is_isr_and_imr() {
        let mut afec = zephyr_afec0();
        afec.write_u32(CHER, 1 << 2).unwrap();
        afec.write_u32(IER, ISR_DRDY).unwrap();
        start(&mut afec);
        assert!(afec.tick_elapsed(46).irq);
        assert_eq!(afec.irq_line_level(), Some(true));
        afec.read_u32(LCDR).unwrap();
        assert_eq!(afec.irq_line_level(), Some(false), "EOC2 is not enabled");
    }

    #[test]
    fn start_needs_the_pgas_and_mid_scale_offsets() {
        let mut afec = zephyr_afec0();
        afec.write_u32(CHER, 1 << 2).unwrap();
        afec.write_u32(ACR, ACR_RESET | ACR_PGA0EN).unwrap();
        assert!(afec.write_u32(CR, CR_START).is_err(), "PGA1EN clear");
        afec.write_u32(ACR, ACR_RESET | ACR_PGA0EN | ACR_PGA1EN)
            .unwrap();
        afec.write_u32(CSELR, 2).unwrap();
        afec.write_u32(COCR, 0).unwrap();
        assert_eq!(afec.read_u32(COCR).unwrap(), 0);
        assert!(afec.write_u32(CR, CR_START).is_err(), "AOFF 0 on CH2");
        afec.write_u32(COCR, 512).unwrap();
        afec.write_u32(CR, CR_START).unwrap();
        assert!(afec.needs_bus_tick());
    }

    #[test]
    fn unmodelled_modes_are_refused_and_swrst_keeps_the_inputs() {
        let mut afec = zephyr_afec0();
        for (offset, value) in [
            (MR, MR_TRGEN),
            (MR, MR_FREERUN),
            (MR, MR_USEQ),
            (CHER, 1 << 11),
            (EMR, 1),
            (EMR, 2 << 16),
            (EMR, 1 << 28),
            (0x0c, 1),
            (0x50, 1),
            (0x54, 1),
            (0x60, 1),
            (0x70, 1),
            (0xa0, 1),
            (0xd8, 1),
            (0xe4, 0x4144_4301),
            (0x100, 0),
        ] {
            assert!(
                afec.write_u32(offset, value).is_err(),
                "{offset:#x} = {value:#x}"
            );
        }
        assert!(afec.write(MR, 0).is_err(), "byte store");
        assert!(
            !afec.set_adc_channel_input(11, 1000),
            "AFEC0 AD11 is the sensor"
        );
        assert_eq!(afec.adc_channel_count(), Some(11));
        let mut afec1 = SamAfec::new(40, 12, 3300, 0);
        assert!(afec1.set_adc_channel_input(11, 1000), "AFE1_AD11 is a pad");
        afec1.write_u32(CHER, 1 << 11).unwrap();

        afec.write_u32(CHER, 1 << 2).unwrap();
        afec.write_u32(CR, CR_SWRST).unwrap();
        assert_eq!(afec.read_u32(MR).unwrap(), MR_RESET);
        assert_eq!(afec.read_u32(CHSR).unwrap(), 0);
        assert_eq!(afec.read_u32(ACR).unwrap(), ACR_RESET);
        afec.write_u32(CSELR, 2).unwrap();
        assert_eq!(afec.read_u32(COCR).unwrap(), 0, "SWRST clears AOFF");
        assert_eq!(afec.inputs_mv[2], 1650, "pad voltages survive SWRST");
    }
}
