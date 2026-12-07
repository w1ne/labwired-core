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
//!
//! Scheduling: with the `event-scheduler` feature and a bus [`CycleClock`]
//! attached, the model leaves the per-cycle walk. The store that starts a
//! job arms one event at the cycle the walk's countdown would reach zero;
//! `on_event` completes the job there and, while `COCO & AIEN` holds,
//! re-pends the line every cycle, as the walk's `tick_elapsed` does. Without
//! a clock (feature off, a hand-built bus, `force_legacy_walk`) the job
//! counts down in `tick_elapsed`.
//!
//! S32K1 layout (`layout: s32k1`, ADC0 of the S32K118): the same converter
//! behind a different register map, from NXP `S32K118_ADC.h` (hal_nxp):
//! SC1A..SC1P at 0x00..0x3c, CFG1 0x40, CFG2 0x44, RA..RP 0x48..0x84, CV1/2
//! 0x88/0x8c, SC2 0x90, SC3 0x94 and 21 calibration registers 0x98..0xe8.
//! SC1C..SC1P only hold their value, as SC1B does. The ADCH encoding is the
//! ADC16 one (S32K1 SDK RTM 4.0.2 `adc_driver.h`: AD0..AD15 = 0..15, TEMP
//! 0x1a, BANDGAP 0x1b, VREFSH 0x1d, VREFSL 0x1e, disabled 0x1f); ADCH 16..25
//! and 28 (absent or internal inputs) are refused. There is no SC1.DIFF,
//! CFG2.MUXSEL or SC3.CALF; a SC1A store aborts calibration without a flag.
//! CFG1.MODE 3 is reserved and refused, and ADICLK other than 0 is refused
//! (the S32K118 SDK feature header has only ADC_CLK_ALT_1). CFG2 is SMPLTS,
//! reset 0x0c; UG resets to 4 (`S32K118_features.h`); the other calibration
//! registers read 0 until written (reset values not sourced). Timing is an
//! ASSUMPTION, not checked against silicon: per sample (SMPLTS + 1) + N + 2
//! ADCK, N = resolution bits; ADCK is `cpu_hz` / 2^ADIV (the PCC clock
//! source is not modelled).

use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::Cell;

/// AD0..AD23 plus AD4b..AD7b (inputs 24..27).
const INPUTS: usize = 28;
/// AD0..AD15 on the S32K1 layout.
const S32K1_INPUTS: usize = 16;
/// SC1A..SC1P; the ADC16 layout has SC1A and SC1B.
const SC1_MAX: usize = 16;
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
/// BASE_OFS..CLP9_OFS (0x98..0xe8) on the S32K1 layout; UG (0xb0) resets
/// to 4.
const S32K1_CAL_RESET: [u16; 21] = {
    let mut r = [0; 21];
    r[6] = 4;
    r
};

/// Register map of the converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adc16Layout {
    /// Kinetis ADC16 (MK64F12, MKW41Z4).
    Kinetis,
    /// S32K1 ADC (S32K118).
    S32k1,
}

/// A register, independent of the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reg {
    Sc1(usize),
    Cfg1,
    Cfg2,
    R(usize),
    Cv(usize),
    Sc2,
    Sc3,
    Cal(usize),
    /// Reads 0, stores ignored.
    Reserved,
    Outside,
}

impl Adc16Layout {
    fn reg(self, offset: u64) -> Reg {
        let word = |base: u64| ((offset - base) / 4) as usize;
        match (self, offset) {
            (Self::Kinetis, 0x00 | 0x04) => Reg::Sc1(word(0)),
            (Self::Kinetis, 0x08) => Reg::Cfg1,
            (Self::Kinetis, 0x0c) => Reg::Cfg2,
            (Self::Kinetis, 0x10 | 0x14) => Reg::R(word(0x10)),
            (Self::Kinetis, 0x18 | 0x1c) => Reg::Cv(word(0x18)),
            (Self::Kinetis, 0x20) => Reg::Sc2,
            (Self::Kinetis, 0x24) => Reg::Sc3,
            (Self::Kinetis, CAL_RESERVED) => Reg::Reserved,
            (Self::Kinetis, CAL_FIRST..=0x6c) => Reg::Cal(word(CAL_FIRST)),
            // The S32K1 arms below are ranges, so refuse a misaligned word here.
            (Self::S32k1, o) if o % 4 != 0 => Reg::Outside,
            (Self::S32k1, 0x00..=0x3c) => Reg::Sc1(word(0)),
            (Self::S32k1, 0x40) => Reg::Cfg1,
            (Self::S32k1, 0x44) => Reg::Cfg2,
            (Self::S32k1, 0x48..=0x84) => Reg::R(word(0x48)),
            (Self::S32k1, 0x88 | 0x8c) => Reg::Cv(word(0x88)),
            (Self::S32k1, 0x90) => Reg::Sc2,
            (Self::S32k1, 0x94) => Reg::Sc3,
            (Self::S32k1, 0x98..=0xe8) => Reg::Cal(word(0x98)),
            _ => Reg::Outside,
        }
    }
    /// SC1n / Rn channel slots the layout exposes.
    fn sc1_slots(self) -> usize {
        match self {
            Self::Kinetis => 2,
            Self::S32k1 => SC1_MAX,
        }
    }
    fn inputs(self) -> usize {
        match self {
            Self::Kinetis => INPUTS,
            Self::S32k1 => S32K1_INPUTS,
        }
    }
}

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
    layout: Adc16Layout,
    vref_mv: u32,
    cpu_hz: u64,
    sc1: [u32; SC1_MAX],
    coco: Cell<[bool; 2]>,
    cfg1: u32,
    cfg2: u32,
    result: [u16; 2],
    cv: [u32; 2],
    sc2: u32,
    sc3: u32,
    /// Calibration registers; the ADC16 layout uses the first 18.
    cal: [u16; 21],
    inputs_mv: [u16; INPUTS],
    job: Job,
    /// CPU cycles until the running job completes.
    remaining: u64,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
    /// Bus clock; `Some` (with `event-scheduler`) puts the model on the
    /// scheduler.
    clock: Option<CycleClock>,
    /// Event token of the current job; bumped on every job start, abort and
    /// reset so a superseded event does nothing.
    generation: u32,
    /// `(delay, token)` the bus drains after a store.
    pending_events: Vec<(u64, u32)>,
}

impl KinetisAdc16 {
    pub fn new(vref_mv: u32, cpu_hz: u64) -> Self {
        Self::with_layout(Adc16Layout::Kinetis, vref_mv, cpu_hz)
    }
    pub fn with_layout(layout: Adc16Layout, vref_mv: u32, cpu_hz: u64) -> Self {
        let mut cal = [0; 21];
        match layout {
            Adc16Layout::Kinetis => cal[..18].copy_from_slice(&CAL_RESET),
            Adc16Layout::S32k1 => cal = S32K1_CAL_RESET,
        }
        Self {
            layout,
            vref_mv: vref_mv.max(1),
            cpu_hz: cpu_hz.max(1),
            sc1: [ADCH_DISABLED; SC1_MAX],
            coco: Cell::new([false; 2]),
            cfg1: 0,
            cfg2: match layout {
                Adc16Layout::Kinetis => 0,
                Adc16Layout::S32k1 => 0x0c,
            },
            result: [0; 2],
            cv: [0; 2],
            sc2: 0,
            sc3: 0,
            cal,
            inputs_mv: [0; INPUTS],
            job: Job::Idle,
            remaining: 0,
            refusal: None,
            clock: None,
            generation: 0,
            pending_events: Vec::new(),
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "kinetis ADC16 slice: {what}"
        )))
    }
    fn s32k1(&self) -> bool {
        self.layout == Adc16Layout::S32k1
    }
    /// Register reset. The pad voltages and VREFH are not ADC register state
    /// and survive.
    fn reset(&mut self) {
        let mut fresh = Self::with_layout(self.layout, self.vref_mv, self.cpu_hz);
        fresh.inputs_mv = self.inputs_mv;
        fresh.refusal = self.refusal.take();
        fresh.clock = self.clock.take();
        fresh.generation = self.generation;
        *self = fresh;
        self.arm();
    }
    fn scheduler_mode(&self) -> bool {
        cfg!(feature = "event-scheduler") && self.clock.is_some()
    }
    /// Supersede any armed event and, in scheduler mode, arm the completion
    /// of the running job. The walk completes a job on the `remaining`-th
    /// tick after the start store; the bus adds one cycle to a store's
    /// delay, so the event fires on that same cycle.
    fn arm(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending_events.clear();
        if self.scheduler_mode() && self.job != Job::Idle {
            self.pending_events
                .push((self.remaining.saturating_sub(1), self.generation));
        }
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
        if self.s32k1() {
            let per_sample =
                u64::from(self.cfg2 & 0xff) + 1 + u64::from(self.resolution_bits()) + 2;
            return samples * per_sample;
        }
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
        if self.s32k1() {
            // ADICLK other than 0 is refused on the CFG1 store.
            return adck;
        }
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
        if self.s32k1() {
            return match sc1 & SC1_ADCH {
                adch @ 0..=15 => Ok(adch),
                26 => Self::refuse("the temperature sensor (ADCH 0x1a)"),
                27 => Self::refuse("the bandgap (ADCH 0x1b)"),
                adch @ (ADCH_VREFSH | ADCH_VREFSL) => Ok(adch),
                adch => Self::refuse(&format!("internal or absent input ADCH {adch}")),
            };
        }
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
        let coco = self.coco.get();
        match self.layout.reg(offset) {
            Reg::Sc1(n) => {
                self.sc1[n]
                    | if coco.get(n) == Some(&true) {
                        SC1_COCO
                    } else {
                        0
                    }
            }
            Reg::Cfg1 => self.cfg1,
            Reg::Cfg2 => self.cfg2,
            Reg::R(n) if n < 2 => {
                if clear {
                    self.set_coco(n, false);
                }
                u32::from(self.result[n])
            }
            Reg::Cv(n) => self.cv[n],
            Reg::Sc2 => {
                let busy = matches!(self.job, Job::Convert(_));
                self.sc2 | if busy { 1 << 7 } else { 0 }
            }
            Reg::Sc3 => self.sc3,
            Reg::Cal(i) => u32::from(self.cal[i]),
            Reg::R(_) | Reg::Reserved | Reg::Outside => 0,
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let s32k1 = self.s32k1();
        match self.layout.reg(offset) {
            Reg::Sc1(0) => {
                let input = match value & SC1_ADCH {
                    ADCH_DISABLED => None,
                    _ => Some(self.input(value)?),
                };
                let diff = if s32k1 { 0 } else { SC1_DIFF };
                self.sc1[0] = value & (SC1_AIEN | diff | SC1_ADCH);
                self.set_coco(0, false);
                if self.job == Job::Calibrate {
                    // A SC1A store aborts calibration and sets CALF (the
                    // S32K1 has no CALF).
                    let calf = if s32k1 { 0 } else { SC3_CALF };
                    self.sc3 = (self.sc3 & !SC3_CAL) | calf;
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
                self.arm();
            }
            Reg::Sc1(n) => {
                if !s32k1 && value & SC1_DIFF != 0 {
                    return Self::refuse("differential mode (SC1.DIFF)");
                }
                self.sc1[n] = value & (SC1_AIEN | SC1_ADCH);
                if n < 2 {
                    self.set_coco(n, false);
                }
            }
            Reg::Cfg1 if s32k1 => {
                if value & 3 != 0 {
                    return Self::refuse("ADICLK other than ALTCLK1 (CFG1.ADICLK != 0)");
                }
                if (value >> 2) & 3 == 3 {
                    return Self::refuse("reserved CFG1.MODE 3");
                }
                // CLRLTRG (bit 8) clears trigger latches; none are modelled.
                self.cfg1 = value & 0x6c;
            }
            Reg::Cfg1 => {
                if value & 3 == 2 {
                    return Self::refuse("ALTCLK (CFG1.ADICLK = 2)");
                }
                self.cfg1 = value & 0xff;
            }
            Reg::Cfg2 if s32k1 => self.cfg2 = value & 0xff,
            Reg::Cfg2 => self.cfg2 = value & 0x1f,
            Reg::Cv(n) => self.cv[n] = value & 0xffff,
            Reg::Sc2 => {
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
            Reg::Sc3 => {
                if value & SC3_ADCO != 0 {
                    return Self::refuse("continuous conversion (SC3.ADCO)");
                }
                let calf = if s32k1 || value & SC3_CALF != 0 {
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
                    self.arm();
                }
            }
            Reg::Reserved => {}
            Reg::Cal(i) => self.cal[i] = value as u16,
            // The result registers are read-only.
            Reg::R(_) => {}
            Reg::Outside => return Self::refuse("store outside the ADC16 register file"),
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
        !self.scheduler_mode() && (self.job != Job::Idle || self.line())
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        // The event chain owns the job in scheduler mode; a stray walk call
        // must not complete it a second time.
        if self.scheduler_mode() {
            return PeripheralTickResult::default();
        }
        self.tick_elapsed_forced(cycles)
    }
    fn tick_elapsed_forced(&mut self, cycles: u64) -> PeripheralTickResult {
        if self.job != Job::Idle {
            if cycles >= self.remaining {
                self.complete();
            } else {
                self.remaining -= cycles;
            }
        }
        PeripheralTickResult::with_irq(self.line())
    }
    fn needs_legacy_walk(&self) -> bool {
        !self.scheduler_mode()
    }
    fn uses_scheduler(&self) -> bool {
        self.scheduler_mode()
    }
    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }
    fn force_legacy_walk(&mut self) -> bool {
        self.clock = None;
        // Drop the scheduler token and any queued event. `remaining` is
        // untouched, so this is only safe before execution starts (the
        // contract for `force_legacy_walk`); a mid-job switch would leave the
        // full countdown to run out again in `tick_elapsed`.
        self.generation = self.generation.wrapping_add(1);
        self.pending_events.clear();
        true
    }
    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        std::mem::take(&mut self.pending_events)
    }
    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if !self.scheduler_mode() || event_token != self.generation {
            return crate::sched::EventResult::default();
        }
        // The first event of a generation is the job's completion cycle.
        // Every job start or abort bumps the generation, and each of them
        // also clears SC1A.COCO, so the line can only rise here.
        if self.job != Job::Idle {
            self.complete();
        }
        // Re-pend while the level holds, as the walk does on every tick; an
        // RA read or a SC1A store drops it and ends the chain.
        let line = self.line();
        crate::sched::EventResult {
            raise_own_irq: line,
            reschedule_delay: line.then_some(1),
            ..Default::default()
        }
    }
    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        if usize::from(channel) >= self.layout.inputs() {
            return false;
        }
        match self.inputs_mv.get_mut(usize::from(channel)) {
            Some(input) => {
                *input = millivolts;
                true
            }
            None => false,
        }
    }
    fn adc_channel_count(&self) -> Option<u8> {
        Some(self.layout.inputs() as u8)
    }
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"peripheral": "kinetis_adc16",
            "sc1": &self.sc1[..self.layout.sc1_slots()],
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
        // Two SC1n slots, as before the S32K1 layout existed.
        assert_eq!(adc.snapshot()["sc1"].as_array().unwrap().len(), 2);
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

    mod s32k1 {
        use super::super::*;

        const SC1A: u64 = 0x00;
        const SC1C: u64 = 0x08;
        const CFG1: u64 = 0x40;
        const CFG2: u64 = 0x44;
        const RA: u64 = 0x48;
        const SC2: u64 = 0x90;
        const SC3: u64 = 0x94;
        const UG: u64 = 0xb0;
        const CLP9_OFS: u64 = 0xe8;

        /// 48 MHz CPU, 5 V VREFH, AD15 = 2.5 V.
        fn adc() -> KinetisAdc16 {
            let mut adc = KinetisAdc16::with_layout(Adc16Layout::S32k1, 5000, 48_000_000);
            assert!(adc.set_adc_channel_input(15, 2500));
            adc
        }

        #[test]
        fn reset_values_and_input_count() {
            let mut adc = adc();
            assert_eq!(adc.read_u32(SC1A).unwrap(), 0x1f);
            assert_eq!(adc.read_u32(0x3c).unwrap(), 0x1f, "SC1P");
            assert_eq!(adc.read_u32(CFG2).unwrap(), 0x0c, "SMPLTS resets to 12");
            assert_eq!(adc.read_u32(UG).unwrap(), 4);
            assert_eq!(adc.read_u32(CLP9_OFS).unwrap(), 0);
            assert_eq!(adc.adc_channel_count(), Some(16));
            assert!(!adc.set_adc_channel_input(16, 1000), "AD16 is not bonded");
        }

        #[test]
        fn sc1a_converts_into_ra_with_smplts_timing() {
            let mut adc = adc();
            adc.write_u32(CFG1, 1 << 2).unwrap(); // 12-bit, ADIV 1
            adc.write_u32(CFG2, 3).unwrap(); // SMPLTS 3
            adc.write_u32(SC1A, 15 | SC1_AIEN).unwrap();
            assert_ne!(adc.read_u32(SC2).unwrap() & (1 << 7), 0, "ADACT");
            // (3 + 1) + 12 + 2 = 18 ADCK.
            adc.tick_elapsed(17);
            assert_eq!(adc.read_u32(SC1A).unwrap() & SC1_COCO, 0);
            assert!(adc.tick_elapsed(1).irq);
            assert_eq!(adc.read_u32(SC1A).unwrap(), 15 | SC1_AIEN | SC1_COCO);
            assert_eq!(adc.read_u32(RA).unwrap(), 2048, "2.5 V on 5 V");
            assert_eq!(
                adc.read_u32(SC1A).unwrap() & SC1_COCO,
                0,
                "RA read clears COCO"
            );
            // VREFSH / VREFSL keep the ADC16 codes.
            adc.write_u32(SC1A, ADCH_VREFSH).unwrap();
            adc.tick_elapsed(100);
            assert_eq!(adc.read_u32(RA).unwrap(), 4095);
            // 8-bit with ADIV /4: (12 + 1 + 8 + 2) * 4 = 92 CPU cycles.
            adc.write_u32(CFG1, 2 << 5).unwrap();
            adc.write_u32(CFG2, 12).unwrap();
            adc.write_u32(SC1A, 15).unwrap();
            adc.tick_elapsed(91);
            assert_eq!(adc.read_u32(SC1A).unwrap() & SC1_COCO, 0);
            adc.tick_elapsed(1);
            assert_eq!(adc.read_u32(RA).unwrap(), 128);
        }

        #[test]
        fn sc1c_holds_and_never_converts() {
            let mut adc = adc();
            adc.write_u32(SC1C, 15 | SC1_AIEN).unwrap();
            adc.tick_elapsed(1000);
            assert_eq!(adc.read_u32(SC1C).unwrap(), 15 | SC1_AIEN);
            assert_eq!(adc.read_u32(0x50).unwrap(), 0, "RC");
            assert!(!adc.line());
        }

        #[test]
        fn calibration_ends_with_coco_and_an_abort_sets_no_calf() {
            let mut adc = adc();
            adc.write_u32(SC3, SC3_CAL).unwrap();
            assert_eq!(adc.read_u32(SC3).unwrap(), SC3_CAL);
            adc.tick_elapsed(100_000);
            assert_eq!(adc.read_u32(SC3).unwrap(), 0);
            assert_ne!(adc.read_u32(SC1A).unwrap() & SC1_COCO, 0);
            adc.write_u32(SC3, SC3_CAL).unwrap();
            adc.write_u32(SC1A, ADCH_DISABLED).unwrap();
            assert_eq!(adc.read_u32(SC3).unwrap(), 0, "abort clears CAL, no CALF");
            // A CALF-position write is not stored.
            adc.write_u32(SC3, SC3_CALF).unwrap();
            assert_eq!(adc.read_u32(SC3).unwrap(), 0);
        }

        #[test]
        fn absent_inputs_and_reserved_modes_are_refused() {
            let mut adc = adc();
            for adch in [16, 21, 25, 28] {
                assert!(adc.write_u32(SC1A, adch).is_err(), "ADCH {adch}");
            }
            assert!(adc.write_u32(SC1A, 0x1a).is_err(), "temperature sensor");
            assert!(adc.write_u32(SC1A, 0x1b).is_err(), "bandgap");
            assert!(adc.write_u32(CFG1, 3 << 2).is_err(), "MODE 3");
            assert!(adc.write_u32(CFG1, 1).is_err(), "ADICLK 1");
            assert!(adc.write_u32(0xec, 0).is_err(), "past CLP9_OFS");
            for misaligned in [0x01, 0x4a, 0x9a] {
                assert!(adc.write_u32(misaligned, 0).is_err(), "{misaligned:#x}");
            }
            assert_eq!(adc.snapshot()["sc1"].as_array().unwrap().len(), 16);
            // SC1.DIFF has no meaning here; bit 5 is dropped, not refused.
            adc.write_u32(SC1A, SC1_DIFF | 15).unwrap();
            assert_eq!(adc.read_u32(SC1A).unwrap() & SC1_DIFF, 0);
        }
    }

    #[test]
    fn without_a_clock_the_model_stays_on_the_walk() {
        let mut adc = adc();
        assert!(!adc.uses_scheduler());
        assert!(adc.needs_legacy_walk());
        adc.write_u32(SC1A, 5).unwrap();
        assert!(adc.take_scheduled_events().is_empty());
        assert!(adc.legacy_tick_active());
    }

    /// Drives a scheduler-mode ADC the way `Machine` and `SystemBus` do at
    /// tick interval 1: a store at cycle `c` runs with the bus at `c - 1`,
    /// its events land at `c - 1 + 1 + delay`, and a rescheduled event lands
    /// at `c + delay`. Records the cycles the own line is pended.
    #[cfg(feature = "event-scheduler")]
    struct SchedHarness {
        adc: KinetisAdc16,
        bus: crate::bus::SystemBus,
        events: Vec<(u64, u32)>,
        pends: Vec<u64>,
    }

    #[cfg(feature = "event-scheduler")]
    impl SchedHarness {
        fn new() -> Self {
            let mut adc = adc();
            adc.attach_cycle_clock(CycleClock::default());
            assert!(adc.uses_scheduler());
            assert!(!adc.needs_legacy_walk(), "ADC0 must not force the walk");
            Self {
                adc,
                bus: crate::bus::SystemBus::new(),
                events: Vec::new(),
                pends: Vec::new(),
            }
        }
        fn write(&mut self, cycle: u64, offset: u64, value: u32) {
            self.adc.sync_to(cycle - 1);
            self.adc.write_u32(offset, value).unwrap();
            for (delay, token) in self.adc.take_scheduled_events() {
                self.events.push((cycle + delay, token));
            }
        }
        fn step(&mut self, cycle: u64) {
            let due: Vec<(u64, u32)> = self
                .events
                .iter()
                .copied()
                .filter(|(d, _)| *d <= cycle)
                .collect();
            self.events.retain(|(d, _)| *d > cycle);
            let mut sched = crate::sched::EventScheduler::new();
            sched.advance_to(cycle);
            for (_, token) in due {
                let res = self.adc.on_event(token, &mut sched, &mut self.bus);
                if res.raise_own_irq {
                    self.pends.push(cycle);
                }
                if let Some(delay) = res.reschedule_delay {
                    self.events.push((cycle + delay, token));
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    #[cfg(feature = "event-scheduler")]
    enum Op {
        Write(u64, u32),
        Read(u64),
    }

    /// Replays one script on the walk and on the event chain; the register
    /// state, every read value and every pend cycle must agree. Returns the
    /// pend cycles.
    #[cfg(feature = "event-scheduler")]
    fn walk_vs_scheduler(script: &[(u64, Op)], cycles: u64) -> Vec<u64> {
        let mut walk = adc();
        let mut sched = SchedHarness::new();
        let mut walk_pends = Vec::new();
        for c in 1..=cycles {
            for &(at, op) in script.iter().filter(|(at, _)| *at == c) {
                match op {
                    Op::Write(offset, value) => {
                        walk.write_u32(offset, value).unwrap();
                        sched.write(at, offset, value);
                    }
                    Op::Read(offset) => assert_eq!(
                        walk.read_u32(offset).unwrap(),
                        sched.adc.read_u32(offset).unwrap(),
                        "read {offset:#x} at cycle {c}"
                    ),
                }
            }
            if walk.tick_elapsed(1).irq {
                walk_pends.push(c);
            }
            sched.step(c);
            assert_eq!(walk.snapshot(), sched.adc.snapshot(), "state at cycle {c}");
        }
        assert_eq!(walk_pends, sched.pends, "pend cycles");
        walk_pends
    }

    #[test]
    #[cfg(feature = "event-scheduler")]
    fn scheduler_completes_on_the_walk_cycle() {
        // 12-bit, bus clock: 23 CPU cycles. A store at cycle 10 completes on
        // the 23rd tick after it, cycle 32, and AIEN pends the line there
        // until the RA read at cycle 40.
        let pends = walk_vs_scheduler(
            &[
                (5, Op::Write(CFG1, 1 << 2)),
                (10, Op::Write(SC1A, SC1_AIEN | 5)),
                (40, Op::Read(RA)),
            ],
            60,
        );
        assert_eq!(pends, (32..40).collect::<Vec<_>>());
    }

    #[test]
    #[cfg(feature = "event-scheduler")]
    fn scheduler_matches_the_walk_for_aborts_calibration_and_adack() {
        walk_vs_scheduler(
            &[
                // A conversion aborted mid-way by a new start, then by ADCH 31.
                (1, Op::Write(SC1A, SC1_AIEN | 5)),
                (12, Op::Write(SC1A, SC1_AIEN | ADCH_VREFSH)),
                (20, Op::Write(SC1A, ADCH_DISABLED)),
                // Calibration: 3 + 32 * 17 cycles at reset settings.
                (30, Op::Write(SC1A, SC1_AIEN | ADCH_DISABLED)),
                (31, Op::Write(SC3, SC3_CAL)),
                (700, Op::Read(SC3)),
                (701, Op::Read(RA)),
                // Calibration aborted by a SC1A store.
                (710, Op::Write(SC3, SC3_CAL)),
                (800, Op::Write(SC1A, 5)),
                (900, Op::Read(SC3)),
                // ADACK, 4 samples, long sample: 1505 cycles, polled.
                (910, Op::Write(CFG1, CFG1_ADLSMP | (1 << 2) | 3)),
                (911, Op::Write(SC3, SC3_CALF | 0x4)),
                (912, Op::Write(SC1A, SC1_AIEN | 5)),
                (2500, Op::Read(RA)),
                // A conversion still running when the run ends.
                (2510, Op::Write(SC1A, SC1_AIEN | 5)),
            ],
            2600,
        );
    }

    #[test]
    #[cfg(feature = "event-scheduler")]
    fn a_reset_supersedes_the_armed_event() {
        let mut h = SchedHarness::new();
        h.write(1, SC1A, SC1_AIEN | 5);
        h.adc.on_system_reset();
        assert!(h.adc.uses_scheduler(), "the clock survives reset");
        for c in 1..=100 {
            h.step(c);
        }
        assert!(h.pends.is_empty());
        assert!(!coco(&h.adc));
    }
}
