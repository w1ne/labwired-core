// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! EFM32 Series 0 ADC0 (EFM32GG reference manual "ADC – Analog to Digital
//! Converter"; register map from Gecko SDK gsdk_4.5 `efm32gg_adc.h`,
//! ADC_TypeDef, the same words on EFM32LG/WG), single-conversion slice.
//!
//! The Gecko (G), Tiny Gecko (TG), Zero Gecko (ZG), Happy Gecko (HG) and
//! EZR32HG ADC0 has the same register map, field positions and INPUTSEL,
//! REF, RES and AT encodings (Gecko SDK `efm32g_adc.h`, `efm32tg_adc.h`,
//! `efm32zg_adc.h`, `efm32hg_adc.h`, `ezr32hg_adc.h`). Only ADC0_IRQn and
//! the writable bits differ: see [`Efm32s0AdcFamily`].
//!
//! CMD.SINGLESTART converts the SINGLECTRL.INPUTSEL input once. The result
//! lands in SINGLEDATA (and SINGLEDATAP), sets STATUS.SINGLEDV and IF.SINGLE;
//! a result that replaces an unread one also sets IF.SINGLEOF. Reading
//! SINGLEDATA clears SINGLEDV; SINGLEDATAP does not. The interrupt line is
//! `IF & IEN` (IFS/IFC set and clear IF). CMD.SINGLESTOP drops a running
//! conversion.
//!
//! Inputs: CH0..CH7 are the pads the host drives, VDDDIV3, VDD and VSS read
//! the board VDD (`vdd_mv`, default 3300) divided by 3, whole and 0, and
//! VREFDIV2 reads half the selected reference. References: 1V25, 2V5 and VDD.
//! The code is floor(V * 2^N / VREF) clamped to 2^N - 1 for RES 12, 8 or 6
//! bits, right adjusted, or shifted to bit 15 with ADJ = LEFT. CAL is stored
//! and not applied: the model has no offset or gain error to trim.
//!
//! Timing: one conversion takes (TA + N) ADC_CLK periods (TA = 2^AT
//! acquisition cycles, N = resolution bits), with
//! ADC_CLK = HFPERCLK / (PRESC + 1). HFPERCLK is taken as the CPU clock
//! (CMU_HFPERCLKDIV = 1, the reset value). Warm-up (CTRL.TIMEBASE,
//! WARMUPMODE) is not added, and the CMU HFPERCLKEN0 ADC0 gate is not
//! honoured: the CMU is not modelled.
//!
//! Not modelled, refused on write: scan sequences (CMD.SCANSTART), repeated
//! conversions (REP), differential inputs (DIFF), oversampling (RES = OVS),
//! PRS triggers (PRSEN), the 5VDIFF, external and 2xVDD references, the
//! temperature sensor and DAC inputs, and AT values above 256 cycles. Byte
//! stores are refused. Input voltages are set by the host; no settling,
//! noise or source impedance is modelled.
use crate::{Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::Cell;

/// The per-family ADC0 differences: the IRQ number and the writable bits
/// of CTRL, SINGLECTRL and SCANCTRL (`_ADC_*_MASK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Efm32s0AdcFamily {
    pub irq: u32,
    ctrl_mask: u32,
    singlectrl_mask: u32,
    scanctrl_mask: u32,
}

impl Efm32s0AdcFamily {
    /// EFM32GG/LG/WG: ADC0_IRQn 7 (`efm32gg990f1024.h`). CTRL keeps the
    /// 7-bit EFM32LG TIMEBASE field (GG uses 5 bits); 4-bit PRSSEL.
    pub const GG: Self = Self {
        irq: 7,
        ctrl_mask: 0x0f7f_7f3b,
        singlectrl_mask: 0xf1f7_0f37,
        scanctrl_mask: 0xf1f7_ff37,
    };
    /// EFM32G and EFM32TG: ADC0_IRQn 6 (`efm32g890f128.h`,
    /// `efm32tg840f32.h`); 5-bit TIMEBASE, 3-bit PRSSEL.
    pub const G: Self = Self {
        irq: 6,
        ctrl_mask: 0x0f1f_7f3b,
        singlectrl_mask: 0x71f7_0f37,
        scanctrl_mask: 0x71f7_ff37,
    };
    /// EFM32ZG: ADC0_IRQn 4 (`efm32zg222f32.h`); CTRL.CHCONIDLE (bit 28)
    /// and a 7-bit TIMEBASE, 2-bit PRSSEL.
    pub const ZG: Self = Self {
        irq: 4,
        ctrl_mask: 0x1f7f_7f3b,
        singlectrl_mask: 0x31f7_0f37,
        scanctrl_mask: 0x31f7_ff37,
    };
    /// EFM32HG and EZR32HG: ADC0_IRQn 4 (`efm32hg350f64.h`,
    /// `ezr32hg320f64r55.h`); as ZG with a 3-bit PRSSEL.
    pub const HG: Self = Self {
        irq: 4,
        ctrl_mask: 0x1f7f_7f3b,
        singlectrl_mask: 0x71f7_0f37,
        scanctrl_mask: 0x71f7_ff37,
    };

    /// The `family:` config value: `gg` (also LG, WG), `g` (also TG), `zg`
    /// or `hg` (also EZR32HG).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "gg" => Some(Self::GG),
            "g" => Some(Self::G),
            "zg" => Some(Self::ZG),
            "hg" => Some(Self::HG),
            _ => None,
        }
    }
}

/// CH0..CH7 are pads.
const INPUTS: usize = 8;

const CTRL: u64 = 0x00;
const CMD: u64 = 0x04;
const STATUS: u64 = 0x08;
const SINGLECTRL: u64 = 0x0c;
const SCANCTRL: u64 = 0x10;
const IEN: u64 = 0x14;
const IF: u64 = 0x18;
const IFS: u64 = 0x1c;
const IFC: u64 = 0x20;
const SINGLEDATA: u64 = 0x24;
const SCANDATA: u64 = 0x28;
const SINGLEDATAP: u64 = 0x2c;
const SCANDATAP: u64 = 0x30;
const CAL: u64 = 0x34;
const BIASPROG: u64 = 0x3c;

const CTRL_RESET: u32 = 0x001f_0000;
const CAL_RESET: u32 = 0x3f00_3f00;
/// `_ADC_BIASPROG_MASK` (the same on every Series-0 family header).
const BIASPROG_MASK: u32 = 0x0000_0f4f;
const BIASPROG_RESET: u32 = 0x0000_0747;

const CMD_SINGLESTART: u32 = 1;
const CMD_SINGLESTOP: u32 = 1 << 1;
const CMD_SCANSTART: u32 = 1 << 2;

const STATUS_SINGLEACT: u32 = 1;
const STATUS_SINGLEDV: u32 = 1 << 16;

const IF_SINGLE: u32 = 1;
const IF_SINGLEOF: u32 = 1 << 8;
/// SINGLE, SCAN, SINGLEOF, SCANOF.
const IF_MASK: u32 = 0x303;

const SC_REP: u32 = 1;
const SC_DIFF: u32 = 1 << 1;
const SC_ADJ_LEFT: u32 = 1 << 2;
const SC_PRSEN: u32 = 1 << 24;

const INPUT_VDDDIV3: u32 = 9;
const INPUT_VDD: u32 = 10;
const INPUT_VSS: u32 = 11;
const INPUT_VREFDIV2: u32 = 12;

#[derive(Debug)]
pub struct Efm32s0Adc {
    family: Efm32s0AdcFamily,
    vdd_mv: u32,
    ctrl: u32,
    singlectrl: u32,
    scanctrl: u32,
    ien: u32,
    flags: u32,
    cal: u32,
    biasprog: u32,
    single_data: u32,
    /// STATUS.SINGLEDV; a SINGLEDATA read clears it.
    single_dv: Cell<bool>,
    inputs_mv: [u16; INPUTS],
    /// CPU cycles until the running conversion completes.
    remaining: Option<u64>,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl Efm32s0Adc {
    pub fn new(family: Efm32s0AdcFamily, vdd_mv: u32) -> Self {
        Self {
            family,
            vdd_mv: vdd_mv.max(1),
            ctrl: CTRL_RESET,
            singlectrl: 0,
            scanctrl: 0,
            ien: 0,
            flags: 0,
            cal: CAL_RESET,
            biasprog: BIASPROG_RESET,
            single_data: 0,
            single_dv: Cell::new(false),
            inputs_mv: [0; INPUTS],
            remaining: None,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "efm32 Series-0 ADC slice: {what}"
        )))
    }
    /// Register reset. The pad voltages and VDD are not ADC register state.
    fn reset(&mut self) {
        let mut fresh = Self::new(self.family, self.vdd_mv);
        fresh.inputs_mv = self.inputs_mv;
        fresh.refusal = self.refusal.take();
        *self = fresh;
    }
    fn resolution_bits(&self) -> u32 {
        match (self.singlectrl >> 4) & 3 {
            0 => 12,
            1 => 8,
            _ => 6,
        }
    }
    fn reference_mv(&self) -> u32 {
        match (self.singlectrl >> 16) & 7 {
            0 => 1250,
            1 => 2500,
            _ => self.vdd_mv,
        }
    }
    fn input_mv(&self) -> u32 {
        match (self.singlectrl >> 8) & 0xf {
            ch @ 0..=7 => u32::from(self.inputs_mv[ch as usize]),
            INPUT_VDDDIV3 => self.vdd_mv / 3,
            INPUT_VDD => self.vdd_mv,
            INPUT_VSS => 0,
            _ => self.reference_mv() / 2,
        }
    }
    fn conversion_cycles(&self) -> u64 {
        let acquisition = 1u64 << ((self.singlectrl >> 20) & 0xf);
        let presc = u64::from((self.ctrl >> 8) & 0x7f);
        (acquisition + u64::from(self.resolution_bits())) * (presc + 1)
    }
    fn complete(&mut self) {
        let bits = self.resolution_bits();
        let full = 1u32 << bits;
        let vref = self.reference_mv();
        let code = (self.input_mv().min(vref) * full / vref).min(full - 1);
        self.single_data = if self.singlectrl & SC_ADJ_LEFT != 0 {
            code << (16 - bits)
        } else {
            code
        };
        if self.single_dv.get() {
            self.flags |= IF_SINGLEOF;
        }
        self.single_dv.set(true);
        self.flags |= IF_SINGLE;
    }
    fn line(&self) -> bool {
        self.flags & self.ien != 0
    }
    fn read_reg(&self, offset: u64, clear: bool) -> u32 {
        match offset {
            CTRL => self.ctrl,
            STATUS => {
                let active = if self.remaining.is_some() {
                    STATUS_SINGLEACT
                } else {
                    0
                };
                let dv = if self.single_dv.get() {
                    STATUS_SINGLEDV
                } else {
                    0
                };
                active | dv
            }
            SINGLECTRL => self.singlectrl,
            SCANCTRL => self.scanctrl,
            IEN => self.ien,
            IF => self.flags,
            SINGLEDATA => {
                if clear {
                    self.single_dv.set(false);
                }
                self.single_data
            }
            SINGLEDATAP => self.single_data,
            CAL => self.cal,
            BIASPROG => self.biasprog,
            // CMD, IFS and IFC are write-only; no scan ever runs, so SCANDATA
            // and SCANDATAP stay 0.
            _ => 0,
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            CTRL => self.ctrl = value & self.family.ctrl_mask,
            CMD => {
                if value & CMD_SCANSTART != 0 {
                    return Self::refuse("scan sequences (CMD.SCANSTART)");
                }
                if value & CMD_SINGLESTOP != 0 {
                    self.remaining = None;
                }
                if value & CMD_SINGLESTART != 0 && self.remaining.is_none() {
                    self.remaining = Some(self.conversion_cycles());
                }
            }
            SINGLECTRL => {
                let value = value & self.family.singlectrl_mask;
                if value & SC_REP != 0 {
                    return Self::refuse("repeated conversions (SINGLECTRL.REP)");
                }
                if value & SC_DIFF != 0 {
                    return Self::refuse("differential inputs (SINGLECTRL.DIFF)");
                }
                if (value >> 4) & 3 == 3 {
                    return Self::refuse("oversampling (SINGLECTRL.RES = OVS)");
                }
                if value & SC_PRSEN != 0 {
                    return Self::refuse("PRS triggers (SINGLECTRL.PRSEN)");
                }
                if (value >> 16) & 7 > 2 {
                    return Self::refuse("the 5VDIFF, external and 2xVDD references");
                }
                let input = (value >> 8) & 0xf;
                if input == 8 || input > INPUT_VREFDIV2 {
                    return Self::refuse("the temperature sensor and DAC inputs");
                }
                if (value >> 20) & 0xf > 8 {
                    return Self::refuse("SINGLECTRL.AT above 256 cycles");
                }
                self.singlectrl = value;
            }
            SCANCTRL => self.scanctrl = value & self.family.scanctrl_mask,
            IEN => self.ien = value & IF_MASK,
            IFS => self.flags |= value & IF_MASK,
            IFC => self.flags &= !value,
            CAL => self.cal = value & 0x7f7f_7f7f,
            BIASPROG => self.biasprog = value & BIASPROG_MASK,
            // Stores to the read-only registers are dropped.
            STATUS | IF | SINGLEDATA | SCANDATA | SINGLEDATAP | SCANDATAP => {}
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

impl Peripheral for Efm32s0Adc {
    fn on_system_reset(&mut self) {
        self.reset();
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        let aligned = offset & !3;
        // Only the low byte of SINGLEDATA clears SINGLEDV.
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
        self.remaining.is_some() || self.line()
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        if let Some(remaining) = self.remaining {
            if cycles >= remaining {
                self.remaining = None;
                self.complete();
            } else {
                self.remaining = Some(remaining - cycles);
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
        serde_json::json!({"peripheral": "efm32s0_adc", "ctrl": self.ctrl,
            "singlectrl": self.singlectrl, "ien": self.ien, "if": self.flags,
            "singledata": self.single_data, "singledv": self.single_dv.get(),
            "active": self.remaining.is_some(), "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// INPUTSEL field value.
    const fn input(ch: u32) -> u32 {
        ch << 8
    }
    const REF_VDD: u32 = 2 << 16;
    const RES_8BIT: u32 = 1 << 4;

    /// A converter on 3.3 V VDD with CH2 = 1.65 V and CH6 = 0.625 V.
    fn adc() -> Efm32s0Adc {
        let mut adc = Efm32s0Adc::new(Efm32s0AdcFamily::GG, 3300);
        assert!(adc.set_adc_channel_input(2, 1650));
        assert!(adc.set_adc_channel_input(6, 625));
        adc
    }

    fn convert(adc: &mut Efm32s0Adc, singlectrl: u32) -> u32 {
        adc.write_u32(SINGLECTRL, singlectrl).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(1 << 20);
        adc.read_u32(SINGLEDATA).unwrap()
    }

    #[test]
    fn single_conversion_takes_acquisition_plus_resolution_clocks() {
        let mut adc = adc();
        // PRESC 1 (ADC_CLK = HFPERCLK / 2), AT 4 cycles: (4 + 12) * 2 = 32.
        adc.write_u32(CTRL, 1 << 8).unwrap();
        adc.write_u32(SINGLECTRL, input(2) | REF_VDD | (2 << 20))
            .unwrap();
        adc.write_u32(IEN, IF_SINGLE).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        assert_eq!(adc.read_u32(STATUS).unwrap(), STATUS_SINGLEACT);
        assert!(!adc.tick_elapsed(31).irq, "one cycle early");
        assert!(adc.tick_elapsed(1).irq);
        assert_eq!(adc.read_u32(STATUS).unwrap(), STATUS_SINGLEDV);
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLE);
        assert_eq!(adc.read_u32(SINGLEDATAP).unwrap(), 2048);
        assert_eq!(
            adc.read_u32(STATUS).unwrap(),
            STATUS_SINGLEDV,
            "peek keeps DV"
        );
        assert_eq!(adc.read_u32(SINGLEDATA).unwrap(), 2048);
        assert_eq!(
            adc.read_u32(STATUS).unwrap(),
            0,
            "SINGLEDATA read clears DV"
        );
        assert_eq!(adc.irq_line_level(), Some(true), "IF stays until IFC");
        adc.write_u32(IFC, IF_SINGLE).unwrap();
        assert_eq!(adc.irq_line_level(), Some(false));
    }

    #[test]
    fn references_resolutions_and_internal_inputs() {
        let mut adc = adc();
        // 0.625 V on the 1.25 V reference is half scale.
        assert_eq!(convert(&mut adc, input(6)), 2048);
        // 1.65 V clamps on the 1.25 V reference.
        assert_eq!(convert(&mut adc, input(2)), 4095);
        assert_eq!(convert(&mut adc, input(2) | (1 << 16)), 2703);
        assert_eq!(convert(&mut adc, input(2) | REF_VDD | RES_8BIT), 128);
        assert_eq!(convert(&mut adc, input(2) | REF_VDD | (2 << 4)), 32);
        assert_eq!(
            convert(&mut adc, input(2) | REF_VDD | SC_ADJ_LEFT),
            2048 << 4
        );
        assert_eq!(convert(&mut adc, input(INPUT_VDD) | REF_VDD), 4095);
        assert_eq!(convert(&mut adc, input(INPUT_VDDDIV3) | REF_VDD), 1365);
        assert_eq!(convert(&mut adc, input(INPUT_VSS) | REF_VDD), 0);
        assert_eq!(convert(&mut adc, input(INPUT_VREFDIV2) | (1 << 16)), 2048);
        assert_eq!(convert(&mut adc, input(0) | REF_VDD), 0, "undriven pad");
    }

    #[test]
    fn unread_result_sets_the_overflow_flag_and_stop_drops_a_conversion() {
        let mut adc = adc();
        adc.write_u32(SINGLECTRL, input(2) | REF_VDD).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(13);
        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.tick_elapsed(13);
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLE | IF_SINGLEOF);
        adc.write_u32(IFC, IF_MASK).unwrap();
        adc.read_u32(SINGLEDATA).unwrap();

        adc.write_u32(CMD, CMD_SINGLESTART).unwrap();
        adc.write_u32(CMD, CMD_SINGLESTOP).unwrap();
        adc.tick_elapsed(1000);
        assert_eq!(
            adc.read_u32(IF).unwrap(),
            0,
            "a stopped conversion completes nothing"
        );
        adc.write_u32(IFS, IF_SINGLEOF).unwrap();
        assert_eq!(adc.read_u32(IF).unwrap(), IF_SINGLEOF, "IFS sets a flag");
    }

    #[test]
    fn unmodelled_modes_are_refused_and_reset_keeps_the_inputs() {
        let mut adc = adc();
        for (offset, value) in [
            (CMD, CMD_SCANSTART),
            (SINGLECTRL, SC_REP),
            (SINGLECTRL, SC_DIFF),
            (SINGLECTRL, 3 << 4),
            (SINGLECTRL, SC_PRSEN),
            (SINGLECTRL, 3 << 16),
            (SINGLECTRL, 6 << 16),
            (SINGLECTRL, input(8)),
            (SINGLECTRL, input(13)),
            (SINGLECTRL, 9 << 20),
            (0x38, 0),
        ] {
            assert!(
                adc.write_u32(offset, value).is_err(),
                "{offset:#x} <- {value:#x}"
            );
        }
        assert!(adc.write(CTRL, 0).is_err(), "byte store");
        assert!(!adc.set_adc_channel_input(8, 1000), "CH8 is not a pad");
        assert_eq!(adc.adc_channel_count(), Some(8));
        assert_eq!(adc.read_u32(CTRL).unwrap(), CTRL_RESET);
        assert_eq!(adc.read_u32(CAL).unwrap(), CAL_RESET);
        assert_eq!(adc.read_u32(BIASPROG).unwrap(), BIASPROG_RESET);

        adc.write_u32(CTRL, 3 << 8).unwrap();
        adc.on_system_reset();
        assert_eq!(adc.read_u32(CTRL).unwrap(), CTRL_RESET);
        assert_eq!(convert(&mut adc, input(2) | REF_VDD), 2048, "input kept");
    }

    #[test]
    fn family_masks_follow_the_gecko_sdk_headers() {
        // (family, CTRL, SINGLECTRL readback after writing all ones to the
        // bits the slice accepts: no REP/DIFF/OVS/PRSEN, REF VDD, INPUTSEL 2,
        // AT 0, PRSSEL all ones).
        let ctrl_ones = 0xffff_ffff;
        let sc = 0xf000_0000 | input(2) | REF_VDD | SC_ADJ_LEFT;
        for (family, ctrl, singlectrl, scanctrl) in [
            (Efm32s0AdcFamily::GG, 0x0f7f_7f3b, sc, 0xf1f7_ff37),
            (
                Efm32s0AdcFamily::G,
                0x0f1f_7f3b,
                sc & 0x7fff_ffff,
                0x71f7_ff37,
            ),
            (
                Efm32s0AdcFamily::ZG,
                0x1f7f_7f3b,
                sc & 0x3fff_ffff,
                0x31f7_ff37,
            ),
            (
                Efm32s0AdcFamily::HG,
                0x1f7f_7f3b,
                sc & 0x7fff_ffff,
                0x71f7_ff37,
            ),
        ] {
            let mut adc = Efm32s0Adc::new(family, 3300);
            adc.write_u32(CTRL, ctrl_ones).unwrap();
            assert_eq!(adc.read_u32(CTRL).unwrap(), ctrl, "{family:?}");
            adc.write_u32(SINGLECTRL, sc).unwrap();
            assert_eq!(adc.read_u32(SINGLECTRL).unwrap(), singlectrl, "{family:?}");
            adc.write_u32(SCANCTRL, 0xffff_ffff).unwrap();
            assert_eq!(adc.read_u32(SCANCTRL).unwrap(), scanctrl, "{family:?}");
            adc.write_u32(BIASPROG, 0xffff_ffff).unwrap();
            assert_eq!(adc.read_u32(BIASPROG).unwrap(), 0x0f4f, "{family:?}");
        }
        assert_eq!(Efm32s0AdcFamily::from_name("g"), Some(Efm32s0AdcFamily::G));
        assert_eq!(Efm32s0AdcFamily::from_name("tg"), None);
    }
}
