// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! Nordic nRF52 SAADC peripheral — register surface + EasyDMA conversion
//! engine.
//!
//! Source: nRF52833 PS v1.7 §6.21 (SAADC). 8-channel successive
//! approximation ADC. Models ENABLE / RESOLUTION / CH[i].PSELP / CH[i].PSELN /
//! CH[i].CONFIG round-tripping plus a deterministic conversion engine:
//!
//! # Bounded conversion engine (held analog inputs)
//!
//! AIN0..7 accept live millivolt levels through `Peripheral::set_adc_channel_input`.
//! PSELP/PSELN select physical inputs, independently of the CH[n] slot; gain,
//! reference, mode and resolution determine signed, saturated conversion codes.
//! See `docs/engineering/nrf52-saadc-held-inputs.md` for the functional contract.
//! START latches the EasyDMA buffer; each SAMPLE appends one ascending-channel
//! scan, stopping at MAXCNT. This is functional scanning, not timed audio.
//!
//! **TASKS_START (0x000):** if ENABLE=1, fires EVENTS_STARTED (0x100) — the
//! peripheral is now armed and waiting for a sample trigger.
//!
//! **TASKS_SAMPLE (0x004):** while armed, converts each enabled CH[n] once,
//! appending derived 16-bit samples to the latched EasyDMA buffer. AMOUNT is
//! cumulative since START; END fires only when full and disarms acquisition. The
//! memory write runs via dual-path EasyDMA (`tick_with_bus` for bare-bus tests,
//! delay-0 `on_event` under Machine + event-scheduler), keeping the register
//! write itself synchronous.
//!
//! **TASKS_STOP (0x008):** fires EVENTS_STOPPED (0x114).
//!
//! # EVENTS write semantics
//!
//! SW writes of 1 are silently ignored (hardware-generated only). SW writes of
//! 0 clear the event register, matching the other Nordic peripherals.
//!
//! # nRF54L field layout
//!
//! The nRF54L SAADC keeps every register offset above but changes four field
//! encodings (nrf54l15.svd, nrfx `hal/nrf_saadc.h` and
//! `bsp/stable/soc/nrfx_soc_defines.h` at 5822caf0):
//! CH[n].PSELP/PSELN select a GPIO by PORT[11:8]/PIN[4:0] with CONNECT[31:30]
//! (an AIN is the pad's position in the part's `SAADC_EXTERNAL_AIN_PSELS`
//! list, given as `ain_pins`); CONFIG.GAIN runs 2, 1, 2/3 … 2/8 with MODE at
//! bit 15; the internal reference is 900 mV; and RESULT.MAXCNT/AMOUNT count
//! bytes (`DMA_BUFFER_UNIFIED_BYTE_ACCESS`), two per 16-bit sample. The
//! external reference (REFSEL = 1) is not modelled: such a channel is skipped.

use crate::{Bus, Peripheral, SimResult};

/// Explicit functional supply assumption for VDD source and VDD/4 reference.
const SAADC_VDD_MV: i64 = 3300;

/// RESOLUTION register (0x5F0) encoding → sample bit-width.
/// 0=8-bit, 1=10-bit, 2=12-bit, 3=14-bit (PS rev 1.7 §6.23).
fn resolution_bits(resolution: u32) -> u32 {
    match resolution & 0x7 {
        0 => 8,
        1 => 10,
        2 => 12,
        _ => 14, // 3 (and reserved values) → 14-bit
    }
}

/// nRF54L internal reference and AVDD/DVDD rails (nrfx
/// `ANALOG_REF_INTERNAL_VAL` and `NRF_SAADC_INPUT_AVDD`/`_DVDD`).
const NRF54L_REFERENCE_MV: i64 = 900;

/// Register-field layout. Offsets are shared; field encodings differ.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SaadcLayout {
    /// nRF52 / nRF53: PSELP is an AIN code, MODE is CONFIG bit 20.
    #[default]
    Nrf52,
    /// nRF54L: PSELP is PORT/PIN/CONNECT, MAXCNT/AMOUNT count bytes.
    Nrf54l,
}

/// No conversion pending.
const PENDING_NONE: u8 = 0;
/// TASKS_SAMPLE was written — run conversions on the next bus tick.
const PENDING_SAMPLE: u8 = 1;

// Tasks
const OFF_TASKS_START: u64 = 0x000;
const OFF_TASKS_SAMPLE: u64 = 0x004;
const OFF_TASKS_STOP: u64 = 0x008;
const OFF_TASKS_CALIBRATEOFFSET: u64 = 0x00C;

// Events
const OFF_EVENTS_STARTED: u64 = 0x100;
const OFF_EVENTS_END: u64 = 0x104;
const OFF_EVENTS_DONE: u64 = 0x108;
const OFF_EVENTS_RESULTDONE: u64 = 0x10C;
const OFF_EVENTS_CALIBRATEDONE: u64 = 0x110;
const OFF_EVENTS_STOPPED: u64 = 0x114;
// EVENTS_CH[i].LIMITH at 0x118 + 8*i, .LIMITL at 0x11C + 8*i.
const OFF_EVENTS_CH_FIRST: u64 = 0x118;
// CH[n].LIMITH = 0x118 + n*8, CH[n].LIMITL = 0x11C + n*8, for n = 0..=7.
// The last one is therefore CH[7].LIMITL at 0x154 — 16 words, matching
// `events_ch: [u32; 16]`.
//
// This was 0x184, which spans 28 words. Offsets 0x158..=0x184 indexed past the
// end of the array and panicked the whole simulator, on the READ path, for any
// firmware that touched them. Reads there now fall through to the default arm
// like any other unmodeled offset.
const OFF_EVENTS_CH_LAST: u64 = 0x154; // CH[7].LIMITL

const OFF_INTEN: u64 = 0x300;
const OFF_INTENSET: u64 = 0x304;
const OFF_INTENCLR: u64 = 0x308;
const OFF_STATUS: u64 = 0x400;
const OFF_ENABLE: u64 = 0x500;

// Per-channel block at 0x510 + 0x10*i, 4 words: PSELP/PSELN/CONFIG/LIMIT.
const OFF_CH_FIRST: u64 = 0x510;
const OFF_CH_LAST: u64 = 0x58C; // CH[7].LIMIT

const OFF_RESOLUTION: u64 = 0x5F0;
const OFF_OVERSAMPLE: u64 = 0x5F4;
const OFF_SAMPLERATE: u64 = 0x5F8;

const OFF_RESULT_PTR: u64 = 0x62C;
const OFF_RESULT_MAXCNT: u64 = 0x630;
const OFF_RESULT_AMOUNT: u64 = 0x634;

#[derive(Debug)]
pub struct Nrf52Saadc {
    events_started: u32,
    events_end: u32,
    events_done: u32,
    events_resultdone: u32,
    events_calibratedone: u32,
    events_stopped: u32,
    events_ch: [u32; 16], // CH[0..7] LIMITH/LIMITL alternating

    inten: u32,
    status: u32,
    enable: u32,
    ch: [u32; 32], // CH[0..7] x 4 registers (PSELP/PSELN/CONFIG/LIMIT)
    resolution: u32,
    oversample: u32,
    samplerate: u32,
    result_ptr: u32,
    result_maxcnt: u32,
    /// Samples written since START (AMOUNT reads this in register units).
    result_amount: u32,
    armed: bool,
    active_ptr: u32,
    /// Buffer capacity in samples, latched from MAXCNT at START.
    active_maxcnt: u32,
    /// Unique pending trigger identity; canceled scheduler entries cannot
    /// accidentally complete a newer trigger after STOP/disable/restart.
    generation: u32,
    scheduled: bool,

    /// Conversion pending for EasyDMA engine (`tick_with_bus` / `on_event`).
    /// One of PENDING_{NONE,SAMPLE}.
    pending: u8,
    /// Physical AIN inputs, not CH[n] converter slots.
    inputs_mv: [Option<u16>; 8],
    layout: SaadcLayout,
    /// nRF54L only: AIN0..AIN7 as `port * 32 + pin`.
    ain_pins: [u8; 8],
}

impl Default for Nrf52Saadc {
    fn default() -> Self {
        let mut ch = [0; 32];
        for slot in ch.chunks_exact_mut(4) {
            slot[3] = 0x7fff_8000; // CH[n].LIMIT: full signed 16-bit range.
        }
        Self {
            events_started: 0,
            events_end: 0,
            events_done: 0,
            events_resultdone: 0,
            events_calibratedone: 0,
            events_stopped: 0,
            inten: 0,
            status: 0,
            enable: 0,
            // nRF52833 PS, RESOLUTION reset = 1 (10 bits).
            resolution: 1,
            oversample: 0,
            samplerate: 0,
            result_ptr: 0,
            result_maxcnt: 0,
            result_amount: 0,
            active_ptr: 0,
            active_maxcnt: 0,
            generation: 0,
            events_ch: [0; 16],
            ch,
            armed: false,
            scheduled: false,
            pending: PENDING_NONE,
            inputs_mv: [None; 8],
            layout: SaadcLayout::default(),
            ain_pins: [0; 8],
        }
    }
}

impl Nrf52Saadc {
    pub fn new() -> Self {
        Self::default()
    }

    /// nRF54L field layout; `ain_pins` lists AIN0..AIN7 as `port * 32 + pin`.
    pub fn nrf54l(ain_pins: [u8; 8]) -> Self {
        let mut saadc = Self {
            layout: SaadcLayout::Nrf54l,
            ain_pins,
            ..Self::default()
        };
        // SVD reset values: CONFIG TACQ = 2, LIMIT high 0x7FFF / low 0x8000.
        for channel in 0..8 {
            saadc.ch[channel * 4 + 2] = 0x0002_0000;
            saadc.ch[channel * 4 + 3] = 0x7FFF_8000;
        }
        saadc
    }

    /// RESULT.MAXCNT/AMOUNT units per 16-bit sample.
    fn bytes_per_count(&self) -> u32 {
        match self.layout {
            SaadcLayout::Nrf52 => 1,
            SaadcLayout::Nrf54l => 2,
        }
    }

    /// Voltage of an nRF54L PSELP/PSELN selector. `None` is an unmodelled or
    /// non-AIN input; a disconnected selector reads 0 V.
    fn nrf54l_input_millivolts(&self, selection: u32) -> Option<i64> {
        match selection >> 30 {
            0 => Some(0),
            1 => {
                let pin = ((selection >> 8) & 0xF) * 32 + (selection & 0x1F);
                let ain = self.ain_pins.iter().position(|&p| u32::from(p) == pin)?;
                Some(self.inputs_mv[ain].map(i64::from).unwrap_or(0))
            }
            2 => match (selection >> 12) & 3 {
                0 | 1 => Some(NRF54L_REFERENCE_MV),
                2 => Some(SAADC_VDD_MV),
                _ => None,
            },
            _ => None,
        }
    }

    fn enabled(&self) -> bool {
        self.enable & 1 != 0
    }

    fn input_millivolts(&self, selection: u32) -> Option<i64> {
        match selection {
            0 => Some(0),
            1..=8 => Some(
                self.inputs_mv[(selection - 1) as usize]
                    .map(i64::from)
                    .unwrap_or(0),
            ),
            9 => Some(SAADC_VDD_MV),
            // VDDHDIV5 (nRF52833/nRF52840). VDDH is not modelled separately;
            // it is taken as VDD.
            0x0D => Some(SAADC_VDD_MV / 5),
            _ => None,
        }
    }

    fn channel_sample(&self, channel: usize) -> Option<i16> {
        if self.layout == SaadcLayout::Nrf54l {
            return self.nrf54l_channel_sample(channel);
        }
        let base = channel * 4;
        let positive = self.ch[base] & 0x1f;
        if positive == 0 {
            return None;
        }
        let config = self.ch[base + 2];
        let differential = config & (1 << 20) != 0;
        let vp = self.input_millivolts(positive)?;
        let vn = if differential {
            self.input_millivolts(self.ch[base + 1] & 0x1f)?
        } else {
            0
        };
        // Nordic SAADC CONFIG.GAIN[10:8], REFSEL[12], MODE[20].
        let (numerator, denominator): (i64, i64) = match (config >> 8) & 7 {
            0 => (1, 6),
            1 => (1, 5),
            2 => (1, 4),
            3 => (1, 3),
            4 => (1, 2),
            5 => (1, 1),
            6 => (2, 1),
            _ => (4, 1),
        };
        let reference = if config & (1 << 12) != 0 {
            SAADC_VDD_MV / 4
        } else {
            600
        };
        Some(self.code(vp - vn, (numerator, denominator), reference, differential))
    }

    /// nRF54L CONFIG: GAIN[10:8], REFSEL[12], MODE[15].
    fn nrf54l_channel_sample(&self, channel: usize) -> Option<i16> {
        let base = channel * 4;
        let positive = self.ch[base];
        if positive >> 30 == 0 {
            return None;
        }
        let config = self.ch[base + 2];
        if config & (1 << 12) != 0 {
            return None;
        }
        let differential = config & (1 << 15) != 0;
        let vp = self.nrf54l_input_millivolts(positive)?;
        let vn = if differential {
            self.nrf54l_input_millivolts(self.ch[base + 1])?
        } else {
            0
        };
        let gain = match (config >> 8) & 7 {
            0 => (2, 1),
            1 => (1, 1),
            g => (2, i64::from(g) + 1),
        };
        Some(self.code(vp - vn, gain, NRF54L_REFERENCE_MV, differential))
    }

    /// `(VP - VN) * GAIN / REFERENCE * 2^bits`, saturated to the resolution.
    fn code(&self, millivolts: i64, gain: (i64, i64), reference: i64, differential: bool) -> i16 {
        let bits = resolution_bits(self.resolution) - u32::from(differential);
        let scale = 1i64 << bits;
        let code = millivolts * gain.0 * scale / (gain.1 * reference);
        let minimum = if differential { -scale } else { 0 };
        code.clamp(minimum, scale - 1) as i16
    }
}

impl Peripheral for Nrf52Saadc {
    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        if let Some(input) = self.inputs_mv.get_mut(channel as usize) {
            *input = Some(millivolts);
            true
        } else {
            false
        }
    }

    fn clear_adc_channel_input(&mut self, channel: u8) -> bool {
        if let Some(input) = self.inputs_mv.get_mut(channel as usize) {
            *input = None;
            true
        } else {
            false
        }
    }

    fn adc_channel_count(&self) -> Option<u8> {
        Some(8)
    }

    // Nordic event interrupt bits correspond to (event offset - 0x100) / 4.
    fn irq_line_level(&self) -> Option<bool> {
        let mut events = self.events_started
            | (self.events_end << 1)
            | (self.events_done << 2)
            | (self.events_resultdone << 3)
            | (self.events_calibratedone << 4)
            | (self.events_stopped << 5);
        for (index, event) in self.events_ch.iter().enumerate() {
            events |= event << (6 + index);
        }
        Some(events & self.inten != 0)
    }

    /// Dual-path EasyDMA: scheduler delay-0 (`on_event`) under Machine +
    /// walk-free + batched tick interval, and `tick_with_bus` for bare-bus
    /// unit tests. No time-driven walk work — SAMPLE completes on the next
    /// cycle via the scheduler under `rec_tick=512`, not at the bus-tick quantum.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn read(&self, _offset: u64) -> SimResult<u8> {
        Ok(0)
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(match offset {
            OFF_TASKS_START | OFF_TASKS_SAMPLE | OFF_TASKS_STOP | OFF_TASKS_CALIBRATEOFFSET => 0,
            OFF_EVENTS_STARTED => self.events_started,
            OFF_EVENTS_END => self.events_end,
            OFF_EVENTS_DONE => self.events_done,
            OFF_EVENTS_RESULTDONE => self.events_resultdone,
            OFF_EVENTS_CALIBRATEDONE => self.events_calibratedone,
            OFF_EVENTS_STOPPED => self.events_stopped,
            OFF_EVENTS_CH_FIRST..=OFF_EVENTS_CH_LAST if offset.is_multiple_of(4) => {
                self.events_ch[((offset - OFF_EVENTS_CH_FIRST) / 4) as usize]
            }
            OFF_INTEN | OFF_INTENSET | OFF_INTENCLR => self.inten,
            OFF_STATUS => self.status,
            OFF_ENABLE => self.enable & 1,
            OFF_CH_FIRST..=OFF_CH_LAST if offset.is_multiple_of(4) => {
                self.ch[((offset - OFF_CH_FIRST) / 4) as usize]
            }
            OFF_RESOLUTION => self.resolution & 0x7,
            OFF_OVERSAMPLE => self.oversample & 0xF,
            OFF_SAMPLERATE => self.samplerate,
            OFF_RESULT_PTR => self.result_ptr,
            OFF_RESULT_MAXCNT => self.result_maxcnt & 0x7FFF,
            OFF_RESULT_AMOUNT => (self.result_amount * self.bytes_per_count()) & 0x7FFF,
            _ => {
                crate::census_reg!("nrf52.saadc:Nrf52Saadc", offset, "read");
                0
            }
        })
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            // ── TASKS (conversion engine; gated on ENABLE) ──────────────────
            // START arms the ADC and fires STARTED synchronously (no RAM).
            OFF_TASKS_START if value != 0 && self.enabled() => {
                self.pending = PENDING_NONE;
                self.scheduled = false;
                self.armed = true;
                self.active_ptr = self.result_ptr;
                self.active_maxcnt = self.result_maxcnt / self.bytes_per_count();
                self.result_amount = 0;
                self.events_started = 1;
            }
            // SAMPLE performs the EasyDMA conversion on the next bus tick.
            OFF_TASKS_SAMPLE
                if value != 0 && self.enabled() && self.armed && self.pending == PENDING_NONE =>
            {
                self.generation = self.generation.wrapping_add(1);
                self.scheduled = false;
                self.pending = PENDING_SAMPLE;
            }
            // STOP fires STOPPED synchronously.
            OFF_TASKS_STOP if value != 0 && self.enabled() => {
                self.pending = PENDING_NONE;
                self.armed = false;
                self.events_stopped = 1;
            }
            // Offset calibration is not modelled; it completes at once so a
            // driver waiting on CALIBRATEDONE does not spin forever.
            OFF_TASKS_CALIBRATEOFFSET if value != 0 && self.enabled() => {
                self.events_calibratedone = 1;
            }
            OFF_TASKS_START | OFF_TASKS_SAMPLE | OFF_TASKS_STOP | OFF_TASKS_CALIBRATEOFFSET => {}
            // EVENTS_*: hardware-generated. SW write-1 is ignored; SW write-0 clears.
            OFF_EVENTS_STARTED if value == 0 => self.events_started = 0,
            OFF_EVENTS_END if value == 0 => self.events_end = 0,
            OFF_EVENTS_DONE if value == 0 => self.events_done = 0,
            OFF_EVENTS_RESULTDONE if value == 0 => self.events_resultdone = 0,
            OFF_EVENTS_CALIBRATEDONE if value == 0 => self.events_calibratedone = 0,
            OFF_EVENTS_STOPPED if value == 0 => self.events_stopped = 0,
            // write-1 falls through to the no-op default (ignored).
            OFF_EVENTS_CH_FIRST..=OFF_EVENTS_CH_LAST if offset.is_multiple_of(4) && value == 0 => {
                self.events_ch[((offset - OFF_EVENTS_CH_FIRST) / 4) as usize] = 0;
            }
            OFF_INTEN => self.inten = value,
            OFF_INTENSET => self.inten |= value,
            OFF_INTENCLR => self.inten &= !value,
            OFF_STATUS => {} // RO
            OFF_ENABLE => {
                self.enable = value & 1;
                if !self.enabled() {
                    self.pending = PENDING_NONE;
                    self.armed = false;
                }
            }
            OFF_CH_FIRST..=OFF_CH_LAST if offset.is_multiple_of(4) => {
                self.ch[((offset - OFF_CH_FIRST) / 4) as usize] = value;
            }
            OFF_RESOLUTION => self.resolution = value & 0x7,
            OFF_OVERSAMPLE => self.oversample = value & 0xF,
            OFF_SAMPLERATE => self.samplerate = value,
            OFF_RESULT_PTR => self.result_ptr = value,
            OFF_RESULT_MAXCNT => self.result_maxcnt = value & 0x7FFF,
            OFF_RESULT_AMOUNT => {} // RO
            _ => {
                crate::census_reg!("nrf52.saadc:Nrf52Saadc", offset, "write");
            }
        }
        Ok(())
    }

    /// Dual path: bus_tick for bare-bus tests; on_event for scheduler.
    fn needs_bus_tick(&self) -> bool {
        self.pending != PENDING_NONE
    }

    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        if self.pending == PENDING_SAMPLE {
            self.do_easydma_sample(bus);
        }
    }

    fn uses_scheduler(&self) -> bool {
        true
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if self.pending == PENDING_SAMPLE && !self.scheduled {
            self.scheduled = true;
            vec![(0, self.generation)] // SAMPLE scan (delay-0 → next cycle)
        } else {
            Vec::new()
        }
    }

    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if event_token == self.generation && self.pending == PENDING_SAMPLE {
            self.do_easydma_sample(bus);
        }
        crate::sched::EventResult {
            raise_own_irq: self.irq_line_level() == Some(true),
            ..Default::default()
        }
    }
}

impl Nrf52Saadc {
    /// One functional scan shared by bare-bus and scheduler paths. nRF52833
    /// PS v1.7 §§6.21.3–6.21.4 (pp577–579): one SAMPLE visits enabled channels
    /// once, ascending; END is buffer-full, AMOUNT counts since START. Exact
    /// conversion timing, oversampling, burst and timer/PPI are unmodeled.
    fn do_easydma_sample(&mut self, bus: &mut dyn Bus) {
        if self.pending != PENDING_SAMPLE {
            return;
        }
        self.pending = PENDING_NONE;
        self.scheduled = false;

        let ptr = self.active_ptr as u64;
        let samples: Vec<(usize, i16)> = (0..8)
            .filter_map(|channel| self.channel_sample(channel).map(|sample| (channel, sample)))
            .collect();
        if samples.is_empty() {
            return;
        }
        let remaining = self.active_maxcnt.saturating_sub(self.result_amount);
        if remaining == 0 {
            return;
        }
        // nRF52833 PS, SAADC: Event monitoring using limits; CH[n].LIMIT,
        // EVENTS_CH[n].LIMITH/LIMITL and INTEN. The register descriptions
        // specify inclusive comparisons, with signed 16-bit thresholds.
        // https://docs.nordicsemi.com/r/bundle/ps_nrf52833/page/saadc.html
        // Monitor converted channels, independently of the IRQ enable mask.
        for &(channel, sample) in samples.iter().take(remaining as usize) {
            let limit = self.ch[channel * 4 + 3];
            let low = limit as i16;
            let high = (limit >> 16) as i16;
            // LOW > HIGH is outside the documented configuration contract.
            if low <= high {
                self.events_ch[channel * 2] |= u32::from(sample >= high);
                self.events_ch[channel * 2 + 1] |= u32::from(sample <= low);
            }
        }
        crate::with_device_write_bypass(bus, |bus| {
            for &(_, sample) in samples.iter().take(remaining as usize) {
                let sample = sample.to_le_bytes();
                let base = ptr + u64::from(self.result_amount) * 2;
                let _ = bus.write_u8(base, sample[0]);
                let _ = bus.write_u8(base + 1, sample[1]);
                self.result_amount += 1;
            }
        });
        self.events_done = 1;
        self.events_resultdone = 1;
        if self.result_amount == self.active_maxcnt {
            self.events_end = 1;
            self.armed = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bus, DmaRequest, SimulationConfig};
    use std::collections::HashMap;

    // ── Minimal flat-RAM bus (mirrors the TWIM test harness) ──────────────────
    struct FlatRam {
        mem: HashMap<u64, u8>,
        config: SimulationConfig,
    }

    impl FlatRam {
        fn new() -> Self {
            Self {
                mem: HashMap::new(),
                config: SimulationConfig::default(),
            }
        }
        fn read_slice(&self, base: u64, len: usize) -> Vec<u8> {
            (0..len)
                .map(|i| *self.mem.get(&(base + i as u64)).unwrap_or(&0))
                .collect()
        }
    }

    impl Bus for FlatRam {
        fn read_u8(&self, addr: u64) -> crate::SimResult<u8> {
            Ok(*self.mem.get(&addr).unwrap_or(&0))
        }
        fn write_u8(&mut self, addr: u64, value: u8) -> crate::SimResult<()> {
            self.mem.insert(addr, value);
            Ok(())
        }
        fn tick_peripherals(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn execute_dma(&mut self, _requests: &[DmaRequest]) -> crate::SimResult<()> {
            Ok(())
        }
        fn config(&self) -> &SimulationConfig {
            &self.config
        }
    }

    fn convert(s: &mut Nrf52Saadc, count: u32) -> Vec<i16> {
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, count).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        for _ in 0..count {
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
        }
        bus.read_slice(0x2000_0000, count as usize * 2)
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    fn set_limits(s: &mut Nrf52Saadc, channel: u64, low: i16, high: i16) {
        let value = u32::from(low as u16) | (u32::from(high as u16) << 16);
        s.write_u32(OFF_CH_FIRST + channel * 0x10 + 12, value)
            .unwrap();
    }

    #[test]
    fn reset_resolution_drives_dma_limits_and_irq_without_driver_override() {
        // Do not use convert(): it explicitly selects 12 bits and would hide
        // an incorrect reset value. Exercise both conversion delivery paths.
        for scheduled in [false, true] {
            let mut s = Nrf52Saadc::new();
            let mut bus = FlatRam::new();
            assert_eq!(s.read_u32(OFF_RESOLUTION).unwrap(), 1);
            s.set_adc_channel_input(0, 1350);
            s.write_u32(OFF_CH_FIRST, 1).unwrap();
            // The reset 10-bit code is 384; an erroneous 8-bit reset gives 96.
            s.write_u32(OFF_CH_FIRST + 12, (384 << 16) | 100).unwrap();
            s.write_u32(OFF_INTENSET, 1 << 6).unwrap(); // CH[0].LIMITH
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
            s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            if scheduled {
                let token = s.take_scheduled_events()[0].1;
                assert!(
                    s.on_event(token, &mut crate::sched::EventScheduler::new(), &mut bus)
                        .raise_own_irq
                );
            } else {
                s.tick_with_bus(&mut bus);
            }
            assert_eq!(bus.read_slice(0x2000_0000, 2), 384i16.to_le_bytes());
            assert_eq!(s.read_u32(OFF_RESULT_AMOUNT).unwrap(), 1);
            assert_eq!(s.read_u32(OFF_EVENTS_END).unwrap(), 1);
            assert_eq!(s.read_u32(OFF_EVENTS_CH_FIRST).unwrap(), 1);
            assert_eq!(s.read_u32(OFF_EVENTS_CH_FIRST + 4).unwrap(), 0);
            assert_eq!(s.irq_line_level(), Some(true));
        }
    }

    #[test]
    fn reset_resolution_preserves_signed_codes_and_explicit_overrides() {
        let mut s = Nrf52Saadc::default();
        s.set_adc_channel_input(0, 450);
        s.set_adc_channel_input(1, 1350);
        s.write_u32(OFF_CH_FIRST, 1).unwrap();
        s.write_u32(OFF_CH_FIRST + 4, 2).unwrap();
        s.write_u32(OFF_CH_FIRST + 8, 1 << 20).unwrap(); // differential
        assert_eq!(s.channel_sample(0), Some(-128));
        // Drivers retain the full supported selection, including explicit 8-bit.
        for (selection, expected) in [(0, -32), (1, -128), (2, -512), (3, -2048)] {
            s.write_u32(OFF_RESOLUTION, selection).unwrap();
            assert_eq!(s.channel_sample(0), Some(expected));
        }
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_ENABLE, 0).unwrap();
        assert_eq!(
            s.read_u32(OFF_RESOLUTION).unwrap(),
            3,
            "disable is not reset"
        );
        assert_eq!(Nrf52Saadc::new().read_u32(OFF_RESOLUTION).unwrap(), 1);
    }

    #[test]
    fn limit_reset_range_and_inclusive_thresholds_for_every_channel() {
        for channel in 0..8u64 {
            let mut s = Nrf52Saadc::default();
            assert_eq!(s.read_u32(0x51c + channel * 16).unwrap(), 0x7fff_8000);
            s.set_adc_channel_input(3, 1350);
            s.write_u32(OFF_CH_FIRST + channel * 16, 4).unwrap();
            assert_eq!(convert(&mut s, 1), vec![1536]);
            assert!(s.events_ch.iter().all(|&event| event == 0));
            let high_event = OFF_EVENTS_CH_FIRST + channel * 8;
            for (low, high, expected) in [
                (1535, 1537, [0, 0]),
                (1535, 1536, [1, 0]),
                (1536, 1537, [0, 1]),
                (1536, 1536, [1, 1]),
                (1600, 1700, [0, 1]),
                (1400, 1500, [1, 0]),
            ] {
                s.write_u32(high_event, 0).unwrap();
                s.write_u32(high_event + 4, 0).unwrap();
                set_limits(&mut s, channel, low, high);
                assert_eq!(convert(&mut s, 1), vec![1536]);
                assert_eq!(s.read_u32(high_event).unwrap(), expected[0]);
                assert_eq!(s.read_u32(high_event + 4).unwrap(), expected[1]);
                for other in 0..8 {
                    if other != channel as usize {
                        assert_eq!(&s.events_ch[other * 2..other * 2 + 2], &[0, 0]);
                    }
                }
            }
        }
    }

    #[test]
    fn differential_limit_comparisons_are_signed_and_latched_until_cleared() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(0, 1200);
        s.set_adc_channel_input(1, 1800);
        s.write_u32(0x510, 1).unwrap();
        s.write_u32(0x514, 2).unwrap();
        s.write_u32(0x518, 1 << 20).unwrap();
        set_limits(&mut s, 0, -341, -300);
        assert_eq!(convert(&mut s, 1), vec![-341]);
        assert_eq!(&s.events_ch[..2], &[0, 1]);
        // A result between negative bounds must not set either event.
        s.write_u32(0x11c, 0).unwrap();
        set_limits(&mut s, 0, -342, -340);
        assert_eq!(convert(&mut s, 1), vec![-341]);
        assert_eq!(&s.events_ch[..2], &[0, 0]);
        set_limits(&mut s, 0, -400, -341);
        assert_eq!(convert(&mut s, 1), vec![-341]);
        assert_eq!(&s.events_ch[..2], &[1, 0]);
        // Return inside the range; hardware events remain sticky.
        set_limits(&mut s, 0, -342, -340);
        convert(&mut s, 1);
        assert_eq!(&s.events_ch[..2], &[1, 0]);
        s.write_u32(0x118, 1).unwrap();
        assert_eq!(s.read_u32(0x118).unwrap(), 1);
        s.write_u32(0x118, 0).unwrap();
        assert_eq!(s.read_u32(0x118).unwrap(), 0);
    }

    #[test]
    fn each_limit_event_routes_its_own_irq_bit_on_scheduled_conversion() {
        for channel in 0..8u64 {
            for high in [true, false] {
                let mut s = Nrf52Saadc::new();
                let mut bus = FlatRam::new();
                let mut scheduler = crate::sched::EventScheduler::new();
                s.set_adc_channel_input(0, 900); // 12-bit output =1024
                s.write_u32(OFF_CH_FIRST + channel * 16, 1).unwrap();
                set_limits(&mut s, channel, if high { 0 } else { 1024 }, 1024);
                s.write_u32(OFF_ENABLE, 1).unwrap();
                s.write_u32(OFF_RESOLUTION, 2).unwrap();
                s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
                s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
                s.write_u32(OFF_TASKS_START, 1).unwrap();
                s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
                let token = s.take_scheduled_events()[0].1;
                assert!(!s.on_event(token, &mut scheduler, &mut bus).raise_own_irq);
                assert_eq!(bus.read_slice(0x2000_0000, 2), 1024i16.to_le_bytes());
                let index = channel * 2 + u64::from(!high);
                // Another slot's enable cannot assert this slot's interrupt.
                let unrelated = 1 << (6 + (index + 2) % 16);
                s.write_u32(OFF_INTENSET, unrelated).unwrap();
                assert_eq!(s.irq_line_level(), Some(false));
                let mask = 1 << (6 + index);
                s.write_u32(OFF_INTENSET, mask).unwrap();
                assert_eq!(s.irq_line_level(), Some(true));
                assert!(s.on_event(token, &mut scheduler, &mut bus).raise_own_irq);
                s.write_u32(OFF_INTENCLR, mask).unwrap();
                assert_eq!(s.irq_line_level(), Some(false));
                s.write_u32(OFF_INTENSET, mask).unwrap();
                s.write_u32(OFF_EVENTS_CH_FIRST + index * 4, 0).unwrap();
                assert_eq!(s.irq_line_level(), Some(false));
            }
        }
    }

    #[test]
    fn sparse_scan_preserves_channel_slots_and_stops_monitoring_at_maxcnt() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        s.set_adc_channel_input(0, 900);
        s.set_adc_channel_input(3, 1350);
        s.write_u32(0x520, 1).unwrap(); // CH1 ->1024
        s.write_u32(0x580, 4).unwrap(); // CH7 ->1536
        set_limits(&mut s, 1, 1024, 2000);
        set_limits(&mut s, 7, 0, 1536);
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
        bus.write_u8(0x2000_0002, 0xa5).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(bus.read_slice(0x2000_0000, 3), vec![0, 4, 0xa5]);
        assert_eq!(s.result_amount, 1);
        assert_eq!(s.events_end, 1);
        let mut expected = [0; 16];
        expected[3] = 1; // CH1 low, not packed DMA slot0
        assert_eq!(s.events_ch, expected);
        // Give the complete scan room: CH7 now produces its own event.
        s.write_u32(OFF_RESULT_MAXCNT, 2).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        expected[14] = 1;
        assert_eq!(s.events_ch, expected);
    }

    #[test]
    fn canceled_and_disconnected_scans_do_not_generate_limit_events() {
        for scheduled in [false, true] {
            for cancel in [OFF_TASKS_STOP, OFF_ENABLE] {
                let mut s = Nrf52Saadc::new();
                let mut bus = FlatRam::new();
                let mut scheduler = crate::sched::EventScheduler::new();
                set_limits(&mut s, 0, 0, 0);
                s.write_u32(0x510, 1).unwrap();
                s.write_u32(OFF_ENABLE, 1).unwrap();
                s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
                s.write_u32(OFF_TASKS_START, 1).unwrap();
                s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
                let token = s.take_scheduled_events()[0].1;
                s.write_u32(cancel, u32::from(cancel == OFF_TASKS_STOP))
                    .unwrap();
                if scheduled {
                    s.on_event(token, &mut scheduler, &mut bus);
                } else {
                    s.tick_with_bus(&mut bus);
                }
                assert!(s.events_ch.iter().all(|&event| event == 0));
                assert_eq!(s.result_amount, 0);
                s.write_u32(0x510, 0).unwrap();
                convert(&mut s, 1);
                assert!(s.events_ch.iter().all(|&event| event == 0));
            }
        }
    }

    #[test]
    fn microphone_ain3_is_selected_by_pselp4_independently_of_channel_slot() {
        let mut s = Nrf52Saadc::new();
        assert_eq!(s.adc_channel_count(), Some(8));
        assert!(s.set_adc_channel_input(3, 1350));
        assert!(!s.set_adc_channel_input(8, 999));
        // Put AIN3 in converter slot7, proving neither number is a GPIO index.
        s.write_u32(OFF_CH_FIRST + 7 * 0x10, 4).unwrap();
        assert_eq!(convert(&mut s, 2), vec![1536, 1536]);
        s.set_adc_channel_input(3, 2700);
        assert_eq!(convert(&mut s, 1), vec![3072]);
        s.write_u32(OFF_CH_FIRST + 7 * 0x10, 0x8000_0004).unwrap();
        assert_eq!(convert(&mut s, 1), vec![3072]); // reserved selector bits ignored
    }

    #[test]
    fn vddhdiv5_keeps_its_result_slot_in_a_scan() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(0, 600);
        s.write_u32(OFF_CH_FIRST, 1).unwrap(); // CH[0] = AIN0
        s.write_u32(OFF_CH_FIRST + 0x10, 0x0D).unwrap(); // CH[1] = VDDHDIV5
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 2).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(
            s.read_u32(OFF_RESULT_AMOUNT).unwrap(),
            2,
            "one SAMPLE, two channels"
        );
        assert_eq!(s.read_u32(OFF_EVENTS_END).unwrap(), 1);
        let r = bus.read_slice(0x2000_0000, 4);
        // 3300 mV / 5 at gain 1/6, 0.6 V reference, 12 bits, truncated.
        assert_eq!(i16::from_le_bytes([r[2], r[3]]), 750);
    }

    #[test]
    fn calibrate_offset_completes() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_TASKS_CALIBRATEOFFSET, 1).unwrap();
        assert_eq!(s.read_u32(OFF_EVENTS_CALIBRATEDONE).unwrap(), 1);
    }

    #[test]
    fn all_gains_and_vdd_reference_change_actual_dma_codes() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 150);
        s.write_u32(0x510, 4).unwrap();
        for (gain, expected) in [170, 204, 256, 341, 512, 1024, 2048, 4095]
            .into_iter()
            .enumerate()
        {
            s.write_u32(0x518, (gain as u32) << 8).unwrap();
            assert_eq!(convert(&mut s, 1), vec![expected], "GAIN={gain}");
        }
        s.set_adc_channel_input(3, 600);
        s.write_u32(0x518, (5 << 8) | (1 << 12)).unwrap();
        assert_eq!(convert(&mut s, 1), vec![2978]); // 600/825 *4096
        s.write_u32(0x510, 9).unwrap(); // internal VDD source =3300mV
        s.write_u32(0x518, 1 << 12).unwrap();
        assert_eq!(convert(&mut s, 1), vec![2730]);
    }

    #[test]
    fn differential_results_are_signed_and_saturate_to_resolution() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 1200);
        s.set_adc_channel_input(2, 1800);
        s.write_u32(0x510, 4).unwrap();
        s.write_u32(0x514, 3).unwrap();
        s.write_u32(0x518, 1 << 20).unwrap();
        assert_eq!(convert(&mut s, 1), vec![-341]);
        s.set_adc_channel_input(3, 1800);
        s.set_adc_channel_input(2, 1200);
        assert_eq!(convert(&mut s, 1), vec![341]);
        s.set_adc_channel_input(3, 0);
        s.set_adc_channel_input(2, u16::MAX);
        assert_eq!(convert(&mut s, 1), vec![-2048]);
        s.set_adc_channel_input(3, u16::MAX);
        s.set_adc_channel_input(2, 0);
        assert_eq!(convert(&mut s, 1), vec![2047]);
        s.write_u32(0x518, 0).unwrap();
        assert_eq!(convert(&mut s, 1), vec![4095]);
    }

    #[test]
    fn single_ended_ignores_negative_selector_and_preserves_resolution_scaling() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 1350);
        s.write_u32(0x510, 4).unwrap();
        s.write_u32(0x514, 99).unwrap(); // ignored outside differential mode
        for (resolution, expected) in [(0, 96), (1, 384), (2, 1536), (3, 6144)] {
            s.write_u32(OFF_RESOLUTION, resolution).unwrap();
            assert_eq!(s.channel_sample(0), Some(expected));
        }
    }

    #[test]
    fn scan_visits_only_enabled_slots_and_does_not_invent_disconnected_samples() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 1350);
        s.set_adc_channel_input(0, 900);
        s.write_u32(0x520, 4).unwrap(); // slot1 AIN3
        s.write_u32(0x540, 1).unwrap(); // slot3 AIN0
        assert_eq!(convert(&mut s, 5), vec![1536, 1024, 1536, 1024, 1536]);
        s.write_u32(0x520, 0).unwrap();
        s.write_u32(0x540, 0).unwrap();
        assert_eq!(convert(&mut s, 1), vec![0]); // untouched RAM
        assert_eq!(s.result_amount, 0);
        s.write_u32(0x510, 31).unwrap(); // invalid selector does not enable input
        assert_eq!(convert(&mut s, 1), vec![0]);
        assert_eq!(s.result_amount, 0);
    }

    #[test]
    fn clear_input_grounds_inputs_without_inventing_a_legacy_source() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 1350);
        s.write_u32(0x510, 1).unwrap(); // undriven AIN0 while AIN3 is held
        assert_eq!(convert(&mut s, 1), vec![0]);
        assert!(s.clear_adc_channel_input(3));
        assert!(!s.clear_adc_channel_input(8));
        assert_eq!(convert(&mut s, 1), vec![0]);
        s.write_u32(0x510, 0).unwrap(); // disconnected converter
        assert_eq!(convert(&mut s, 1), vec![0]);
        assert_eq!(s.result_amount, 0);
    }

    #[test]
    fn level_irq_uses_correct_event_bits_and_clears_with_event_or_mask() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(3, 1350);
        s.write_u32(0x510, 4).unwrap();
        convert(&mut s, 1);
        assert_eq!(s.irq_line_level(), Some(false));
        s.write_u32(OFF_INTENSET, 1 << 3).unwrap(); // RESULTDONE
        assert_eq!(s.irq_line_level(), Some(true));
        s.write_u32(OFF_EVENTS_RESULTDONE, 0).unwrap();
        assert_eq!(s.irq_line_level(), Some(false));
        s.write_u32(OFF_INTENSET, 1 << 1).unwrap(); // END still latched
        assert_eq!(s.irq_line_level(), Some(true));
        s.write_u32(OFF_INTENCLR, 1 << 1).unwrap();
        assert_eq!(s.irq_line_level(), Some(false));
    }

    #[test]
    fn scheduled_completion_delivers_enabled_irq_without_legacy_walk() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        let mut scheduler = crate::sched::EventScheduler::new();
        s.set_adc_channel_input(3, 1350);
        s.write_u32(0x510, 4).unwrap();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
        s.write_u32(OFF_INTENSET, 1 << 3).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        assert_eq!(s.take_scheduled_events(), vec![(0, 1)]);
        assert!(s.on_event(1, &mut scheduler, &mut bus).raise_own_irq);
        assert_eq!(bus.read_slice(0x2000_0000, 2), 1536i16.to_le_bytes());
        s.write_u32(OFF_EVENTS_RESULTDONE, 0).unwrap();
        assert_eq!(s.irq_line_level(), Some(false));
    }

    #[test]
    fn stop_or_disable_cancels_pending_conversion() {
        for cancel in [OFF_TASKS_STOP, OFF_ENABLE] {
            let mut s = Nrf52Saadc::new();
            let mut bus = FlatRam::new();
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.write_u32(cancel, u32::from(cancel == OFF_TASKS_STOP))
                .unwrap();
            s.tick_with_bus(&mut bus);
            assert_eq!(s.events_end, 0);
            assert_eq!(s.result_amount, 0);
        }
    }

    #[test]
    fn resolution_masks_to_3_bits() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_RESOLUTION, 0xFF).unwrap();
        assert_eq!(s.read_u32(OFF_RESOLUTION).unwrap(), 7);
    }

    #[test]
    fn channel0_config_round_trips() {
        let mut s = Nrf52Saadc::new();
        // CH[0].CONFIG = +0x518 → offset 0x008 within channel block.
        s.write_u32(0x518, 0x0002_0210).unwrap();
        assert_eq!(s.read_u32(0x518).unwrap(), 0x0002_0210);
    }

    #[test]
    fn start_sets_started_when_enabled() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        assert_eq!(s.read_u32(OFF_EVENTS_STARTED).unwrap(), 1);
    }

    #[test]
    fn start_ignored_when_disabled() {
        let mut s = Nrf52Saadc::new();
        // ENABLE left at 0.
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        assert_eq!(s.read_u32(OFF_EVENTS_STARTED).unwrap(), 0);
    }

    #[test]
    fn sample_writes_easydma_result_and_fires_events() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        let base: u64 = 0x2000_0000;

        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(0x510, 1).unwrap(); // CH[0] selects AIN0
        s.set_adc_channel_input(0, 3000);
        s.write_u32(OFF_RESOLUTION, 2).unwrap(); // 12-bit
        s.write_u32(OFF_RESULT_PTR, base as u32).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 4).unwrap();

        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        // Events not set before the bus tick performs the conversion.
        assert_eq!(s.read_u32(OFF_EVENTS_END).unwrap(), 0);
        assert!(s.needs_bus_tick());

        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 1, "one SAMPLE is one single-channel scan");
        assert_eq!(s.events_end, 0, "partial buffer is not END");
        for _ in 1..4 {
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
        }

        assert_eq!(s.read_u32(OFF_EVENTS_END).unwrap(), 1, "END fired");
        assert_eq!(
            s.read_u32(OFF_EVENTS_RESULTDONE).unwrap(),
            1,
            "RESULTDONE fired"
        );
        assert_eq!(s.read_u32(OFF_RESULT_AMOUNT).unwrap(), 4, "AMOUNT = MAXCNT");
        assert!(!s.needs_bus_tick(), "pending cleared after tick");

        // Four little-endian 16-bit samples of the 12-bit converted code (3413).
        let code = 3413u16;
        assert_eq!(code, 3413, "12-bit code = (3.0/3.6) * 4096");
        let expect: Vec<u8> = (0..4).flat_map(|_| code.to_le_bytes()).collect();
        assert_eq!(bus.read_slice(base, 8), expect, "RESULT buffer filled");
    }

    #[test]
    fn held_source_scales_with_resolution() {
        let mut s = Nrf52Saadc::new();
        s.set_adc_channel_input(0, 3000);
        s.write_u32(0x510, 1).unwrap();
        for (resolution, expected) in [(3, 13653), (2, 3413), (1, 853), (0, 213)] {
            s.write_u32(OFF_RESOLUTION, resolution).unwrap();
            assert_eq!(s.channel_sample(0), Some(expected));
        }
    }

    #[test]
    fn sample_written_to_dma_changes_with_resolution() {
        let base: u64 = 0x2000_0000;
        let run = |res: u32| -> u16 {
            let mut s = Nrf52Saadc::new();
            let mut bus = FlatRam::new();
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(OFF_RESOLUTION, res).unwrap();
            s.write_u32(OFF_RESULT_PTR, base as u32).unwrap();
            s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
            s.write_u32(0x510, 1).unwrap();
            s.set_adc_channel_input(0, 3000);
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
            u16::from_le_bytes([bus.read_u8(base).unwrap(), bus.read_u8(base + 1).unwrap()])
        };
        assert_eq!(run(2), 3413, "12-bit code in DMA buffer");
        assert_eq!(run(1), 853, "10-bit code in DMA buffer");
        assert_ne!(run(2), run(1), "DMA result tracks RESOLUTION");
    }

    #[test]
    fn sample_ignored_when_disabled() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_RESULT_MAXCNT, 4).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        assert!(
            !s.needs_bus_tick(),
            "disabled SAADC does not arm conversion"
        );
    }

    #[test]
    fn stop_sets_stopped_when_enabled() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_TASKS_STOP, 1).unwrap();
        assert_eq!(s.read_u32(OFF_EVENTS_STOPPED).unwrap(), 1);
    }

    #[test]
    fn sample_schedules_delay0_event() {
        let mut s = Nrf52Saadc::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        assert!(s.uses_scheduler());
        assert!(s.take_scheduled_events().is_empty());
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        assert_eq!(s.take_scheduled_events(), vec![(0, 1)]);
    }

    #[test]
    fn on_event_completes_easydma_sample() {
        use crate::sched::EventScheduler;

        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        let base: u64 = 0x2000_0000;

        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap(); // 12-bit
        s.write_u32(OFF_RESULT_PTR, base as u32).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 2).unwrap();
        s.write_u32(0x510, 1).unwrap();
        s.set_adc_channel_input(0, 3000);
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();

        let mut sched = EventScheduler::new();
        let _ = s.on_event(1, &mut sched, &mut bus);
        assert_eq!(s.result_amount, 1);
        assert_eq!(s.events_end, 0);
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        let token = s.take_scheduled_events()[0].1;
        let _ = s.on_event(token, &mut sched, &mut bus);

        assert_eq!(s.read_u32(OFF_EVENTS_END).unwrap(), 1);
        assert_eq!(s.read_u32(OFF_EVENTS_RESULTDONE).unwrap(), 1);
        assert_eq!(s.read_u32(OFF_RESULT_AMOUNT).unwrap(), 2);
        assert!(!s.needs_bus_tick());
        let code = 3413u16;
        let expect: Vec<u8> = (0..2).flat_map(|_| code.to_le_bytes()).collect();
        assert_eq!(bus.read_slice(base, 4), expect);
    }

    #[test]
    fn start_required_and_end_disarms_until_next_start() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(0x510, 9).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        assert!(!s.needs_bus_tick());
        assert!(s.take_scheduled_events().is_empty());
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 1);
        assert_eq!(s.events_end, 1);
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        assert!(!s.needs_bus_tick());
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        assert_eq!(s.result_amount, 0);
        assert_eq!(s.events_end, 1, "START does not clear latched events");
    }

    #[test]
    fn sparse_scans_append_partial_last_scan_without_overwriting_sentinel() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        s.set_adc_channel_input(3, 1350);
        s.set_adc_channel_input(0, 900);
        s.write_u32(0x520, 4).unwrap(); // slot1
        s.write_u32(0x580, 1).unwrap(); // slot7
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 3).unwrap();
        bus.write_u8(0x2000_0006, 0xaa).unwrap();
        bus.write_u8(0x2000_0007, 0xbb).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 2);
        assert_eq!(s.events_done, 1);
        assert_eq!(s.events_resultdone, 1);
        assert_eq!(s.events_end, 0);
        s.write_u32(OFF_EVENTS_DONE, 0).unwrap();
        s.write_u32(OFF_EVENTS_RESULTDONE, 0).unwrap();
        s.set_adc_channel_input(3, 2700);
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 3);
        assert_eq!(s.events_end, 1);
        assert_eq!(s.events_done, 1);
        assert_eq!(s.events_resultdone, 1);
        assert_eq!(
            bus.read_slice(0x2000_0000, 8),
            [0, 6, 0, 4, 0, 12, 0xaa, 0xbb]
        );
    }

    #[test]
    fn pointer_and_count_edits_apply_only_to_next_start() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(0x510, 9).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 2).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0010).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 1).unwrap();
        for _ in 0..2 {
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
        }
        assert_eq!(s.result_amount, 2);
        assert_eq!(bus.read_slice(0x2000_0000, 4), [0xaa, 0x0e, 0xaa, 0x0e]);
        assert_eq!(bus.read_slice(0x2000_0010, 2), [0, 0]);
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 1);
        assert_eq!(bus.read_slice(0x2000_0010, 2), [0xaa, 0x0e]);
    }

    #[test]
    fn cancellation_preserves_partial_amount_and_stale_event_cannot_drain_restart() {
        for cancel in [OFF_TASKS_STOP, OFF_ENABLE, OFF_TASKS_START] {
            let mut s = Nrf52Saadc::new();
            let mut bus = FlatRam::new();
            let mut scheduler = crate::sched::EventScheduler::new();
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(0x510, 9).unwrap();
            s.write_u32(OFF_RESULT_MAXCNT, 3).unwrap();
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            let stale = s.take_scheduled_events()[0].1;
            assert!(
                s.take_scheduled_events().is_empty(),
                "one queue entry per trigger"
            );
            s.write_u32(cancel, u32::from(cancel != OFF_ENABLE))
                .unwrap();
            assert_eq!(s.result_amount, u32::from(cancel != OFF_TASKS_START));
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            let current = s.take_scheduled_events()[0].1;
            assert_ne!(stale, current);
            s.on_event(stale, &mut scheduler, &mut bus);
            assert_eq!(s.result_amount, 0);
            assert!(s.needs_bus_tick());
            s.on_event(current, &mut scheduler, &mut bus);
            assert_eq!(s.result_amount, 1);
            assert!(!s.needs_bus_tick());
        }
    }

    #[test]
    fn zero_maxcnt_never_invents_conversion_events_or_writes() {
        let mut s = Nrf52Saadc::new();
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(0x510, 9).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.result_amount, 0);
        assert_eq!(
            (s.events_done, s.events_resultdone, s.events_end),
            (0, 0, 0)
        );
        assert!(bus.mem.is_empty());
    }

    #[test]
    fn disconnected_or_invalid_slots_never_fabricate_samples_or_events() {
        for selector in [0, 31] {
            let mut s = Nrf52Saadc::new();
            let mut bus = FlatRam::new();
            s.write_u32(OFF_ENABLE, 1).unwrap();
            s.write_u32(0x510, selector).unwrap();
            s.write_u32(OFF_RESULT_MAXCNT, 2).unwrap();
            s.write_u32(OFF_TASKS_START, 1).unwrap();
            s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
            s.tick_with_bus(&mut bus);
            assert_eq!(s.result_amount, 0);
            assert_eq!(
                (s.events_done, s.events_resultdone, s.events_end),
                (0, 0, 0)
            );
            assert!(bus.mem.is_empty());
        }
    }

    /// nRF54L15 AIN0..AIN7 = P1.04..P1.07, P1.11..P1.14 (nrfx).
    const NRF54L15_AIN_PINS: [u8; 8] = [36, 37, 38, 39, 43, 44, 45, 46];

    /// nRF54L PSELP: CONNECT = AnalogInput, PORT[11:8], PIN[4:0].
    fn nrf54l_pin(port: u32, pin: u32) -> u32 {
        (1 << 30) | (port << 8) | pin
    }

    #[test]
    fn nrf54l_pselp_selects_a_pad_and_maxcnt_counts_bytes() {
        let mut s = Nrf52Saadc::nrf54l(NRF54L15_AIN_PINS);
        assert_eq!(s.read_u32(OFF_CH_FIRST + 8).unwrap(), 0x0002_0000);
        s.set_adc_channel_input(1, 1800); // AIN1 = P1.05
        s.set_adc_channel_input(5, 900); // AIN5 = P1.12
                                         // GAIN 2/8 (code 7): full scale 3600 mV at the 900 mV reference.
        s.write_u32(OFF_CH_FIRST, nrf54l_pin(1, 5)).unwrap();
        s.write_u32(OFF_CH_FIRST + 8, 7 << 8).unwrap();
        s.write_u32(OFF_CH_FIRST + 0x10, nrf54l_pin(1, 12)).unwrap();
        s.write_u32(OFF_CH_FIRST + 0x18, 7 << 8).unwrap();
        // Two 16-bit samples are four bytes.
        let mut bus = FlatRam::new();
        s.write_u32(OFF_ENABLE, 1).unwrap();
        s.write_u32(OFF_RESOLUTION, 2).unwrap();
        s.write_u32(OFF_RESULT_PTR, 0x2000_0000).unwrap();
        s.write_u32(OFF_RESULT_MAXCNT, 4).unwrap();
        s.write_u32(OFF_TASKS_START, 1).unwrap();
        s.write_u32(OFF_TASKS_SAMPLE, 1).unwrap();
        s.tick_with_bus(&mut bus);
        assert_eq!(s.read_u32(OFF_RESULT_AMOUNT).unwrap(), 4);
        assert_eq!(s.events_end, 1, "four bytes fill the buffer");
        assert_eq!(bus.read_slice(0x2000_0000, 4), [0x00, 0x08, 0x00, 0x04]);
    }

    #[test]
    fn nrf54l_gain_internal_inputs_and_unmodelled_selectors() {
        let sample = |pselp: u32, config: u32| {
            let mut s = Nrf52Saadc::nrf54l(NRF54L15_AIN_PINS);
            s.set_adc_channel_input(0, 300); // AIN0 = P1.04
            s.write_u32(OFF_CH_FIRST, pselp).unwrap();
            s.write_u32(OFF_CH_FIRST + 8, config).unwrap();
            convert(&mut s, 2)
                .first()
                .copied()
                .filter(|_| s.result_amount > 0)
        };
        // Gain 2 (reset code 0) and gain 1 at 12 bit, 900 mV reference.
        assert_eq!(sample(nrf54l_pin(1, 4), 0), Some(2730));
        assert_eq!(sample(nrf54l_pin(1, 4), 1 << 8), Some(1365));
        // Internal VDD (INTERNAL = 2) at gain 2/8.
        assert_eq!(sample((2 << 30) | (2 << 12), 7 << 8), Some(3754));
        // Not an AIN pad, the external reference and NC produce no sample.
        assert_eq!(sample(nrf54l_pin(0, 4), 0), None);
        assert_eq!(sample(nrf54l_pin(1, 4), 1 << 12), None);
        assert_eq!(sample(0, 0), None);
    }
}
