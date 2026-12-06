// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Kinetis 16-bit SAR ADC (ADC16), software-triggered single-ended slice.
//! The same block is ADC0/ADC1 on the K64 (MK64F12) and ADC0 on the KW41Z
//! (MKW41Z4). Register map and reset values: MCUXpresso `MK64F12.h` /
//! `MKW41Z4.h` `ADC_Type` and the MKW41Z4 CMSIS-SVD
//! (tests/fixtures/real_world/mkw41z4.svd).
//!
//! With SC2.ADTRG clear, a store to SC1A starts one conversion of SC1A.ADCH
//! (a store of ADCH = 31 aborts it). The result lands in RA and sets
//! SC1A.COCO; reading RA or storing SC1A clears COCO. SC1B only holds its
//! value: in software-trigger mode it never converts. The interrupt line is
//! `COCO & AIEN` of either SC1 register.
//!
//! Inputs: ADCH 0..23 select DADP0..3 and AD4..AD23. ADCH 4..7 select the
//! `a` or the `b` pad by CFG2.MUXSEL; input numbers 24..27 stand for
//! AD4b..AD7b, so a pad map names `channel: 24` for an SE4b pad. ADCH 29
//! (VREFSH) converts full scale and ADCH 30 (VREFSL) converts 0.
//!
//! The code is floor(V * 2^N / VREFH), clamped to 2^N - 1, where N is 8,
//! 12, 10 or 16 for CFG1.MODE 0..3. VREFH (or VALT, SC2.REFSEL = 1) is the
//! board's `vref_mv` (default 3300). Hardware averaging (SC3.AVGE) repeats
//! the conversion 4..32 times; a constant input gives the same code.
//!
//! Timing is an ASSUMPTION, not taken from a source in this tree and not
//! checked against silicon: 3 ADCK of start-up plus, per sample, a base
//! time (17 ADCK at 8-bit, 20 at 10/12-bit, 25 at 16-bit), a long-sample
//! adder (20/12/6/2 ADCK for ADLSTS 0..3 when ADLSMP is set) and 2 ADCK when
//! ADHSC is set, recalled from the K64 reference manual conversion-time
//! equation. The bus-clock adders and the ADACK first-conversion start-up
//! are omitted. ADCK is the bus clock (taken to be the CPU clock, so a bus
//! divider is ignored), bus / 2 or ADACK, divided by 2^ADIV. ADACK runs at
//! assumed typical fADACK values (5.2 MHz, 6.2 MHz with ADHSC, 2.4 MHz with
//! ADLPC, 4.0 MHz with both), recalled from Kinetis datasheets.
//!
//! Calibration: a store with SC3.CAL set runs for the time of one 32-sample
//! conversion, then clears CAL, leaves CALF clear and sets SC1A.COCO. A SC1A
//! store aborts it and sets CALF (write 1 to clear); stores to other
//! registers do not abort a conversion or calibration here. The
//! CLPx/CLMx registers keep their reset values; OFS, PG and MG are stored
//! but not applied to the result.
//!
//! Not modelled, refused on write: hardware triggers (SC2.ADTRG), the
//! compare function (SC2.ACFE), DMA (SC2.DMAEN), reserved REFSEL values,
//! continuous conversion (SC3.ADCO), differential mode (SC1.DIFF), ALTCLK
//! (CFG1.ADICLK = 2), the temperature sensor (ADCH 26), the bandgap (ADCH
//! 27) and the reserved inputs. The SIM clock gate is not modelled: the
//! converter runs with SIM_SCGC6 clear. Input voltages are set by the host;
//! no settling, noise or source impedance is modelled.

use crate::{Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::Cell;

/// AD0..AD23 plus AD4b..AD7b (inputs 24..27).
const INPUTS: usize = 28;
const MUX_B_FIRST: usize = 24;

const SC1_ADCH: u32 = 0x1f;
const SC1_DIFF: u32 = 1 << 5;
const SC1_AIEN: u32 = 1 << 6;
const SC1_COCO: u32 = 1 << 7;
const ADCH_VREFSH: u32 = 29;
const ADCH_VREFSL: u32 = 30;
const ADCH_DISABLED: u32 = 31;

const CFG1_ADLPC: u32 = 1 << 7;
const CFG1_ADLSMP: u32 = 1 << 4;
const CFG2_MUXSEL: u32 = 1 << 4;
const CFG2_ADHSC: u32 = 1 << 2;

const SC2_ADTRG: u32 = 1 << 6;
const SC2_ACFE: u32 = 1 << 5;
const SC2_DMAEN: u32 = 1 << 2;
const SC2_REFSEL: u32 = 0x3;
/// ACFGT, ACREN, REFSEL: the writable bits this slice stores.
const SC2_STORED: u32 = 0x1b;

const SC3_CAL: u32 = 1 << 7;
const SC3_CALF: u32 = 1 << 6;
const SC3_ADCO: u32 = 1 << 3;
/// AVGE and AVGS.
const SC3_AVG: u32 = 0x7;

/// OFS..CLM0 (0x28..0x6c), reset values from the MKW41Z4 SVD; 0x50 is
/// reserved.
const CAL_RESET: [u16; 18] = [
    0x0004, 0x8200, 0x8200, 0x000a, 0x0020, 0x0200, 0x0100, 0x0080, 0x0040, 0x0020, 0x0000, 0x000a,
    0x0020, 0x0200, 0x0100, 0x0080, 0x0040, 0x0020,
];
const CAL_FIRST: u64 = 0x28;
const CAL_RESERVED: u64 = 0x50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    Idle,
    /// Converting one input (an index into `inputs_mv`, or a VREFSH/VREFSL
    /// ADCH value).
    Convert(u32),
    Calibrate,
}

#[derive(Debug)]
pub struct KinetisAdc16 {
    vref_mv: u32,
    cpu_hz: u64,
    sc1: [u32; 2],
    coco: Cell<[bool; 2]>,
    cfg1: u32,
    cfg2: u32,
    result: [u16; 2],
    cv: [u32; 2],
    sc2: u32,
    sc3: u32,
    cal: [u16; 18],
    inputs_mv: [u16; INPUTS],
    job: Job,
    /// CPU cycles until the running job completes.
    remaining: u64,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl KinetisAdc16 {
    pub fn new(vref_mv: u32, cpu_hz: u64) -> Self {
        Self {
            vref_mv: vref_mv.max(1),
            cpu_hz: cpu_hz.max(1),
            sc1: [ADCH_DISABLED; 2],
            coco: Cell::new([false; 2]),
            cfg1: 0,
            cfg2: 0,
            result: [0; 2],
            cv: [0; 2],
            sc2: 0,
            sc3: 0,
            cal: CAL_RESET,
            inputs_mv: [0; INPUTS],
            job: Job::Idle,
            remaining: 0,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "kinetis ADC16 slice: {what}"
        )))
    }
    /// Register reset. The pad voltages and VREFH are not ADC register state
    /// and survive.
    fn reset(&mut self) {
        let mut fresh = Self::new(self.vref_mv, self.cpu_hz);
        fresh.inputs_mv = self.inputs_mv;
        fresh.refusal = self.refusal.take();
        *self = fresh;
    }
    fn resolution_bits(&self) -> u32 {
        match (self.cfg1 >> 2) & 3 {
            0 => 8,
            1 => 12,
            2 => 10,
            _ => 16,
        }
    }
    fn samples(&self) -> u64 {
        if self.sc3 & 0x4 == 0 {
            1
        } else {
            4 << (self.sc3 & 3)
        }
    }
    /// ADCK cycles of one job of `samples` samples.
    fn adck_cycles(&self, samples: u64) -> u64 {
        let base = match self.resolution_bits() {
            8 => 17,
            16 => 25,
            _ => 20,
        };
        let long_sample = if self.cfg1 & CFG1_ADLSMP != 0 {
            [20, 12, 6, 2][(self.cfg2 & 3) as usize]
        } else {
            0
        };
        let high_speed = if self.cfg2 & CFG2_ADHSC != 0 { 2 } else { 0 };
        3 + samples * (base + long_sample + high_speed)
    }
    /// CPU cycles of one job of `samples` samples.
    fn job_cycles(&self, samples: u64) -> u64 {
        let adck = self.adck_cycles(samples) << ((self.cfg1 >> 5) & 3);
        match self.cfg1 & 3 {
            0 => adck,
            1 => adck * 2,
            // ADICLK = 2 (ALTCLK) is refused on the CFG1 store.
            _ => {
                let khz: u64 = match (self.cfg1 & CFG1_ADLPC != 0, self.cfg2 & CFG2_ADHSC != 0) {
                    (false, false) => 5_200,
                    (false, true) => 6_200,
                    (true, false) => 2_400,
                    (true, true) => 4_000,
                };
                (adck * self.cpu_hz).div_ceil(khz * 1_000)
            }
        }
    }
    fn code(&self, input: u32) -> u16 {
        let full = (1u32 << self.resolution_bits()) - 1;
        let mv = match input {
            ADCH_VREFSH => self.vref_mv,
            ADCH_VREFSL => 0,
            i => u32::from(self.inputs_mv[i as usize]).min(self.vref_mv),
        };
        ((u64::from(mv) << self.resolution_bits()) / u64::from(self.vref_mv)).min(u64::from(full))
            as u16
    }
    /// The input SC1A selects, or a refusal for what this slice does not
    /// convert.
    fn input(&self, sc1: u32) -> SimResult<u32> {
        if sc1 & SC1_DIFF != 0 {
            return Self::refuse("differential mode (SC1.DIFF)");
        }
        match sc1 & SC1_ADCH {
            adch @ 4..=7 if self.cfg2 & CFG2_MUXSEL != 0 => Ok(adch - 4 + MUX_B_FIRST as u32),
            adch @ 0..=23 => Ok(adch),
            26 => Self::refuse("the temperature sensor (ADCH 26)"),
            27 => Self::refuse("the bandgap (ADCH 27)"),
            adch @ (ADCH_VREFSH | ADCH_VREFSL) => Ok(adch),
            adch => Self::refuse(&format!("reserved input ADCH {adch}")),
        }
    }
    fn set_coco(&self, n: usize, value: bool) {
        let mut coco = self.coco.get();
        coco[n] = value;
        self.coco.set(coco);
    }
    fn line(&self) -> bool {
        let coco = self.coco.get();
        (0..2).any(|n| coco[n] && self.sc1[n] & SC1_AIEN != 0)
    }
    fn read_reg(&self, offset: u64, clear: bool) -> u32 {
        match offset {
            0x00 | 0x04 => {
                let n = (offset / 4) as usize;
                self.sc1[n] | if self.coco.get()[n] { SC1_COCO } else { 0 }
            }
            0x08 => self.cfg1,
            0x0c => self.cfg2,
            0x10 | 0x14 => {
                let n = ((offset - 0x10) / 4) as usize;
                if clear {
                    self.set_coco(n, false);
                }
                u32::from(self.result[n])
            }
            0x18 | 0x1c => self.cv[((offset - 0x18) / 4) as usize],
            0x20 => {
                let busy = matches!(self.job, Job::Convert(_));
                self.sc2 | if busy { 1 << 7 } else { 0 }
            }
            0x24 => self.sc3,
            CAL_RESERVED => 0,
            CAL_FIRST..=0x6c => u32::from(self.cal[((offset - CAL_FIRST) / 4) as usize]),
            _ => 0,
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            0x00 => {
                let input = match value & SC1_ADCH {
                    ADCH_DISABLED => None,
                    _ => Some(self.input(value)?),
                };
                self.sc1[0] = value & (SC1_AIEN | SC1_DIFF | SC1_ADCH);
                self.set_coco(0, false);
                if self.job == Job::Calibrate {
                    // A SC1A store aborts calibration and sets CALF.
                    self.sc3 = (self.sc3 & !SC3_CAL) | SC3_CALF;
                }
                // It also aborts a running conversion; with ADCH 31 nothing
                // replaces it.
                self.job = match input {
                    Some(input) => {
                        self.remaining = self.job_cycles(self.samples());
                        Job::Convert(input)
                    }
                    None => Job::Idle,
                };
            }
            0x04 => {
                if value & SC1_DIFF != 0 {
                    return Self::refuse("differential mode (SC1.DIFF)");
                }
                self.sc1[1] = value & (SC1_AIEN | SC1_ADCH);
                self.set_coco(1, false);
            }
            0x08 => {
                if value & 3 == 2 {
                    return Self::refuse("ALTCLK (CFG1.ADICLK = 2)");
                }
                self.cfg1 = value & 0xff;
            }
            0x0c => self.cfg2 = value & 0x1f,
            0x18 | 0x1c => self.cv[((offset - 0x18) / 4) as usize] = value & 0xffff,
            0x20 => {
                if value & SC2_ADTRG != 0 {
                    return Self::refuse("hardware triggers (SC2.ADTRG)");
                }
                if value & SC2_ACFE != 0 {
                    return Self::refuse("the compare function (SC2.ACFE)");
                }
                if value & SC2_DMAEN != 0 {
                    return Self::refuse("DMA (SC2.DMAEN)");
                }
                if value & SC2_REFSEL > 1 {
                    return Self::refuse("reserved SC2.REFSEL");
                }
                self.sc2 = value & SC2_STORED;
            }
            0x24 => {
                if value & SC3_ADCO != 0 {
                    return Self::refuse("continuous conversion (SC3.ADCO)");
                }
                let calf = if value & SC3_CALF != 0 {
                    0
                } else {
                    self.sc3 & SC3_CALF
                };
                self.sc3 = (self.sc3 & SC3_CAL) | calf | (value & SC3_AVG);
                if value & SC3_CAL != 0 && self.job != Job::Calibrate {
                    self.sc3 |= SC3_CAL;
                    self.set_coco(0, false);
                    self.remaining = self.job_cycles(32);
                    self.job = Job::Calibrate;
                }
            }
            CAL_RESERVED => {}
            CAL_FIRST..=0x6c => self.cal[((offset - CAL_FIRST) / 4) as usize] = value as u16,
            // RA and RB are read-only.
            0x10 | 0x14 => {}
            _ => return Self::refuse("store outside the ADC16 register file"),
        }
        Ok(())
    }
    fn complete(&mut self) {
        match self.job {
            Job::Idle => {}
            Job::Convert(input) => self.result[0] = self.code(input),
            Job::Calibrate => self.sc3 &= !SC3_CAL,
        }
        self.job = Job::Idle;
        self.set_coco(0, true);
    }
    fn checked(&mut self, result: SimResult<()>) -> SimResult<()> {
        if let Err(e) = &result {
            self.refusal.get_or_insert_with(|| e.to_string());
        }
        result
    }
}

impl Peripheral for KinetisAdc16 {
    fn on_system_reset(&mut self) {
        self.reset();
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        let aligned = offset & !3;
        // Only the low byte of RA/RB clears COCO.
        let clear = offset == aligned;
        Ok((self.read_reg(aligned, clear) >> (8 * (offset - aligned))) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3, true))
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        let r = Self::refuse("byte stores (ADC16 registers are word-wide)");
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
        self.sc1.iter().any(|sc1| sc1 & SC1_AIEN != 0)
    }
    fn legacy_tick_dynamic(&self) -> bool {
        true
    }
    fn legacy_tick_active(&self) -> bool {
        self.job != Job::Idle || self.line()
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        if self.job != Job::Idle {
            if cycles >= self.remaining {
                self.complete();
            } else {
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
        serde_json::json!({"peripheral": "kinetis_adc16", "sc1": self.sc1,
            "coco": self.coco.get(), "cfg1": self.cfg1, "cfg2": self.cfg2,
            "r": self.result, "sc2": self.sc2, "sc3": self.sc3,
            "job": format!("{:?}", self.job), "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SC1A: u64 = 0x00;
    const SC1B: u64 = 0x04;
    const CFG1: u64 = 0x08;
    const CFG2: u64 = 0x0c;
    const RA: u64 = 0x10;
    const SC2: u64 = 0x20;
    const SC3: u64 = 0x24;
    const PG: u64 = 0x2c;
    const CLM0: u64 = 0x6c;

    /// 48 MHz CPU, 3.3 V VREFH, AD5 = 1.65 V, AD4b = 3.3 V.
    fn adc() -> KinetisAdc16 {
        let mut adc = KinetisAdc16::new(3300, 48_000_000);
        assert!(adc.set_adc_channel_input(5, 1650));
        assert!(adc.set_adc_channel_input(24, 3300));
        adc
    }

    fn coco(adc: &KinetisAdc16) -> bool {
        adc.peek(SC1A).unwrap() & SC1_COCO as u8 != 0
    }

    #[test]
    fn reset_values_match_the_svd() {
        let adc = adc();
        assert_eq!(adc.peek(SC1A), Some(0x1f));
        assert_eq!(adc.peek(SC1B), Some(0x1f));
        assert_eq!(adc.read_u32(0x28).unwrap(), 0x4);
        assert_eq!(adc.read_u32(PG).unwrap(), 0x8200);
        assert_eq!(adc.read_u32(0x34).unwrap(), 0xa);
        assert_eq!(adc.read_u32(CLM0).unwrap(), 0x20);
    }

    #[test]
    fn sc1a_store_converts_with_mode_resolution_and_bus_timing() {
        let mut adc = adc();
        // 12-bit, bus clock: 3 + 20 = 23 ADCK = 23 CPU cycles.
        adc.write_u32(CFG1, 1 << 2).unwrap();
        adc.write_u32(SC1A, 5).unwrap();
        adc.tick_elapsed(22);
        assert!(!coco(&adc), "one cycle early");
        assert_eq!(adc.read_u32(SC2).unwrap() & 0x80, 0x80, "ADACT while busy");
        adc.tick_elapsed(1);
        assert!(coco(&adc));
        assert_eq!(adc.read_u32(RA).unwrap(), 2048);
        assert!(!coco(&adc), "the RA read clears COCO");

        // 16-bit, bus / 2, ADIV = 4: (3 + 25) * 2 * 4 = 224 CPU cycles.
        adc.write_u32(CFG1, (2 << 5) | (3 << 2) | 1).unwrap();
        adc.write_u32(SC1A, 5).unwrap();
        adc.tick_elapsed(223);
        assert!(!coco(&adc));
        adc.tick_elapsed(1);
        assert_eq!(adc.read_u32(RA).unwrap(), 32768);

        // 8-bit and 10-bit full scale clamp to 2^N - 1.
        for (mode, full) in [(0, 255), (2, 1023)] {
            adc.write_u32(CFG1, mode << 2).unwrap();
            adc.write_u32(SC1A, ADCH_VREFSH).unwrap();
            adc.tick_elapsed(1_000);
            assert_eq!(adc.read_u32(RA).unwrap(), full);
        }
        adc.write_u32(SC1A, ADCH_VREFSL).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(adc.read_u32(RA).unwrap(), 0);
    }

    #[test]
    fn muxsel_picks_the_b_pad() {
        let mut adc = adc();
        adc.write_u32(CFG1, 1 << 2).unwrap();
        adc.write_u32(SC1A, 4).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(adc.read_u32(RA).unwrap(), 0, "AD4a is unrouted");
        adc.write_u32(CFG2, CFG2_MUXSEL).unwrap();
        adc.write_u32(SC1A, 4).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(adc.read_u32(RA).unwrap(), 4095, "AD4b is input 24");
    }

    #[test]
    fn adack_averaging_and_long_sample_stretch_the_conversion() {
        let mut adc = adc();
        // ADACK at 5.2 MHz, 12-bit, 4 samples, ADLSMP with ADLSTS = 0:
        // 3 + 4 * 40 = 163 ADCK = ceil(163 * 48 / 5.2) = 1505 CPU cycles.
        adc.write_u32(CFG1, CFG1_ADLSMP | (1 << 2) | 3).unwrap();
        adc.write_u32(SC3, 0x4).unwrap();
        adc.write_u32(SC1A, 5).unwrap();
        adc.tick_elapsed(1504);
        assert!(!coco(&adc));
        adc.tick_elapsed(1);
        assert_eq!(
            adc.read_u32(RA).unwrap(),
            2048,
            "a constant input averages to itself"
        );
    }

    #[test]
    fn interrupt_line_is_coco_and_aien() {
        let mut adc = adc();
        adc.write_u32(SC1A, SC1_AIEN | 5).unwrap();
        assert!(adc.tick_elapsed(10_000).irq);
        assert_eq!(adc.irq_line_level(), Some(true));
        adc.read_u32(RA).unwrap();
        assert_eq!(adc.irq_line_level(), Some(false));
    }

    #[test]
    fn sc1a_store_aborts_and_sc1b_never_converts() {
        let mut adc = adc();
        adc.write_u32(SC1B, 5).unwrap();
        adc.tick_elapsed(10_000);
        assert_eq!(
            adc.peek(SC1B).unwrap() & 0x80,
            0,
            "software mode ignores SC1B"
        );
        adc.write_u32(SC1A, 5).unwrap();
        adc.write_u32(SC1A, ADCH_DISABLED).unwrap();
        adc.tick_elapsed(10_000);
        assert!(!coco(&adc), "ADCH 31 aborts the conversion");
    }

    #[test]
    fn calibration_clears_cal_and_sets_coco() {
        let mut adc = adc();
        adc.write_u32(SC3, SC3_CAL | 0x7).unwrap();
        assert_eq!(adc.read_u32(SC3).unwrap(), SC3_CAL | 0x7);
        // 3 + 32 * 17 ADCK at the reset 8-bit bus-clock setting.
        let cycles = 3 + 32 * 17;
        adc.tick_elapsed(cycles - 1);
        assert!(!coco(&adc));
        adc.tick_elapsed(1);
        assert!(coco(&adc));
        assert_eq!(adc.read_u32(SC3).unwrap(), 0x7, "CAL clear, CALF clear");
        adc.write_u32(PG, 0x81f0).unwrap();
        assert_eq!(adc.read_u32(PG).unwrap(), 0x81f0);

        adc.write_u32(SC3, SC3_CAL).unwrap();
        adc.write_u32(SC1A, 5).unwrap();
        assert_eq!(adc.read_u32(SC3).unwrap(), SC3_CALF, "SC1A store aborts");
        adc.write_u32(SC3, SC3_CALF).unwrap();
        assert_eq!(adc.read_u32(SC3).unwrap(), 0, "CALF is write-1-to-clear");
    }

    #[test]
    fn unmodelled_modes_are_refused_and_reset_keeps_the_inputs() {
        let mut adc = adc();
        for (offset, value) in [
            (SC1A, SC1_DIFF | 5),
            (SC1A, 26),
            (SC1A, 27),
            (SC1A, 24),
            (SC1A, 28),
            (SC1B, SC1_DIFF),
            (CFG1, 2),
            (SC2, SC2_ADTRG),
            (SC2, SC2_ACFE),
            (SC2, SC2_DMAEN),
            (SC2, 2),
            (SC3, SC3_ADCO),
            (0x70, 0),
        ] {
            assert!(
                adc.write_u32(offset, value).is_err(),
                "{offset:#x} = {value:#x}"
            );
        }
        assert!(adc.write(CFG1, 0).is_err(), "byte store");
        assert!(!adc.set_adc_channel_input(28, 1000));
        assert_eq!(adc.adc_channel_count(), Some(28));

        adc.write_u32(CFG1, 1 << 2).unwrap();
        adc.on_system_reset();
        assert_eq!(adc.read_u32(CFG1).unwrap(), 0);
        adc.write_u32(CFG1, 1 << 2).unwrap();
        adc.write_u32(SC1A, 5).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(adc.read_u32(RA).unwrap(), 2048, "input kept across reset");
    }
}
