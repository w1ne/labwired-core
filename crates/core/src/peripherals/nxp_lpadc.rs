// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! NXP LPADC, software-triggered single-ended slice. The i.MX RT500
//! (MIMXRT595S) instance is the first user. Register map, field layout and
//! counts (16 triggers, 15 commands, 4 compare values, 2 result FIFOs):
//! MCUXpresso SDK `PERI_ADC.h` and `MIMXRT595S_cm33_features.h`
//! (`FSL_FEATURE_LPADC_*`).
//!
//! A store of SWTRIG bit n runs trigger n when CTRL.ADCEN is set and
//! TCTRLn.TCMD is not 0. The trigger executes command TCMD: one conversion
//! per loop pass (CMDH.LOOP + 1 passes, the channel incremented each pass
//! when CMDH.LWI is set), then the CMDH.NEXT command, until NEXT is 0. Each
//! conversion pushes one RESFIFO word into the FIFO that TCTRLn.FIFO_SEL_A
//! selects: D = code << 3 (12-bit single-ended result in D[14:3], the
//! alignment the Zephyr `adc_mcux_lpadc` driver reads back), TSRC, LOOPCNT,
//! CMDSRC and VALID. A full FIFO drops the result and sets STAT.FOFn. At
//! the end of the chain TSTAT.TCOMP_FLAG[n] and STAT.TCOMP_INT set, but
//! only for a trigger whose IE.TCOMP_IE[n] is set (`PERI_ADC.h`).
//!
//! Inputs: CMDL.ADCH 0..7 with CMDL.ABSEL clear are CH0A..CH7A (inputs
//! 0..7), with ABSEL set CH0B..CH7B (inputs 8..15). This is the numbering
//! of NXP's `ADC0_CHn` pad signals, where ADC0_CH8 is CH0B. CMDL.CSCALE
//! clear scales the input by 30/64 before conversion.
//!
//! The code is floor(V * 4096 / VREFP), clamped to 4095, with the 30/64
//! scale applied inside the same division. CFG.REFSEL options 1 and 2
//! both read the board's `vref_mv` (default 1800): on the MIMXRT595-EVK
//! the NXP SDK `lpadc_polling` example uses option 1 and Zephyr's lpadc0
//! node option 2 (`voltage-ref = <1>`), each with a 0..1.8 V range.
//! Hardware averaging repeats the conversion 2^AVGS times; a constant
//! input gives the same code.
//!
//! Timing is an ASSUMPTION, not checked against silicon: ADCK is taken to
//! be the CPU clock (the CLKCTL0 ADC clock select and divider are not
//! modelled), and one sample takes the CMDH.STS sample time (3.5 to 131.5
//! ADCK, `PERI_ADC.h`) plus an assumed 13 ADCK compare phase. CFG.PUDLY and
//! the PWREN start-up are ignored.
//!
//! Not modelled, refused on write: hardware triggers (TCTRL.HTEN), DMA
//! (DE), differential mode (CMDL.DIFF), the compare function (CMDH.CMPEN),
//! CMDH.WAIT_TRIG, PAUSE.PAUSEEN, REFSEL option 3, and inputs ADCH
//! 8..31 (internal sources whose wiring this slice does not take from a
//! source). The trigger priority and exception machinery is not modelled:
//! a software trigger that arrives while another one runs waits until the
//! running chain ends, in trigger-number order, and TEXC never sets. The
//! FIFO depth (16 words) is an ASSUMPTION: the SDK headers do not give it.
//! The clock gate (CLKCTL0 PSCCTL1) and power (SYSCTL0 PDRUNCFG) are not
//! modelled. Input voltages are set by the host; no settling, noise or
//! source impedance is modelled.
//!
//! The i.MX RT700 (MIMXRT798S) revision is the `Rt700` variant: the same
//! register file with 2 triggers (`FSL_FEATURE_LPADC_TCTRL_COUNT`), no
//! CSCALE (the input is not scaled), CMDL.CTYPE in place of ABSEL/DIFF
//! (CTYPE 1 = B side, the old ABSEL bit; CTYPE 2/3 are refused like DIFF),
//! CMDL.MODE (bit 7) for a 16-bit result in D[15:0], TCTRL.FIFO_SEL_B (the
//! FIFO of a B-side command), and
//! the calibration registers that the SDK and Zephyr init poll (RT700
//! `PERI_ADC.h`, `MIMXRT798S_cm33_core0_features.h`). Calibration is an
//! ASSUMPTION of an ideal converter that calibrates at once: CTRL.CALOFS
//! and CTRL.CAL_REQ complete on the store and read back 0, GCC0/1 read
//! RDY with GAIN_CAL 0, and STAT.CAL_RDY sets. OFSTRIM, GCR and CAL_GAR/GBR
//! are stored and have no effect on the code. CFG2.JLEFT and CMDL.ALTBEN
//! are refused.

use crate::{Peripheral, PeripheralTickResult, SimResult, SimulationError};
use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;

/// CH0A..CH7A, CH0B..CH7B.
const INPUTS: usize = 16;
const TRIGGERS: usize = 16;
const COMMANDS: usize = 15;
const FIFOS: usize = 2;
/// ASSUMPTION (see the module comment).
const FIFO_DEPTH: usize = 16;

const CTRL: u64 = 0x10;
const STAT: u64 = 0x14;
const IE: u64 = 0x18;
const DE: u64 = 0x1c;
const CFG: u64 = 0x20;
const PAUSE: u64 = 0x24;
const SWTRIG: u64 = 0x34;
const TSTAT: u64 = 0x38;
const TCTRL0: u64 = 0xa0;
const FCTRL0: u64 = 0xe0;
const CMD1: u64 = 0x100;
const CV0: u64 = 0x200;
const RESFIFO0: u64 = 0x300;

const CTRL_ADCEN: u32 = 1 << 0;
const CTRL_RST: u32 = 1 << 1;
const CTRL_DOZEN: u32 = 1 << 2;
const CTRL_RSTFIFO0: u32 = 1 << 8;

const STAT_TCOMP_INT: u32 = 1 << 9;
const STAT_ADC_ACTIVE: u32 = 1 << 11;

/// FWMIE0, FOFIE0, FWMIE1, FOFIE1, TEXC_IE, TCOMP_IE[31:16].
const IE_STORED: u32 = 0xffff_010f;

const CFG_REFSEL: u32 = 0xc0;
/// TPRICTRL, PWRSEL, REFSEL, TRES, TCMDRES, HPT_EXDI, PUDLY, PWREN.
const CFG_STORED: u32 = 0x10ff_07f3;

const PAUSE_PAUSEEN: u32 = 1 << 31;

const TCTRL_HTEN: u32 = 1 << 0;
const TCTRL_FIFO_SEL_A: u32 = 1 << 1;
/// HTEN, FIFO_SEL_A, TPRI, RSYNC, TDLY, TCMD.
const TCTRL_STORED: u32 = 0x0f0f_8f03;

const CMDL_ADCH: u32 = 0x1f;
const CMDL_ABSEL: u32 = 1 << 5;
const CMDL_DIFF: u32 = 1 << 6;
const CMDL_CSCALE: u32 = 1 << 13;
const CMDL_STORED: u32 = CMDL_CSCALE | CMDL_DIFF | CMDL_ABSEL | CMDL_ADCH;
/// RT700: CTYPE[6:5] (bit 5 is the old ABSEL, bit 6 the old DIFF), MODE.
const CMDL_MODE: u32 = 1 << 7;
const CMDL_ALTBEN: u32 = 1 << 21;
const CMDL_STORED_RT700: u32 = CMDL_MODE | CMDL_DIFF | CMDL_ABSEL | CMDL_ADCH;

/// RT700 calibration: CTRL.CAL_REQ, CALOFS, CALOFSMODE, CAL_AVGS[19:16].
const CTRL_CAL_REQ: u32 = 1 << 3;
const CTRL_CALOFS: u32 = 1 << 4;
const CTRL_CAL_STORED: u32 = (1 << 5) | (0xf << 16);
const STAT_CAL_RDY: u32 = 1 << 10;
const GCC_RDY: u32 = 1 << 24;
/// GCR: RDY, GCALR[16:0] (Q1.16, unity 0x10000).
const GCR_STORED: u32 = GCC_RDY | 0x1_ffff;
const TCTRL_FIFO_SEL_B: u32 = 1 << 2;
const OFSTRIM16: u64 = 0x40;
const OFSTRIM12: u64 = 0x44;
const GCC0: u64 = 0xf0;
const GCR0: u64 = 0xf8;
const CAL_GAR0: u64 = 0x400;
const CAL_GBR0: u64 = 0x500;
const CAL_WORDS: usize = 33;
const CFG2: u64 = 0xff8;
const CFG2_JLEFT: u32 = 1 << 8;

/// The LPADC revision: register fields and counts that differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LpadcVariant {
    /// i.MX RT500: 16 triggers, CMDL.ABSEL/DIFF/CSCALE, 12-bit results.
    Rt500,
    /// i.MX RT700: 2 triggers, CMDL.CTYPE/MODE, calibration registers.
    Rt700,
}

const CMDH_CMPEN: u32 = 0x3;
const CMDH_WAIT_TRIG: u32 = 1 << 2;
const CMDH_LWI: u32 = 1 << 7;
/// LWI, STS, AVGS[14:12], LOOP, NEXT.
const CMDH_STORED: u32 = 0x0f0f_7780;
/// RT700: AVGS is AVGS[15:12], up to 1024 averages
/// (`FSL_FEATURE_LPADC_CONVERSIONS_AVERAGED_BITFIELD_WIDTH` 4).
const CMDH_STORED_RT700: u32 = 0x0f0f_f780;

const RESFIFO_VALID: u32 = 1 << 31;

/// CMDH.STS sample times in half ADCK cycles (3.5 .. 131.5 ADCK).
const STS_HALF_ADCK: [u64; 8] = [7, 11, 15, 23, 39, 71, 135, 263];
/// ASSUMPTION: successive-approximation phase per sample.
const COMPARE_ADCK: u64 = 13;

/// VERID: 12-bit single-ended (RES = 0), differential (DIFFEN = 1), two
/// FIFOs (NUM_FIFO = 2). MINOR/MAJOR are not taken from a source and read 0.
const VERID: u32 = (2 << 12) | (1 << 1);
/// RT700 VERID: 16-bit mode (RES = 1), CALOFSI, two FIFOs. ASSUMPTION: no
/// source gives the RT700 value; MINOR/MAJOR read 0.
const VERID_RT700: u32 = (2 << 12) | (1 << 10) | 1;
/// PARAM: CMD_NUM 15, CV_NUM 4, FIFOSIZE 16 (ASSUMPTION), TRIG_NUM.
const PARAM_NO_TRIG: u32 = (15 << 24) | (4 << 16) | ((FIFO_DEPTH as u32) << 8);

/// The running conversion: trigger, command (1-based), loop pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Job {
    trigger: usize,
    cmd: usize,
    pass: u32,
    /// CPU cycles until this conversion completes.
    remaining: u64,
}

#[derive(Debug)]
pub struct NxpLpadc {
    variant: LpadcVariant,
    vref_mv: u32,
    ctrl: u32,
    /// RT700 calibration state (see the module comment).
    cal_rdy: bool,
    gcc_rdy: bool,
    gcr: [u32; 2],
    ofstrim: [u32; 2],
    cal_gar: [u32; CAL_WORDS],
    cal_gbr: [u32; CAL_WORDS],
    cfg2: u32,
    /// FOF0/FOF1 and TCOMP_INT; RDY and ADC_ACTIVE are derived.
    stat: u32,
    ie: u32,
    cfg: u32,
    pause: u32,
    tstat: u32,
    tctrl: [u32; TRIGGERS],
    fwmark: [u32; FIFOS],
    cmdl: [u32; COMMANDS],
    cmdh: [u32; COMMANDS],
    cv: [u32; 4],
    fifo: RefCell<[VecDeque<u32>; FIFOS]>,
    inputs_mv: [u16; INPUTS],
    job: Option<Job>,
    /// Software triggers waiting for the running chain to end.
    pending: u16,
    /// First refused store, kept for the snapshot.
    refusal: Option<String>,
}

impl NxpLpadc {
    pub fn new(vref_mv: u32) -> Self {
        Self::with_variant(LpadcVariant::Rt500, vref_mv)
    }
    pub fn with_variant(variant: LpadcVariant, vref_mv: u32) -> Self {
        Self {
            variant,
            vref_mv: vref_mv.max(1),
            ctrl: 0,
            cal_rdy: false,
            gcc_rdy: false,
            gcr: [0; 2],
            ofstrim: [0; 2],
            cal_gar: [0; CAL_WORDS],
            cal_gbr: [0; CAL_WORDS],
            cfg2: 0,
            stat: 0,
            ie: 0,
            cfg: 0,
            pause: 0,
            tstat: 0,
            tctrl: [0; TRIGGERS],
            fwmark: [0; FIFOS],
            cmdl: [0; COMMANDS],
            cmdh: [0; COMMANDS],
            cv: [0; 4],
            fifo: RefCell::new([VecDeque::new(), VecDeque::new()]),
            inputs_mv: [0; INPUTS],
            job: None,
            pending: 0,
            refusal: None,
        }
    }
    fn refuse<T>(what: &str) -> SimResult<T> {
        Err(SimulationError::NotImplemented(format!(
            "NXP LPADC slice: {what}"
        )))
    }
    /// CTRL.RST and system reset: every register but CTRL returns to reset.
    /// The pad voltages and VREFP are not ADC register state and survive.
    fn reset_registers(&mut self, ctrl: u32) {
        let mut fresh = Self::with_variant(self.variant, self.vref_mv);
        fresh.inputs_mv = self.inputs_mv;
        fresh.refusal = self.refusal.take();
        fresh.ctrl = ctrl;
        *self = fresh;
    }
    /// The result FIFO of a conversion: TCTRL.FIFO_SEL_A, or on the RT700
    /// FIFO_SEL_B for a B-side (CTYPE 1) command.
    fn fifo_select(&self, trigger: usize, cmdl: u32) -> usize {
        let sel = if self.rt700() && cmdl & CMDL_ABSEL != 0 {
            TCTRL_FIFO_SEL_B
        } else {
            TCTRL_FIFO_SEL_A
        };
        usize::from(self.tctrl[trigger] & sel != 0)
    }
    /// STAT.RDYn: the FIFO holds more words than FCTRLn.FWMARK.
    fn ready(&self, n: usize) -> bool {
        self.fifo.borrow()[n].len() > self.fwmark[n] as usize
    }
    fn status(&self) -> u32 {
        let mut stat = self.stat;
        for n in 0..FIFOS {
            if self.ready(n) {
                stat |= 1 << (2 * n);
            }
        }
        if let Some(job) = self.job {
            stat |= STAT_ADC_ACTIVE | ((job.trigger as u32) << 16) | ((job.cmd as u32) << 24);
        }
        if self.cal_rdy {
            stat |= STAT_CAL_RDY;
        }
        stat
    }
    fn rt700(&self) -> bool {
        self.variant == LpadcVariant::Rt700
    }
    fn triggers(&self) -> usize {
        if self.rt700() {
            2
        } else {
            TRIGGERS
        }
    }
    fn line(&self) -> bool {
        let stat = self.status();
        // FWMIEn/FOFIEn sit on the RDYn/FOFn bit positions.
        let fifo = stat & self.ie & 0xf != 0;
        let tcomp = stat & STAT_TCOMP_INT != 0 && self.tstat & self.ie & 0xffff_0000 != 0;
        fifo || tcomp
    }
    fn input(&self, cmdl: u32) -> SimResult<usize> {
        match cmdl & CMDL_ADCH {
            adch @ 0..=7 => Ok(adch as usize + if cmdl & CMDL_ABSEL != 0 { 8 } else { 0 }),
            adch => Self::refuse(&format!("input ADCH {adch} (only CH0..CH7 A/B)")),
        }
    }
    /// The RESFIFO D field: a 12-bit code in D[14:3], or on the RT700 with
    /// CMDL.MODE set a 16-bit code in D[15:0].
    fn data(&self, input: usize, cmdl: u32) -> u32 {
        // RT500 CSCALE clear scales the input by 30/64; round once, at the
        // code. The RT700 has no CSCALE and does not scale.
        let scale = if self.rt700() || cmdl & CMDL_CSCALE != 0 {
            64
        } else {
            30
        };
        let (bits, shift) = if self.rt700() && cmdl & CMDL_MODE != 0 {
            (16, 0)
        } else {
            (12, 3)
        };
        let mv = u64::from(self.inputs_mv[input]);
        let code = ((mv * scale) << bits) / (64 * u64::from(self.vref_mv));
        (code.min((1 << bits) - 1) as u32) << shift
    }
    /// CPU cycles of one conversion of command `cmd` (1-based).
    fn conversion_cycles(&self, cmd: usize) -> u64 {
        let cmdh = self.cmdh[cmd - 1];
        let sample_half = STS_HALF_ADCK[((cmdh >> 8) & 7) as usize];
        let averages = 1u64 << ((cmdh >> 12) & 0xf);
        averages * (sample_half + 2 * COMPARE_ADCK).div_ceil(2)
    }
    /// Refuse a chain from command `cmd` (1-based, 0 = none) whose LWI loop
    /// would step past CH7. NEXT may form a cycle; each command is checked
    /// once.
    fn check_chain(&self, mut cmd: usize) -> SimResult<()> {
        let mut seen = 0u16;
        while cmd != 0 && seen & (1 << cmd) == 0 {
            seen |= 1 << cmd;
            let (cmdl, cmdh) = (self.cmdl[cmd - 1], self.cmdh[cmd - 1]);
            if cmdh & CMDH_LWI != 0 && (cmdl & CMDL_ADCH) + ((cmdh >> 16) & 0xf) > 7 {
                return Self::refuse(&format!("CMD{cmd} loop-with-increment past CH7"));
            }
            cmd = ((cmdh >> 24) & 0xf) as usize;
        }
        Ok(())
    }
    /// `check_chain` for the running chain and every pending trigger, so a
    /// CMD or TCTRL store cannot break a chain that SWTRIG already checked.
    fn check_live(&self) -> SimResult<()> {
        if let Some(job) = self.job {
            self.check_chain(job.cmd)?;
        }
        for trigger in (0..TRIGGERS).filter(|t| self.pending & (1 << t) != 0) {
            self.check_chain(((self.tctrl[trigger] >> 24) & 0xf) as usize)?;
        }
        Ok(())
    }
    fn start(&mut self, trigger: usize, cmd: usize, pass: u32) {
        self.job = Some(Job {
            trigger,
            cmd,
            pass,
            remaining: self.conversion_cycles(cmd),
        });
    }
    /// Start the lowest-numbered pending software trigger, if any.
    fn start_pending(&mut self) {
        while self.job.is_none() && self.pending != 0 {
            let trigger = self.pending.trailing_zeros() as usize;
            self.pending &= !(1 << trigger);
            match ((self.tctrl[trigger] >> 24) & 0xf) as usize {
                0 => {}
                cmd => self.start(trigger, cmd, 0),
            }
        }
    }
    /// Finish the running conversion, push its result, then advance the
    /// loop or the command chain.
    fn complete(&mut self) {
        let Some(job) = self.job.take() else {
            return;
        };
        let cmdl = self.cmdl[job.cmd - 1];
        let cmdh = self.cmdh[job.cmd - 1];
        let step = if cmdh & CMDH_LWI != 0 { job.pass } else { 0 };
        // `check_live` keeps LWI steps within CH0..CH7; never panic the
        // host if that invariant breaks, record it and abandon the chain.
        let input = match self.input(cmdl + step) {
            Ok(input) => input,
            Err(e) => {
                self.refusal.get_or_insert_with(|| e.to_string());
                self.pending = 0;
                return;
            }
        };
        let word = RESFIFO_VALID
            | ((job.cmd as u32) << 24)
            | ((job.pass & 0xf) << 20)
            | ((job.trigger as u32) << 16)
            | self.data(input, cmdl);
        let n = self.fifo_select(job.trigger, cmdl);
        {
            let mut fifo = self.fifo.borrow_mut();
            if fifo[n].len() < FIFO_DEPTH {
                fifo[n].push_back(word);
            } else {
                self.stat |= 1 << (2 * n + 1);
            }
        }
        let loops = (cmdh >> 16) & 0xf;
        if job.pass < loops {
            self.start(job.trigger, job.cmd, job.pass + 1);
            return;
        }
        match ((cmdh >> 24) & 0xf) as usize {
            0 => {
                // TSTAT.TCOMP_FLAGn and STAT.TCOMP_INT report only triggers
                // whose IE.TCOMP_IEn is set (PERI_ADC.h).
                let flag = 1 << (16 + job.trigger);
                if self.ie & flag != 0 {
                    self.tstat |= flag;
                    self.stat |= STAT_TCOMP_INT;
                }
                self.start_pending();
            }
            next => self.start(job.trigger, next, 0),
        }
    }
    fn read_reg(&self, offset: u64, pop: bool) -> u32 {
        let rt700 = self.rt700();
        match offset {
            0x00 if rt700 => VERID_RT700,
            0x00 => VERID,
            0x04 => PARAM_NO_TRIG | self.triggers() as u32,
            o @ (OFSTRIM16 | OFSTRIM12) if rt700 => self.ofstrim[((o - OFSTRIM16) / 4) as usize],
            GCC0 | 0xf4 if rt700 && self.gcc_rdy => GCC_RDY,
            o @ (GCR0 | 0xfc) if rt700 => self.gcr[((o - GCR0) / 4) as usize],
            o @ CAL_GAR0..=0x480 if rt700 => self.cal_gar[((o - CAL_GAR0) / 4) as usize],
            o @ CAL_GBR0..=0x580 if rt700 => self.cal_gbr[((o - CAL_GBR0) / 4) as usize],
            CFG2 if rt700 => self.cfg2,
            CTRL => self.ctrl,
            STAT => self.status(),
            IE => self.ie,
            CFG => self.cfg,
            PAUSE => self.pause,
            TSTAT => self.tstat,
            o @ TCTRL0..=0xdc => self.tctrl[((o - TCTRL0) / 4) as usize],
            o @ (FCTRL0 | 0xe4) => {
                let n = ((o - FCTRL0) / 4) as usize;
                (self.fwmark[n] << 16) | self.fifo.borrow()[n].len() as u32
            }
            o @ CMD1..=0x174 => {
                let i = ((o - CMD1) / 8) as usize;
                if o & 4 == 0 {
                    self.cmdl[i]
                } else {
                    self.cmdh[i]
                }
            }
            o @ CV0..=0x20c => self.cv[((o - CV0) / 4) as usize],
            o @ (RESFIFO0 | 0x304) => {
                let n = ((o - RESFIFO0) / 4) as usize;
                let mut fifo = self.fifo.borrow_mut();
                let word = if pop {
                    fifo[n].pop_front()
                } else {
                    fifo[n].front().copied()
                };
                word.unwrap_or(0)
            }
            _ => 0,
        }
    }
    fn write_reg(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            CTRL => {
                if value & CTRL_RST != 0 {
                    self.reset_registers(value & (CTRL_RST | CTRL_DOZEN | CTRL_ADCEN));
                    return Ok(());
                }
                for n in 0..FIFOS {
                    if value & (CTRL_RSTFIFO0 << n) != 0 {
                        self.fifo.borrow_mut()[n].clear();
                    }
                }
                self.ctrl = value & (CTRL_DOZEN | CTRL_ADCEN);
                if self.rt700() {
                    self.ctrl |= value & CTRL_CAL_STORED;
                    // ASSUMPTION: an ideal converter, calibrated on the
                    // store. CAL_REQ and CALOFS complete and read back 0.
                    if value & CTRL_CAL_REQ != 0 {
                        self.gcc_rdy = true;
                        self.cal_rdy = true;
                    }
                    if value & CTRL_CALOFS != 0 {
                        self.cal_rdy = true;
                    }
                }
                if value & CTRL_ADCEN == 0 {
                    // Disabling the converter abandons the running chain.
                    self.job = None;
                    self.pending = 0;
                }
            }
            STAT => {
                // FOF0, FOF1 and TCOMP_INT are write-1-to-clear.
                self.stat &= !(value & (0xa | STAT_TCOMP_INT));
            }
            IE => self.ie = value & IE_STORED,
            DE => {
                if value != 0 {
                    return Self::refuse("DMA (DE)");
                }
            }
            CFG => {
                // Options 1 and 2 (REFSEL 0/1) both read `vref_mv`: on the
                // MIMXRT595-EVK the NXP SDK uses option 1 and Zephyr option 2
                // (voltage-ref = <1>), each with a 1.8 V full scale.
                if value & CFG_REFSEL > 1 << 6 {
                    return Self::refuse("reference option 3 (CFG.REFSEL 2/3)");
                }
                self.cfg = value & CFG_STORED;
            }
            PAUSE => {
                if value & PAUSE_PAUSEEN != 0 {
                    return Self::refuse("the inter-conversion pause (PAUSE.PAUSEEN)");
                }
                self.pause = value & 0x1ff;
            }
            SWTRIG => {
                if value >> self.triggers() != 0 {
                    return Self::refuse(&format!(
                        "SWTRIG {value:#x} names a trigger past {}",
                        self.triggers() - 1
                    ));
                }
                for trigger in (0..TRIGGERS).filter(|t| value & (1 << t) != 0) {
                    self.check_chain(((self.tctrl[trigger] >> 24) & 0xf) as usize)?;
                }
                if self.ctrl & CTRL_ADCEN != 0 {
                    self.pending |= value as u16;
                    self.start_pending();
                }
            }
            // TCOMP_FLAG is write-1-to-clear; TEXC_NUM never sets.
            TSTAT => self.tstat &= !(value & 0xffff_0000),
            o @ TCTRL0..=0xdc => {
                if value & TCTRL_HTEN != 0 {
                    return Self::refuse("hardware triggers (TCTRL.HTEN)");
                }
                let i = ((o - TCTRL0) / 4) as usize;
                if i >= self.triggers() {
                    return Self::refuse(&format!("TCTRL{i} (no such trigger)"));
                }
                let stored = if self.rt700() {
                    TCTRL_STORED | TCTRL_FIFO_SEL_B
                } else {
                    TCTRL_STORED
                };
                let old = std::mem::replace(&mut self.tctrl[i], value & stored);
                if let Err(e) = self.check_live() {
                    self.tctrl[i] = old;
                    return Err(e);
                }
            }
            o @ (FCTRL0 | 0xe4) => self.fwmark[((o - FCTRL0) / 4) as usize] = (value >> 16) & 0xf,
            o @ CMD1..=0x174 => {
                let i = ((o - CMD1) / 8) as usize;
                let old = (self.cmdl[i], self.cmdh[i]);
                if o & 4 == 0 {
                    if value & CMDL_DIFF != 0 {
                        return Self::refuse(if self.rt700() {
                            "CMDL.CTYPE 2/3 (differential, dual single-ended)"
                        } else {
                            "differential mode (CMDL.DIFF)"
                        });
                    }
                    if self.rt700() && value & CMDL_ALTBEN != 0 {
                        return Self::refuse("the alternate B channel (CMDL.ALTBEN)");
                    }
                    self.input(value)?;
                    self.cmdl[i] = value
                        & if self.rt700() {
                            CMDL_STORED_RT700
                        } else {
                            CMDL_STORED
                        };
                } else {
                    if value & CMDH_CMPEN != 0 {
                        return Self::refuse("the compare function (CMDH.CMPEN)");
                    }
                    if value & CMDH_WAIT_TRIG != 0 {
                        return Self::refuse("CMDH.WAIT_TRIG");
                    }
                    self.cmdh[i] = value
                        & if self.rt700() {
                            CMDH_STORED_RT700
                        } else {
                            CMDH_STORED
                        };
                }
                if let Err(e) = self.check_live() {
                    self.cmdl[i] = old.0;
                    self.cmdh[i] = old.1;
                    return Err(e);
                }
            }
            o @ CV0..=0x20c => self.cv[((o - CV0) / 4) as usize] = value,
            o @ (OFSTRIM16 | OFSTRIM12) if self.rt700() => {
                self.ofstrim[((o - OFSTRIM16) / 4) as usize] = value;
            }
            o @ (GCR0 | 0xfc) if self.rt700() => {
                self.gcr[((o - GCR0) / 4) as usize] = value & GCR_STORED;
            }
            o @ CAL_GAR0..=0x480 if self.rt700() => {
                self.cal_gar[((o - CAL_GAR0) / 4) as usize] = value;
            }
            o @ CAL_GBR0..=0x580 if self.rt700() => {
                self.cal_gbr[((o - CAL_GBR0) / 4) as usize] = value;
            }
            CFG2 if self.rt700() => {
                if value & CFG2_JLEFT != 0 {
                    return Self::refuse("left-justified results (CFG2.JLEFT)");
                }
                self.cfg2 = value;
            }
            // GCC is read-only.
            GCC0 | 0xf4 if self.rt700() => {}
            // VERID, PARAM and RESFIFO are read-only.
            0x00 | 0x04 | RESFIFO0 | 0x304 => {}
            _ => return Self::refuse("store outside the LPADC register file"),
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

impl Peripheral for NxpLpadc {
    fn on_system_reset(&mut self) {
        self.reset_registers(0);
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        let aligned = offset & !3;
        // Only the low byte of RESFIFO pops it.
        let pop = offset == aligned;
        Ok((self.read_reg(aligned, pop) >> (8 * (offset - aligned))) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3, true))
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        let r = Self::refuse("byte stores (LPADC registers are word-wide)");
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
        self.ie & 0x5 != 0
    }
    fn legacy_tick_dynamic(&self) -> bool {
        true
    }
    fn legacy_tick_active(&self) -> bool {
        self.job.is_some() || self.line()
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.line())
    }
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        let mut left = cycles;
        while let Some(job) = self.job {
            if left < job.remaining {
                self.job = Some(Job {
                    remaining: job.remaining - left,
                    ..job
                });
                break;
            }
            left -= job.remaining;
            self.complete();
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
        let fifo = self.fifo.borrow();
        serde_json::json!({"peripheral": "nxp_lpadc", "ctrl": self.ctrl,
            "stat": self.status(), "ie": self.ie, "cfg": self.cfg,
            "tstat": self.tstat, "tctrl": self.tctrl, "cmdl": self.cmdl,
            "cmdh": self.cmdh, "fifo": [fifo[0].len(), fifo[1].len()],
            "job": format!("{:?}", self.job), "refusal": self.refusal})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMDL1: u64 = CMD1;
    const CMDH1: u64 = CMD1 + 4;
    const CMDL2: u64 = CMD1 + 8;
    const CMDH2: u64 = CMD1 + 12;
    const RESFIFO1: u64 = RESFIFO0 + 4;

    /// 1.8 V VREFP; CH0A = 0.9 V, CH0B = 1.8 V, CH2A = 0.45 V.
    fn adc() -> NxpLpadc {
        let mut adc = NxpLpadc::new(1800);
        assert!(adc.set_adc_channel_input(0, 900));
        assert!(adc.set_adc_channel_input(8, 1800));
        assert!(adc.set_adc_channel_input(2, 450));
        adc.write_u32(CTRL, CTRL_ADCEN).unwrap();
        adc
    }

    /// Trigger 0 runs command 1 into FIFO 0.
    fn trigger0_cmd1(adc: &mut NxpLpadc, cmdl: u32, cmdh: u32) {
        adc.write_u32(TCTRL0, 1 << 24).unwrap();
        adc.write_u32(CMDL1, cmdl).unwrap();
        adc.write_u32(CMDH1, cmdh).unwrap();
    }

    fn data(word: u32) -> u32 {
        assert_ne!(word & RESFIFO_VALID, 0, "VALID set: {word:#x}");
        (word >> 3) & 0xfff
    }

    #[test]
    fn reset_values_and_parameters() {
        let adc = NxpLpadc::new(1800);
        assert_eq!(adc.read_u32(0x00).unwrap(), 0x2002);
        assert_eq!(adc.read_u32(0x04).unwrap(), 0x0f04_1010);
        for offset in [CTRL, STAT, IE, CFG, TSTAT, TCTRL0, FCTRL0, CMDL1, CMDH1] {
            assert_eq!(adc.read_u32(offset).unwrap(), 0, "{offset:#x}");
        }
        assert_eq!(
            adc.read_u32(RESFIFO0).unwrap(),
            0,
            "empty FIFO is not VALID"
        );
    }

    #[test]
    fn software_trigger_converts_after_the_sample_and_compare_time() {
        let mut adc = adc();
        trigger0_cmd1(&mut adc, CMDL_CSCALE, 0);
        adc.write_u32(SWTRIG, 1).unwrap();
        assert_eq!(
            adc.read_u32(STAT).unwrap() & (STAT_ADC_ACTIVE | 0xf_0000 | 0xf00_0000),
            STAT_ADC_ACTIVE | (1 << 24),
            "ADC_ACTIVE, TRGACT 0, CMDACT 1"
        );
        // STS 0: ceil((7 + 26) / 2) = 17 CPU cycles.
        adc.tick_elapsed(16);
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 0, "one cycle early");
        adc.tick_elapsed(1);
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 1);
        assert_eq!(adc.read_u32(STAT).unwrap() & 1, 1, "RDY0");
        let word = adc.read_u32(RESFIFO0).unwrap();
        assert_eq!(data(word), 2048, "0.9 V on a 1.8 V VREFP is half scale");
        assert_eq!(word & 0xffff, 2048 << 3, "D[14:3] holds the 12-bit code");
        assert_eq!(word >> 24 & 0xf, 1, "CMDSRC");
        assert_eq!(adc.read_u32(STAT).unwrap() & 1, 0, "the pop clears RDY0");
        assert_eq!(
            adc.read_u32(TSTAT).unwrap(),
            0,
            "no TCOMP_FLAG0 without TCOMP_IE0"
        );
        assert_eq!(adc.read_u32(STAT).unwrap() & STAT_TCOMP_INT, 0);
        adc.write_u32(IE, 1 << 16).unwrap();
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(17);
        assert_ne!(adc.read_u32(TSTAT).unwrap() & (1 << 16), 0, "TCOMP_FLAG0");
        assert_ne!(adc.read_u32(STAT).unwrap() & STAT_TCOMP_INT, 0);
    }

    #[test]
    fn absel_selects_the_b_side_and_cscale_scales_by_30_64() {
        let mut adc = adc();
        trigger0_cmd1(&mut adc, CMDL_CSCALE | CMDL_ABSEL, 0);
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(data(adc.read_u32(RESFIFO0).unwrap()), 4095, "CH0B");
        // CSCALE clear: 900 mV * 30 / 64 = 421.875 mV is exactly code 960;
        // truncating to 421 mV first would read 958.
        trigger0_cmd1(&mut adc, 0, 0);
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(data(adc.read_u32(RESFIFO0).unwrap()), 960);
    }

    #[test]
    fn loop_increment_chain_and_fifo_select() {
        let mut adc = adc();
        // CMD1: CH0A, LOOP 2 with LWI (CH0A, CH1A, CH2A), NEXT CMD2.
        // CMD2: CH0B, AVGS 2 (4 samples), STS 1.
        adc.write_u32(TCTRL0 + 4 * 3, TCTRL_FIFO_SEL_A | (1 << 24))
            .unwrap();
        adc.write_u32(CMDL1, CMDL_CSCALE).unwrap();
        adc.write_u32(CMDH1, (2 << 24) | (2 << 16) | CMDH_LWI)
            .unwrap();
        adc.write_u32(CMDL2, CMDL_CSCALE | CMDL_ABSEL).unwrap();
        adc.write_u32(CMDH2, (2 << 12) | (1 << 8)).unwrap();
        assert_eq!(adc.conversion_cycles(2), 4 * 19, "4 x ceil((11 + 26) / 2)");
        adc.write_u32(IE, 1 << (16 + 3)).unwrap();
        adc.write_u32(SWTRIG, 1 << 3).unwrap();
        assert!(!adc.tick_elapsed(3 * 17 + 4 * 19 - 1).irq);
        assert!(adc.tick_elapsed(1).irq, "TCOMP_INT with TCOMP_IE[3]");
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 0);
        let words: Vec<u32> = (0..4).map(|_| adc.read_u32(RESFIFO1).unwrap()).collect();
        let codes: Vec<u32> = words.iter().map(|w| data(*w)).collect();
        assert_eq!(codes, [2048, 0, 1024, 4095], "CH0A, CH1A, CH2A, CH0B");
        let loopcnt: Vec<u32> = words.iter().map(|w| (w >> 20) & 0xf).collect();
        assert_eq!(loopcnt, [0, 1, 2, 0]);
        assert!(words.iter().all(|w| (w >> 16) & 0xf == 3), "TSRC 3");
        adc.write_u32(STAT, STAT_TCOMP_INT).unwrap();
        assert_eq!(adc.irq_line_level(), Some(false));
    }

    #[test]
    fn watermark_interrupt_overflow_and_fifo_reset() {
        let mut adc = adc();
        trigger0_cmd1(&mut adc, CMDL_CSCALE, 0xf << 16);
        adc.write_u32(FCTRL0, 3 << 16).unwrap();
        adc.write_u32(IE, 0x3).unwrap();
        adc.write_u32(SWTRIG, 1).unwrap();
        assert!(!adc.tick_elapsed(3 * 17).irq, "3 words, FWMARK 3");
        assert!(adc.tick_elapsed(17).irq, "4 words exceed FWMARK 3");
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(10_000);
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 16);
        assert_eq!(adc.read_u32(STAT).unwrap() & 0x2, 0x2, "FOF0");
        adc.write_u32(STAT, 0x2).unwrap();
        assert_eq!(adc.read_u32(STAT).unwrap() & 0x2, 0, "FOF0 is w1c");
        adc.write_u32(CTRL, CTRL_ADCEN | CTRL_RSTFIFO0).unwrap();
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 0);
        assert_eq!(adc.irq_line_level(), Some(false));
    }

    #[test]
    fn disabled_converter_ignores_triggers_and_rst_keeps_the_inputs() {
        let mut adc = adc();
        trigger0_cmd1(&mut adc, CMDL_CSCALE, 0);
        adc.write_u32(CTRL, 0).unwrap();
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(adc.read_u32(FCTRL0).unwrap() & 0x1f, 0, "ADCEN clear");

        adc.write_u32(CTRL, CTRL_RST).unwrap();
        assert_eq!(adc.read_u32(TCTRL0).unwrap(), 0, "RST clears the triggers");
        adc.write_u32(CTRL, CTRL_ADCEN).unwrap();
        trigger0_cmd1(&mut adc, CMDL_CSCALE, 0);
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(1_000);
        assert_eq!(data(adc.read_u32(RESFIFO0).unwrap()), 2048, "input kept");
    }

    #[test]
    fn unmodelled_modes_are_refused() {
        let mut adc = adc();
        for (offset, value) in [
            (CMDL1, CMDL_DIFF),
            (CMDL1, 8),
            (CMDL1, 31),
            (CMDH1, 1),
            (CMDH1, CMDH_WAIT_TRIG),
            (TCTRL0, TCTRL_HTEN),
            (DE, 1),
            (CFG, 2 << 6),
            (CFG, 3 << 6),
            (PAUSE, PAUSE_PAUSEEN),
            (0x400, 0),
        ] {
            assert!(
                adc.write_u32(offset, value).is_err(),
                "{offset:#x} = {value:#x}"
            );
        }
        trigger0_cmd1(&mut adc, CMDL_CSCALE | 6, CMDH_LWI | (2 << 16));
        assert!(
            adc.write_u32(SWTRIG, 1).is_err(),
            "CH6 + 2 loops passes CH7"
        );
        assert!(adc.write_u32(CFG, (1 << 28) | (1 << 6)).is_ok(), "REFSEL 1");
        // A chain that SWTRIG accepted cannot be broken while it runs or
        // waits: the store is refused and the command keeps its value.
        trigger0_cmd1(&mut adc, CMDL_CSCALE | 6, 0xf << 16);
        adc.write_u32(SWTRIG, 1).unwrap();
        assert!(adc.write_u32(CMDH1, CMDH_LWI | (2 << 16)).is_err());
        assert_eq!(adc.read_u32(CMDH1).unwrap(), 0xf << 16);
        adc.write_u32(CMDL2, CMDL_CSCALE | 7).unwrap();
        adc.write_u32(CMDH2, CMDH_LWI | (1 << 16)).unwrap();
        adc.write_u32(TCTRL0 + 4, 1 << 24).unwrap();
        adc.write_u32(SWTRIG, 2).unwrap();
        assert!(adc.write_u32(TCTRL0 + 4, 2 << 24).is_err(), "pending");
        adc.tick_elapsed(100_000);
        assert!(adc.write(CTRL, 1).is_err(), "byte store");
        assert!(!adc.set_adc_channel_input(16, 1000));
        assert_eq!(adc.adc_channel_count(), Some(16));
        // The RT700 registers and the high triggers do not exist here.
        for offset in [OFSTRIM16, GCR0, CAL_GBR0, CFG2] {
            assert!(adc.write_u32(offset, 0).is_err(), "{offset:#x}");
        }
        assert!(adc.write_u32(SWTRIG, 1 << 16).is_err());
    }

    /// RT700 with the `adc()` inputs.
    fn rt700() -> NxpLpadc {
        let mut adc = NxpLpadc::with_variant(LpadcVariant::Rt700, 1800);
        assert!(adc.set_adc_channel_input(0, 900));
        assert!(adc.set_adc_channel_input(8, 1800));
        adc.write_u32(CTRL, CTRL_ADCEN).unwrap();
        adc
    }

    fn rt700_convert(adc: &mut NxpLpadc, cmdl: u32) -> u32 {
        trigger0_cmd1(adc, cmdl, 0);
        adc.write_u32(SWTRIG, 1).unwrap();
        adc.tick_elapsed(1_000);
        let word = adc.read_u32(RESFIFO0).unwrap();
        assert_ne!(word & RESFIFO_VALID, 0, "VALID set: {word:#x}");
        word & 0xffff
    }

    #[test]
    fn rt700_has_two_triggers_no_cscale_and_a_16_bit_mode() {
        let mut adc = rt700();
        assert_eq!(adc.read_u32(0x04).unwrap() & 0xff, 2, "PARAM.TRIG_NUM");
        assert!(adc.write_u32(TCTRL0 + 8, 1 << 24).is_err(), "TCTRL2");
        assert!(adc.write_u32(SWTRIG, 1 << 2).is_err(), "SWT2");
        // No CSCALE: CMDL 0 converts the unscaled input (the RT500 reads
        // 960 here).
        assert_eq!(rt700_convert(&mut adc, 0), 2048 << 3, "12-bit D[14:3]");
        assert_eq!(rt700_convert(&mut adc, CMDL_MODE), 32768, "16-bit D[15:0]");
        assert_eq!(
            rt700_convert(&mut adc, CMDL_MODE | CMDL_ABSEL),
            0xffff,
            "CTYPE 1 is CH0B; full scale clamps"
        );
        assert_eq!(adc.read_u32(CMDL1).unwrap(), CMDL_MODE | CMDL_ABSEL);
        // Trigger 1 exists. FIFO_SEL_B routes only the B side: CH0B lands
        // in FIFO 1, CH0A in FIFO 0.
        adc.write_u32(TCTRL0 + 4, TCTRL_FIFO_SEL_B | (1 << 24))
            .unwrap();
        assert_eq!(
            adc.read_u32(TCTRL0 + 4).unwrap(),
            TCTRL_FIFO_SEL_B | (1 << 24)
        );
        for (cmdl, fifo, data) in [(CMDL_MODE | CMDL_ABSEL, 1, 0xffff), (CMDL_MODE, 0, 32768)] {
            adc.write_u32(CMDL1, cmdl).unwrap();
            adc.write_u32(SWTRIG, 2).unwrap();
            adc.tick_elapsed(1_000);
            let word = adc.read_u32(RESFIFO0 + 4 * fifo).unwrap();
            assert_ne!(word & RESFIFO_VALID, 0, "FIFO {fifo}: {word:#x}");
            assert_eq!(word & 0xffff, data, "FIFO {fifo}");
            assert_eq!((word >> 16) & 0xf, 1, "TSRC 1");
        }
        for (offset, value) in [(CMDL1, CMDL_DIFF), (CMDL1, CMDL_ALTBEN), (CFG2, CFG2_JLEFT)] {
            assert!(
                adc.write_u32(offset, value).is_err(),
                "{offset:#x} = {value:#x}"
            );
        }
    }

    /// CMDH.AVGS is 4 bits on the RT700 (1024 averages) and 3 bits on the
    /// RT500, where AVGS 8 reads back 0.
    #[test]
    fn avgs_width_follows_the_variant() {
        let avgs10 = 10 << 12;
        let mut rt7 = rt700();
        rt7.write_u32(CMDH1, avgs10).unwrap();
        assert_eq!(rt7.read_u32(CMDH1).unwrap(), avgs10);
        let one = {
            rt7.write_u32(CMDH1, 0).unwrap();
            rt7.conversion_cycles(1)
        };
        rt7.write_u32(CMDH1, avgs10).unwrap();
        assert_eq!(rt7.conversion_cycles(1), 1024 * one);
        let mut rt500 = adc();
        rt500.write_u32(CMDH1, 8 << 12).unwrap();
        assert_eq!(rt500.read_u32(CMDH1).unwrap(), 0);
        assert_eq!(rt500.conversion_cycles(1), one);
    }

    /// The SDK `LPADC_DoOffsetCalibration` and `LPADC_PrepareAutoCalibration`
    /// + `LPADC_FinishAutoCalibration` (CALOFSMODE path) handshake.
    #[test]
    fn rt700_calibration_handshake_completes() {
        let ctrl = CTRL_ADCEN | CTRL_DOZEN | (1 << 5) | (7 << 16);
        // Zephyr: gain calibration alone (no OFSTRIM, so no CALOFS).
        let mut adc = rt700();
        adc.write_u32(CTRL, ctrl | CTRL_CAL_REQ).unwrap();
        assert_ne!(adc.read_u32(STAT).unwrap() & STAT_CAL_RDY, 0, "CAL_REQ");
        // SDK: offset calibration first.
        let mut adc = rt700();
        assert_eq!(adc.read_u32(STAT).unwrap() & STAT_CAL_RDY, 0);
        assert_eq!(adc.read_u32(GCC0).unwrap(), 0, "GCC0 not ready");
        adc.write_u32(CTRL, ctrl | CTRL_CALOFS).unwrap();
        assert_ne!(adc.read_u32(STAT).unwrap() & STAT_CAL_RDY, 0, "offset");
        adc.write_u32(CTRL, ctrl | CTRL_CAL_REQ).unwrap();
        assert_eq!(adc.read_u32(CTRL).unwrap(), ctrl, "requests read back 0");
        for gcc in [GCC0, GCC0 + 4] {
            assert_eq!(adc.read_u32(gcc).unwrap(), GCC_RDY, "{gcc:#x}");
        }
        adc.write_u32(GCR0, GCC_RDY).unwrap();
        adc.write_u32(GCR0 + 4, GCC_RDY | 0x1_0000).unwrap();
        assert_eq!(adc.read_u32(GCR0 + 4).unwrap(), GCC_RDY | 0x1_0000, "unity");
        assert_ne!(adc.read_u32(STAT).unwrap() & STAT_CAL_RDY, 0);
        adc.write_u32(OFSTRIM12, 10).unwrap();
        adc.write_u32(CAL_GAR0 + 4 * 32, 5).unwrap();
        adc.write_u32(CAL_GBR0 + 4 * 32, 6).unwrap();
        adc.write_u32(CAL_GBR0, 7).unwrap();
        assert_eq!(adc.read_u32(OFSTRIM12).unwrap(), 10);
        assert_eq!(adc.read_u32(CAL_GAR0 + 4 * 32).unwrap(), 5);
        assert_eq!(adc.read_u32(CAL_GBR0 + 4 * 32).unwrap(), 6);
        assert_eq!(adc.read_u32(CAL_GBR0).unwrap(), 7);
        assert_eq!(adc.read_u32(CAL_GAR0).unwrap(), 0);
        adc.write_u32(CTRL, CTRL_RST).unwrap();
        assert_eq!(adc.read_u32(STAT).unwrap() & STAT_CAL_RDY, 0, "RST");
        assert_eq!(adc.read_u32(GCC0).unwrap(), 0, "RST");
    }
}
