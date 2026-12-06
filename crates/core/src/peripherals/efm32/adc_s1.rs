// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! EFM32/EFR32 Series 1 ADC0 (register map from Gecko SDK gsdk_4.4
//! `efm32pg1b_adc.h` and `efm32pg12b_adc.h`, ADC_TypeDef), single-conversion
//! slice. One model serves EFM32JG1/PG1 and EFR32xG1 (family `xg1`) and
//! EFM32JG12/PG12 and EFR32xG12/xG13 (family `xg12`): the register offsets,
//! field positions and encodings are the same; ADC0_IRQn and the writable
//! bits differ (see [`Efm32s1AdcFamily`]).
//!
//! Inputs come through the APORT. SINGLECTRL.POSSEL APORTnXCHm / APORTnYCHm
//! selects bus channel m of APORT n. APORT1 and APORT2 (buses A and B) reach
//! the same pads, as do APORT3 and APORT4 (buses C and D) (data sheet
//! "Analog Port (APORT) Client Maps": every pad is APORT1X/APORT2Y or
//! APORT1Y/APORT2X at one CH number). The model therefore numbers its pad
//! inputs by bus group: input m is CHm of APORT1/2 and input 32 + m is CHm
//! of APORT3/4. The chip descriptor's `analog_pins:` map transcribes the
//! data sheet's ADC0 table into those numbers, so the model holds no pad
//! names. POSSEL = VSS (the reset value) reads 0 V.
//!
//! CMD.SINGLESTART converts the POSSEL input once against VSS (NEGSEL must
//! be VSS). Results enter the four-entry single FIFO. STATUS.SINGLEDV and
//! IF.SINGLE are set while the FIFO holds more than SINGLECTRLX.DVL entries:
//! IF.SINGLE is not in `_ADC_IFS_MASK` / `_ADC_IFC_MASK`, so firmware cannot
//! set or clear it and it follows the FIFO level. Reading SINGLEDATA pops
//! the oldest entry; SINGLEDATAP peeks it. A result that meets a full FIFO
//! is discarded (FIFOOFACT = DISCARD) and sets IF.SINGLEOF; a SINGLEDATA
//! read of an empty FIFO sets IF.SINGLEUF and returns 0.
//! SINGLEFIFOCLEAR empties the FIFO. The interrupt line is `IF & IEN`.
//!
//! The code is floor(V * 2^N / VREF) clamped to 2^N - 1 for RES 12, 8 or 6
//! bits, right adjusted, or shifted to bit 15 with ADJ = LEFT. References:
//! 1V25, 2V5 and VDD (AVDD, `vdd_mv`, default 3300). CAL is stored and not
//! applied: the model has no offset or gain error to trim.
//!
//! Timing: one conversion takes (TA + N) ADC_CLK periods (TA = the AT
//! acquisition cycles, N = resolution bits), with ADC_CLK = HFPERCLK /
//! (PRESC + 1) in the reset ADCCLKMODE = SYNC: the Series-0 formula
//! Tconv = (TA + N) (EZR32HG reference manual eq. 23.1), whose minimum, 13
//! cycles at 12 bits, is the tADCCONV 7/9/13 cycles both Series-1 data
//! sheets list. HFPERCLK is taken as the CPU clock. Warm-up is not added: the CMU and the ADC warm-up are not modelled.
//!
//! Not modelled, refused: scan sequences (CMD.SCANSTART), repeated
//! conversions (REP), differential inputs (DIFF or NEGSEL other than VSS),
//! oversampling (RES = OVS), PRS triggers (PRSEN), the window comparator
//! (CMPEN), the 5V, external, 2xVDD and CONF references, input attenuation
//! (VINATT), FIFOOFACT = OVERWRITE, ADCCLKMODE = ASYNC, AT codes above 256
//! cycles, and APORT0 and the internal supply, temperature, DAC and OPA
//! inputs (refused at CMD.SINGLESTART). Byte stores are refused. Input
//! voltages are set by the host; no settling, noise or source impedance is
//! modelled. APORTREQ and APORTCONFLICT read 0.
use crate::{Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// The per-family ADC0 differences: ADC0_IRQn and the writable bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Efm32s1AdcFamily {
    pub irq: u32,
    ctrl_mask: u32,
    ctrlx_mask: u32,
    if_mask: u32,
}

impl Efm32s1AdcFamily {
    /// EFM32JG1/PG1, EFR32xG1: ADC0_IRQn 14 (`efm32pg1b200f256gm48.h`,
    /// `efr32mg1p132f256gm48.h`); `efm32pg1b_adc.h` masks.
    pub const XG1: Self = Self {
        irq: 14,
        ctrl_mask: 0x2f7f_7fdf,
        ctrlx_mask: 0x0f1f_7fff,
        if_mask: 0x0303_0f03,
    };
    /// EFM32JG12/PG12, EFR32xG12/xG13: ADC0_IRQn 15
    /// (`efm32pg12b500f1024gl125.h`, `efr32mg12p332f1024gl125.h`,
    /// `efr32mg13p732f512gm48.h`); `efm32pg12b_adc.h` masks (DBGHALT,
    /// CHCONREFWARMIDLE, REPDELAY and four more IF flags).
    pub const XG12: Self = Self {
        irq: 15,
        ctrl_mask: 0xff7f_7fdf,
        ctrlx_mask: 0xefdf_7fff,
        if_mask: 0x3f03_0f03,
    };

    /// The `family:` config value: `xg1` or `xg12` (also xG13).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "xg1" => Some(Self::XG1),
            "xg12" => Some(Self::XG12),
            _ => None,
        }
    }
}

/// CH0..CH31 of APORT1/2, then CH0..CH31 of APORT3/4.
const INPUTS: usize = 64;
const FIFO_DEPTH: usize = 4;

const CTRL: u64 = 0x00;
const CMD: u64 = 0x08;
const STATUS: u64 = 0x0c;
const SINGLECTRL: u64 = 0x10;
const SINGLECTRLX: u64 = 0x14;
const SCANCTRL: u64 = 0x18;
const SCANCTRLX: u64 = 0x1c;
const SCANMASK: u64 = 0x20;
const SCANINPUTSEL: u64 = 0x24;
const SCANNEGSEL: u64 = 0x28;
const CMPTHR: u64 = 0x2c;
const BIASPROG: u64 = 0x30;
const CAL: u64 = 0x34;
const IF: u64 = 0x38;
const IFS: u64 = 0x3c;
const IFC: u64 = 0x40;
const IEN: u64 = 0x44;
const SINGLEDATA: u64 = 0x48;
const SCANDATA: u64 = 0x4c;
const SINGLEDATAP: u64 = 0x50;
const SCANDATAP: u64 = 0x54;
const SCANDATAX: u64 = 0x68;
const SCANDATAXP: u64 = 0x6c;
const APORTREQ: u64 = 0x7c;
const APORTCONFLICT: u64 = 0x80;
const SINGLEFIFOCOUNT: u64 = 0x84;
const SCANFIFOCOUNT: u64 = 0x88;
const SINGLEFIFOCLEAR: u64 = 0x8c;
const SCANFIFOCLEAR: u64 = 0x90;
const APORTMASTERDIS: u64 = 0x94;

const CTRL_RESET: u32 = 0x001f_0000;
const CTRL_ADCCLKMODE_ASYNC: u32 = 1 << 7;
const SINGLECTRL_RESET: u32 = 0x00ff_ff00;
const SINGLECTRL_MASK: u32 = 0xafff_ffff;
const SCANCTRL_MASK: u32 = 0xaf00_00ff;
const SCANINPUTSEL_MASK: u32 = 0x1f1f_1f1f;
const SCANNEGSEL_RESET: u32 = 0x0000_39e4;
const BIASPROG_MASK: u32 = 0x0001_100f;
const CAL_RESET: u32 = 0x4078_4078;
const APORTMASTERDIS_MASK: u32 = 0x0000_03fc;

const CMD_SINGLESTART: u32 = 1;
const CMD_SINGLESTOP: u32 = 1 << 1;
const CMD_SCANSTART: u32 = 1 << 2;

const STATUS_SINGLEACT: u32 = 1;
const STATUS_SINGLEDV: u32 = 1 << 16;

const IF_SINGLE: u32 = 1;
const IF_SINGLEOF: u32 = 1 << 8;
const IF_SINGLEUF: u32 = 1 << 10;
/// IF.SINGLE and IF.SCAN follow the FIFO levels: not in the IFS/IFC masks.
const IF_LEVEL: u32 = 0x3;

const SC_REP: u32 = 1;
const SC_DIFF: u32 = 1 << 1;
const SC_ADJ_LEFT: u32 = 1 << 2;
const SC_PRSEN: u32 = 1 << 29;
const SC_CMPEN: u32 = 1 << 31;

const SCX_VINATT: u32 = 0xf << 8;
const SCX_FIFOOFACT_OVERWRITE: u32 = 1 << 14;

/// POSSEL APORT1XCH0 .. APORT4XCH31, and VSS.
const POSSEL_APORT1: u32 = 0x20;
const POSSEL_APORT3: u32 = 0x60;
const POSSEL_END: u32 = 0xa0;
const SEL_VSS: u32 = 0xff;

#[derive(Debug)]
pub struct Efm32s1Adc {
    family: Efm32s1AdcFamily,
    vdd_mv: u32,
    ctrl: u32,
    singlectrl: u32,
    singlectrlx: u32,
    /// SCANCTRL, SCANCTRLX, SCANMASK, SCANINPUTSEL, SCANNEGSEL, CMPTHR: kept
    /// for readback; no scan or compare ever runs.
    scan: [u32; 6],
    biasprog: u32,
    cal: u32,
    ien: u32,
    /// The software-set flags (all but SINGLE and SCAN).
    flags: Cell<u32>,
    aportmasterdis: u32,
    /// The single FIFO, oldest first. A SINGLEDATA read pops it.
    fifo: RefCell<VecDeque<u32>>,
    inputs_mv: [u16; INPUTS],
    /// The running conversion: CPU cycles until it completes and the
    /// SINGLECTRL it latched at CMD.SINGLESTART.
    running: Option<(u64, u32)>,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl Efm32s1Adc {
    pub fn new(family: Efm32s1AdcFamily, vdd_mv: u32) -> Self {
        Self {
            family,
            vdd_mv: vdd_mv.max(1),
            ctrl: CTRL_RESET,
            singlectrl: SINGLECTRL_RESET,
            singlectrlx: 0,
            scan: [0, 0, 0, 0, SCANNEGSEL_RESET, 0],
            biasprog: 0,
            cal: CAL_RESET,
            ien: 0,
            flags: Cell::new(0),
            aportmasterdis: 0,
            fifo: RefCell::new(VecDeque::with_capacity(FIFO_DEPTH)),
            inputs_mv: [0; INPUTS],
            running: None,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "efm32 Series-1 ADC slice: {what}"
        )))
    }
    /// Register reset. The pad voltages and VDD are not ADC register state.
    fn reset(&mut self) {
        let mut fresh = Self::new(self.family, self.vdd_mv);
        fresh.inputs_mv = self.inputs_mv;
        fresh.refusal = self.refusal.take();
        *self = fresh;
    }
    fn resolution_bits(sc: u32) -> u32 {
        match (sc >> 3) & 3 {
            0 => 12,
            1 => 8,
            _ => 6,
        }
    }
    fn reference_mv(&self, sc: u32) -> u32 {
        match (sc >> 5) & 7 {
            0 => 1250,
            1 => 2500,
            _ => self.vdd_mv,
        }
    }
    /// The model input POSSEL selects: Some(None) for VSS, None when the
    /// selection is not a modelled pad.
    fn possel_input(sc: u32) -> Option<Option<usize>> {
        let possel = (sc >> 8) & 0xff;
        match possel {
            POSSEL_APORT1..POSSEL_APORT3 => Some(Some((possel & 31) as usize)),
            POSSEL_APORT3..POSSEL_END => Some(Some(32 + (possel & 31) as usize)),
            SEL_VSS => Some(None),
            _ => None,
        }
    }
    fn acquisition_cycles(&self) -> u64 {
        match (self.singlectrl >> 24) & 0xf {
            code @ 0..=3 => u64::from(code) + 1,
            code => 1 << (code - 1),
        }
    }
    fn conversion_cycles(&self) -> u64 {
        let presc = u64::from((self.ctrl >> 8) & 0x7f);
        let bits = Self::resolution_bits(self.singlectrl);
        (self.acquisition_cycles() + u64::from(bits)) * (presc + 1)
    }
    fn start(&mut self) -> SimResult<()> {
        if Self::possel_input(self.singlectrl).is_none() {
            return Self::refuse("POSSEL other than an APORT1..4 pad or VSS");
        }
        if (self.singlectrl >> 16) & 0xff != SEL_VSS {
            return Self::refuse("NEGSEL other than VSS (differential input)");
        }
        if self.running.is_none() {
            self.running = Some((self.conversion_cycles(), self.singlectrl));
        }
        Ok(())
    }
    /// Convert with the SINGLECTRL latched at the start: a SINGLECTRL store
    /// during the conversion does not change the result in flight.
    fn complete(&mut self, sc: u32) {
        let bits = Self::resolution_bits(sc);
        let full = 1u32 << bits;
        let vref = self.reference_mv(sc);
        let input_mv = match Self::possel_input(sc) {
            Some(Some(input)) => u32::from(self.inputs_mv[input]),
            _ => 0,
        };
        let code = (input_mv.min(vref) * full / vref).min(full - 1);
        let data = if sc & SC_ADJ_LEFT != 0 {
            code << (16 - bits)
        } else {
            code
        };
        let mut fifo = self.fifo.borrow_mut();
        if fifo.len() == FIFO_DEPTH {
            self.flags.set(self.flags.get() | IF_SINGLEOF);
        } else {
            fifo.push_back(data);
        }
    }
    /// The FIFO holds more than SINGLECTRLX.DVL entries.
    fn single_valid(&self) -> bool {
        self.fifo.borrow().len() > ((self.singlectrlx >> 12) & 3) as usize
    }
    fn flags(&self) -> u32 {
        self.flags.get() | (u32::from(self.single_valid()) * IF_SINGLE)
    }
    fn line(&self) -> bool {
        self.flags() & self.ien != 0
    }
    fn pop(&self) -> u32 {
        match self.fifo.borrow_mut().pop_front() {
            Some(data) => data,
            None => {
                self.flags.set(self.flags.get() | IF_SINGLEUF);
                0
            }
        }
    }
    fn read_reg(&self, offset: u64, pop: bool) -> u32 {
        match offset {
            CTRL => self.ctrl,
            STATUS => {
                let active = u32::from(self.running.is_some()) * STATUS_SINGLEACT;
                active | (u32::from(self.single_valid()) * STATUS_SINGLEDV)
            }
            SINGLECTRL => self.singlectrl,
            SINGLECTRLX => self.singlectrlx,
            SCANCTRL..=CMPTHR => self.scan[((offset - SCANCTRL) / 4) as usize],
            BIASPROG => self.biasprog,
            CAL => self.cal,
            IF => self.flags(),
            IEN => self.ien,
            SINGLEDATA if pop => self.pop(),
            SINGLEDATA | SINGLEDATAP => self.fifo.borrow().front().copied().unwrap_or(0),
            SINGLEFIFOCOUNT => self.fifo.borrow().len() as u32,
            APORTMASTERDIS => self.aportmasterdis,
            // CMD, IFS, IFC and the FIFO clears are write-only; no scan ever
            // runs, and APORTREQ / APORTCONFLICT are not modelled.
            _ => 0,
        }
    }
    fn write_singlectrl(&mut self, value: u32) -> SimResult<()> {
        let value = value & SINGLECTRL_MASK;
        if value & SC_REP != 0 {
            return Self::refuse("repeated conversions (SINGLECTRL.REP)");
        }
        if value & SC_DIFF != 0 {
            return Self::refuse("differential inputs (SINGLECTRL.DIFF)");
        }
        if (value >> 3) & 3 == 3 {
            return Self::refuse("oversampling (SINGLECTRL.RES = OVS)");
        }
        if (value >> 5) & 7 > 2 {
            return Self::refuse("the 5V, external, 2xVDD and CONF references");
        }
        if (value >> 24) & 0xf > 9 {
            return Self::refuse("SINGLECTRL.AT above 256 cycles");
        }
        if value & (SC_PRSEN | SC_CMPEN) != 0 {
            return Self::refuse("PRS triggers and the window comparator");
        }
        self.singlectrl = value;
        Ok(())
    }
    fn write_singlectrlx(&mut self, value: u32) -> SimResult<()> {
        let value = value & self.family.ctrlx_mask;
        if value & SCX_VINATT != 0 {
            return Self::refuse("input attenuation (SINGLECTRLX.VINATT)");
        }
        if value & SCX_FIFOOFACT_OVERWRITE != 0 {
            return Self::refuse("SINGLECTRLX.FIFOOFACT = OVERWRITE");
        }
        self.singlectrlx = value;
        Ok(())
    }
    fn write_cmd(&mut self, value: u32) -> SimResult<()> {
        if value & CMD_SCANSTART != 0 {
            return Self::refuse("scan sequences (CMD.SCANSTART)");
        }
        if value & CMD_SINGLESTOP != 0 {
            self.running = None;
        }
        if value & CMD_SINGLESTART != 0 {
            self.start()?;
        }
        Ok(())
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let soft_flags = self.family.if_mask & !IF_LEVEL;
        match offset {
            CTRL if value & CTRL_ADCCLKMODE_ASYNC != 0 => {
                return Self::refuse("the asynchronous ADC clock (ADCCLKMODE)")
            }
            CTRL => self.ctrl = value & self.family.ctrl_mask,
            CMD => self.write_cmd(value)?,
            SINGLECTRL => self.write_singlectrl(value)?,
            SINGLECTRLX => self.write_singlectrlx(value)?,
            SCANCTRL => self.scan[0] = value & SCANCTRL_MASK,
            SCANCTRLX => self.scan[1] = value & self.family.ctrlx_mask,
            SCANMASK => self.scan[2] = value,
            SCANINPUTSEL => self.scan[3] = value & SCANINPUTSEL_MASK,
            SCANNEGSEL => self.scan[4] = value & 0xffff,
            CMPTHR => self.scan[5] = value,
            BIASPROG => self.biasprog = value & BIASPROG_MASK,
            CAL => self.cal = value,
            IFS => self.flags.set(self.flags.get() | (value & soft_flags)),
            IFC => self.flags.set(self.flags.get() & !(value & soft_flags)),
            IEN => self.ien = value & self.family.if_mask,
            SINGLEFIFOCLEAR if value & 1 != 0 => self.fifo.borrow_mut().clear(),
            APORTMASTERDIS => self.aportmasterdis = value & APORTMASTERDIS_MASK,
            // Stores to the read-only registers and a 0 FIFO clear are dropped.
            STATUS | IF | SINGLEDATA | SCANDATA | SINGLEDATAP | SCANDATAP | SCANDATAX
            | SCANDATAXP | APORTREQ | APORTCONFLICT | SINGLEFIFOCOUNT | SCANFIFOCOUNT
            | SINGLEFIFOCLEAR | SCANFIFOCLEAR => {}
            _ => return Self::refuse("store outside the ADC0 register map"),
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

impl Peripheral for Efm32s1Adc {
    fn on_system_reset(&mut self) {
        self.reset();
    }
    // Any access to SINGLEDATA pops one entry: byte, halfword and word
    // reads each read the register once.
    fn read(&self, offset: u64) -> SimResult<u8> {
        let aligned = offset & !3;
        Ok((self.read_reg(aligned, true) >> (8 * (offset - aligned))) as u8)
    }
    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        let aligned = offset & !3;
        Ok((self.read_reg(aligned, true) >> (8 * (offset & 2))) as u16)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3, true))
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        let r = Self::refuse("byte stores (ADC registers are word-wide)");
        self.checked(r)
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let r = self.write_reg(offset & !3, value);
        self.checked(r)
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        let aligned = offset & !3;
        Some((self.read_reg(aligned, false) >> (8 * (offset - aligned))) as u8)
    }
    fn legacy_tick_dynamic(&self) -> bool {
        true
    }
    fn legacy_tick_active(&self) -> bool {
        self.running.is_some() || self.line()
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        if let Some((remaining, sc)) = self.running {
            if cycles >= remaining {
                self.running = None;
                self.complete(sc);
            } else {
                self.running = Some((remaining - cycles, sc));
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
        serde_json::json!({"peripheral": "efm32s1_adc", "ctrl": self.ctrl,
            "singlectrl": self.singlectrl, "singlectrlx": self.singlectrlx,
            "ien": self.ien, "if": self.flags(),
            "fifo": self.fifo.borrow().iter().copied().collect::<Vec<u32>>(),
            "active": self.running.is_some(), "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// POSSEL APORT1XCH`ch` (even) / APORT1YCH`ch` (odd), NEGSEL VSS.
    const fn aport1(ch: u32) -> u32 {
        ((POSSEL_APORT1 + ch) << 8) | (SEL_VSS << 16)
    }
    /// POSSEL APORT3XCH`ch` / APORT3YCH`ch`, NEGSEL VSS.
    const fn aport3(ch: u32) -> u32 {
        ((POSSEL_APORT3 + ch) << 8) | (SEL_VSS << 16)
    }
    const REF_2V5: u32 = 1 << 5;
    const REF_VDD: u32 = 2 << 5;
    const RES_8BIT: u32 = 1 << 3;
    const RES_6BIT: u32 = 2 << 3;

    /// A converter on 3.3 V AVDD: APORT1/2 CH10 = 1.65 V, APORT3/4 CH6 =
    /// 0.625 V (PC10 and PD14 on the EFR32MG1 and MG12 data sheets).
    fn adc() -> Efm32s1Adc {
        let mut adc = Efm32s1Adc::new(Efm32s1AdcFamily::XG12, 3300);
        assert!(adc.set_adc_channel_input(10, 1650));
        assert!(adc.set_adc_channel_input(32 + 6, 625));
        adc
    }

    fn convert(adc: &mut Efm32s1Adc, singlectrl: u32) -> u32 {
        adc.write_u32(SINGLECTRL, singlectrl).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(1 << 20);
        adc.read_u32(SINGLEDATA).unwrap()
    }

    #[test]
    fn single_conversion_takes_acquisition_plus_resolution_clocks() {
        let mut adc = adc();
        // PRESC 1 (ADC_CLK = HFPERCLK / 2), AT code 4 = 8 cycles:
        // (8 + 12) * 2 = 40.
        adc.write_u32(CTRL, 1 << 8).unwrap();
        adc.write_u32(SINGLECTRL, aport1(10) | REF_VDD | (4 << 24))
            .unwrap();
        adc.write_u32(IEN, IF_SINGLE).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        assert_eq!(adc.read_u32(STATUS).unwrap(), STATUS_SINGLEACT);
        assert!(!adc.tick_elapsed(39).irq, "one cycle early");
        assert!(adc.tick_elapsed(1).irq);
        assert_eq!(adc.read_u32(STATUS).unwrap(), STATUS_SINGLEDV);
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLE);
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 1);
        assert_eq!(adc.read_u32(SINGLEDATAP).unwrap(), 2048);
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 1, "peek keeps it");
        // IFC cannot clear SINGLE: it follows the FIFO level.
        adc.write_u32(IFC, IF_SINGLE).unwrap();
        assert_eq!(adc.irq_line_level(), Some(true));
        assert_eq!(adc.read_u32(SINGLEDATA).unwrap(), 2048);
        assert_eq!(adc.read_u32(STATUS).unwrap(), 0, "the pop empties it");
        assert_eq!(adc.read_u32(IF).unwrap(), 0);
        assert_eq!(adc.irq_line_level(), Some(false));
    }

    #[test]
    fn acquisition_codes_follow_the_header_encoding() {
        let mut adc = adc();
        // _ADC_SINGLECTRL_AT_1CYCLE .. _256CYCLES.
        for (code, cycles) in [(0, 1), (1, 2), (2, 3), (3, 4), (4, 8), (9, 256)] {
            adc.write_u32(SINGLECTRL, aport1(10) | (code << 24))
                .unwrap();
            assert_eq!(adc.acquisition_cycles(), cycles, "AT code {code}");
        }
    }

    #[test]
    fn references_resolutions_and_bus_groups() {
        let mut adc = adc();
        // 0.625 V on the 1.25 V reference is half scale.
        assert_eq!(convert(&mut adc, aport3(6)), 2048);
        // APORT4YCH6 reaches the same pad as APORT3XCH6.
        let aport4 = ((0x80 + 6) << 8) | (SEL_VSS << 16);
        assert_eq!(convert(&mut adc, aport4), 2048);
        // 1.65 V clamps on 1.25 V; APORT2YCH10 is APORT1XCH10's pad.
        assert_eq!(convert(&mut adc, aport1(10)), 4095);
        let aport2 = ((0x40 + 10) << 8) | (SEL_VSS << 16);
        assert_eq!(convert(&mut adc, aport2 | REF_VDD), 2048);
        assert_eq!(convert(&mut adc, aport1(10) | REF_2V5), 2703);
        assert_eq!(convert(&mut adc, aport1(10) | REF_VDD | RES_8BIT), 128);
        assert_eq!(convert(&mut adc, aport1(10) | REF_VDD | RES_6BIT), 32);
        assert_eq!(
            convert(&mut adc, aport1(10) | REF_VDD | SC_ADJ_LEFT),
            2048 << 4
        );
        // CH10 of APORT3/4 is a different pad (PA2), undriven.
        assert_eq!(convert(&mut adc, aport3(10) | REF_VDD), 0);
        assert_eq!(convert(&mut adc, SINGLECTRL_RESET | REF_VDD), 0, "VSS");
    }

    #[test]
    fn the_four_entry_fifo_discards_on_overflow_and_flags_underflow() {
        let mut adc = adc();
        adc.write_u32(SINGLECTRL, aport1(10) | REF_VDD).unwrap();
        // DVL = 1: SINGLE needs two entries.
        adc.write_u32(SINGLECTRLX, 1 << 12).unwrap();
        for (n, level) in [(1, 0), (2, IF_SINGLE), (3, IF_SINGLE), (4, IF_SINGLE)] {
            adc.set_adc_channel_input(10, 100 * n as u16);
            adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
            adc.tick_elapsed(1000);
            assert_eq!(adc.read_u32(IF).unwrap(), level, "{n} entries");
            assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), n);
        }
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(1000);
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLE | IF_SINGLEOF);
        // Oldest first; the fifth result was discarded.
        let codes: Vec<u32> = (0..4).map(|_| adc.read_u32(SINGLEDATA).unwrap()).collect();
        assert_eq!(codes, [124, 248, 372, 496]);
        assert_eq!(adc.read_u32(SINGLEDATA).unwrap(), 0);
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLEOF | IF_SINGLEUF);
        adc.write_u32(IFC, IF_SINGLEOF | IF_SINGLEUF).unwrap();
        assert_eq!(adc.read_u32(IF).unwrap(), 0);

        adc.write_u32(SINGLECTRLX, 0).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(1000);
        adc.write_u32(SINGLEFIFOCLEAR, 1).unwrap();
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 0);

        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTOP).unwrap();
        adc.tick_elapsed(1000);
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 0, "stopped");
        adc.write_u32(IFS, IF_SINGLE | IF_SINGLEOF).unwrap();
        assert_eq!(
            adc.read_u32(IF).unwrap(),
            IF_SINGLEOF,
            "IFS cannot set SINGLE"
        );
    }

    #[test]
    fn narrow_reads_pop_once_and_the_start_latches_singlectrl() {
        let mut adc = adc();
        adc.write_u32(SINGLECTRL, aport1(10) | REF_VDD).unwrap();
        for mv in [1650, 825] {
            adc.set_adc_channel_input(10, mv);
            adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
            adc.tick_elapsed(1000);
        }
        // 2048 = 0x800 and 1024 = 0x400: a halfword read returns the whole
        // oldest entry and pops it once; a byte read pops the next one.
        assert_eq!(adc.read_u16(SINGLEDATA).unwrap(), 0x800);
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 1);
        assert_eq!(adc.read(SINGLEDATA + 1).unwrap(), 0x04);
        assert_eq!(adc.read_u32(SINGLEFIFOCOUNT).unwrap(), 0);
        assert_eq!(adc.peek(SINGLEDATA), Some(0), "peek never pops");

        // A SINGLECTRL store mid-conversion does not change the result.
        adc.set_adc_channel_input(10, 1650);
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(5);
        adc.write_u32(SINGLECTRL, aport3(6) | RES_8BIT).unwrap();
        adc.tick_elapsed(1000);
        assert_eq!(adc.read_u32(SINGLEDATA).unwrap(), 2048);
    }

    #[test]
    fn unmodelled_modes_are_refused_and_reset_keeps_the_inputs() {
        let mut adc = adc();
        for (offset, value) in [
            (CMD, CMD_SCANSTART),
            (CTRL, CTRL_ADCCLKMODE_ASYNC),
            (SINGLECTRL, SC_REP),
            (SINGLECTRL, SC_DIFF),
            (SINGLECTRL, 3 << 3),
            (SINGLECTRL, 3 << 5),
            (SINGLECTRL, 7 << 5),
            (SINGLECTRL, 10 << 24),
            (SINGLECTRL, SC_PRSEN),
            (SINGLECTRL, SC_CMPEN),
            (SINGLECTRLX, 1 << 8),
            (SINGLECTRLX, SCX_FIFOOFACT_OVERWRITE),
            (0x04, 0),
            (0x98, 0),
        ] {
            assert!(
                adc.write_u32(offset, value).is_err(),
                "{offset:#x} <- {value:#x}"
            );
        }
        // APORT0, the internal inputs and a non-VSS NEGSEL are refused when
        // the conversion starts, not when SINGLECTRL is written.
        for singlectrl in [
            (0x05 << 8) | (SEL_VSS << 16),
            (0xe0 << 8) | (SEL_VSS << 16),
            (0xf3 << 8) | (SEL_VSS << 16),
            aport1(10) & !(0xff << 16),
        ] {
            adc.write_u32(SINGLECTRL, singlectrl).unwrap();
            assert!(
                adc.write_u32(CMD, CMD_SINGLESTART).is_err(),
                "{singlectrl:#x}"
            );
        }
        assert!(adc.write(CTRL, 0).is_err(), "byte store");
        assert!(!adc.set_adc_channel_input(64, 1000), "past APORT3/4 CH31");
        assert_eq!(adc.adc_channel_count(), Some(64));

        adc.write_u32(CTRL, 3 << 8).unwrap();
        adc.on_system_reset();
        assert_eq!(adc.read_u32(CTRL).unwrap(), CTRL_RESET);
        assert_eq!(adc.read_u32(SINGLECTRL).unwrap(), SINGLECTRL_RESET);
        assert_eq!(adc.read_u32(SCANNEGSEL).unwrap(), SCANNEGSEL_RESET);
        assert_eq!(adc.read_u32(CAL).unwrap(), CAL_RESET);
        assert_eq!(convert(&mut adc, aport1(10) | REF_VDD), 2048, "input kept");
    }

    #[test]
    fn family_masks_follow_the_gecko_sdk_headers() {
        for (family, ctrl, ctrlx, ien) in [
            (Efm32s1AdcFamily::XG1, 0x2f7f_7f5f, 0x0f1f_30ff, 0x0303_0f03),
            (
                Efm32s1AdcFamily::XG12,
                0xff7f_7f5f,
                0xefdf_30ff,
                0x3f03_0f03,
            ),
        ] {
            let mut adc = Efm32s1Adc::new(family, 3300);
            // All ones except ADCCLKMODE.
            adc.write_u32(CTRL, !CTRL_ADCCLKMODE_ASYNC).unwrap();
            assert_eq!(adc.read_u32(CTRL).unwrap(), ctrl, "{family:?}");
            // All ones except VINATT and FIFOOFACT.
            adc.write_u32(SINGLECTRLX, !(SCX_VINATT | SCX_FIFOOFACT_OVERWRITE))
                .unwrap();
            assert_eq!(adc.read_u32(SINGLECTRLX).unwrap(), ctrlx, "{family:?}");
            adc.write_u32(IEN, u32::MAX).unwrap();
            assert_eq!(adc.read_u32(IEN).unwrap(), ien, "{family:?}");
            adc.write_u32(BIASPROG, u32::MAX).unwrap();
            assert_eq!(adc.read_u32(BIASPROG).unwrap(), BIASPROG_MASK);
        }
        assert_eq!(
            Efm32s1AdcFamily::from_name("xg12"),
            Some(Efm32s1AdcFamily::XG12)
        );
        assert_eq!(Efm32s1AdcFamily::from_name("xg13"), None);
    }
}
