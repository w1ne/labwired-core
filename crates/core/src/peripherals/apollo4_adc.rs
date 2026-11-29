// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Apollo4 Plus general-purpose SAR ADC, external single-ended input path.
//!
//! Register offsets and fields follow Ambiq's Apollo4 Plus `apollo4p.h` and
//! `am_hal_adc.c`. ADCSE0..7 map to GPIO pads 19..12 respectively (Apollo4
//! Family Programmer's Guide, Table 48). The model supports software-triggered
//! scans of enabled slots, the 12/10/8-bit result formats, the 1.19 V reference,
//! and the 16-entry FIFO. A scan completes on the software-trigger write; ADC
//! acquisition latency, calibration physics, averaging noise, interrupts,
//! DMA, and internal temperature/battery/test-mux sources are not modelled.
//! Scans require the HAL startup delay fields ISODLY and RESETDLY set to 0x3FF,
//! plus CFG.CLKSEL=HFRC_24MHZ and each enabled slot's TRKCYC >= 32 (37 total
//! cycles), avoiding data from settings invalidated by silicon errata.

use crate::{Peripheral, SimResult};
use std::collections::VecDeque;
use std::sync::Mutex;

const ADC_REGISTER_BYTES: u64 = 0x294;
const ADC_REGISTER_WORDS: usize = (ADC_REGISTER_BYTES / 4) as usize;

const OFF_CFG: u64 = 0x00;
const OFF_STAT: u64 = 0x04;
const OFF_SWT: u64 = 0x08;
const OFF_SLOT0CFG: u64 = 0x0C;
const OFF_FIFO: u64 = 0x38;
const OFF_FIFOPR: u64 = 0x3C;
const OFF_CALCTRL: u64 = 0x118;

const CFG_ADCEN: u32 = 1 << 0;
const CFG_DFIFORDEN: u32 = 1 << 12;
const CFG_TRIGSEL_SHIFT: u32 = 16;
const CFG_TRIGSEL_MASK: u32 = 0b111 << CFG_TRIGSEL_SHIFT;
const CFG_TRIGSEL_SOFTWARE: u32 = 0b111 << CFG_TRIGSEL_SHIFT;
const CFG_CLKSEL_SHIFT: u32 = 24;
const CFG_CLKSEL_MASK: u32 = 0b11 << CFG_CLKSEL_SHIFT;
const CFG_CLKSEL_HFRC_24MHZ: u32 = 0b10 << CFG_CLKSEL_SHIFT;
const CALCTRL_ISODLY_MASK: u32 = 0x3FF << 10;
const CALCTRL_RESETDLY_MASK: u32 = 0x3FF;
const CALCTRL_REQUIRED: u32 = CALCTRL_ISODLY_MASK | CALCTRL_RESETDLY_MASK;

const SLOT_ENABLE: u32 = 1 << 0;
const SLOT_CHANNEL_SHIFT: u32 = 8;
const SLOT_CHANNEL_MASK: u32 = 0xF << SLOT_CHANNEL_SHIFT;
const SLOT_PRECISION_SHIFT: u32 = 16;
const SLOT_PRECISION_MASK: u32 = 0b11 << SLOT_PRECISION_SHIFT;
const SLOT_TRACKING_SHIFT: u32 = 18;
const SLOT_TRACKING_MASK: u32 = 0x3F << SLOT_TRACKING_SHIFT;

const SW_TRIGGER_KEY: u32 = 0x37;
const EXTERNAL_CHANNELS: usize = 8;
const SLOT_COUNT: usize = 8;
const FIFO_CAPACITY: usize = 16;
const REFERENCE_MV: u32 = 1190;
const FIFO_FRACTION_BITS: u32 = 6;

#[derive(Debug, Clone, Copy)]
struct Sample {
    slot: u8,
    data: u32,
}

/// Apollo4 Plus ADC register model.
#[derive(Debug)]
pub struct Apollo4Adc {
    cfg: u32,
    slots: [u32; SLOT_COUNT],
    inputs_mv: [u16; EXTERNAL_CHANNELS],
    fifo: Mutex<VecDeque<Sample>>,
    byte_read_cache: Mutex<u32>,
    other_registers: [u32; ADC_REGISTER_WORDS],
}

impl Default for Apollo4Adc {
    fn default() -> Self {
        Self::new()
    }
}

impl Apollo4Adc {
    pub fn new() -> Self {
        Self {
            cfg: 0,
            slots: [0; SLOT_COUNT],
            inputs_mv: [0; EXTERNAL_CHANNELS],
            fifo: Mutex::new(VecDeque::with_capacity(FIFO_CAPACITY)),
            byte_read_cache: Mutex::new(0),
            other_registers: [0; ADC_REGISTER_WORDS],
        }
    }

    fn slot_valid_for_scan(&self, slot: u32) -> bool {
        slot & SLOT_ENABLE != 0 && ((slot & SLOT_TRACKING_MASK) >> SLOT_TRACKING_SHIFT) >= 32
    }

    fn packed_sample(&self, slot_index: usize, slot: u32) -> Option<u32> {
        let channel = ((slot & SLOT_CHANNEL_MASK) >> SLOT_CHANNEL_SHIFT) as usize;
        let millivolts = u32::from(*self.inputs_mv.get(channel)?).min(REFERENCE_MV);
        let precision = (slot & SLOT_PRECISION_MASK) >> SLOT_PRECISION_SHIFT;
        let quantization_levels = match precision {
            0 | 1 => 1 << 12,
            2 => 1 << 10,
            3 => 1 << 8,
            _ => unreachable!("two-bit precision field"),
        };

        // FIFO entries use 12.6, 10.6, or 8.6 fixed-point formats. The
        // integer code is floor(Vin / 1.19 V * 2^N), capped at full scale.
        let raw = (millivolts * quantization_levels / REFERENCE_MV).min(quantization_levels - 1);
        Some((raw << FIFO_FRACTION_BITS) | ((slot_index as u32) << 28))
    }

    fn software_trigger(&mut self) {
        if self.cfg & CFG_ADCEN == 0
            || self.cfg & CFG_TRIGSEL_MASK != CFG_TRIGSEL_SOFTWARE
            || self.cfg & CFG_CLKSEL_MASK != CFG_CLKSEL_HFRC_24MHZ
            || self.word(OFF_CALCTRL) & CALCTRL_REQUIRED != CALCTRL_REQUIRED
        {
            return;
        }

        let samples: Vec<Sample> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| self.slot_valid_for_scan(**slot))
            .filter_map(|(index, slot)| {
                self.packed_sample(index, *slot).map(|word| Sample {
                    slot: index as u8,
                    data: word & 0x000F_FFFF,
                })
            })
            .collect();
        let mut fifo = self.fifo.lock().expect("Apollo4 ADC FIFO mutex poisoned");
        for sample in samples {
            if fifo.len() == FIFO_CAPACITY {
                break;
            }
            fifo.push_back(sample);
        }
    }

    fn fifo_word(&self, pop: bool) -> u32 {
        let mut fifo = self.fifo.lock().expect("Apollo4 ADC FIFO mutex poisoned");
        let first = fifo.front().copied();
        let count = fifo.len().min(u8::MAX as usize) as u32;
        let word = first.map_or(0, |sample| {
            (sample.data & 0x000F_FFFF) | (count << 20) | ((u32::from(sample.slot) & 0x7) << 28)
        });
        if pop {
            fifo.pop_front();
        }
        word
    }

    fn word(&self, offset: u64) -> u32 {
        match offset {
            OFF_CFG => self.cfg,
            // PWDSTAT=0 means powered on. In low-power-between-scans mode the
            // converter is parked after the instantaneous scan boundary.
            OFF_STAT => u32::from(self.cfg & (1 << 3) != 0),
            OFF_SWT => 0,
            OFF_FIFO | OFF_FIFOPR => self.fifo_word(false),
            OFF_SLOT0CFG..=0x28 if offset % 4 == 0 => {
                self.slots[((offset - OFF_SLOT0CFG) / 4) as usize]
            }
            _ if offset < ADC_REGISTER_BYTES && offset % 4 == 0 => {
                self.other_registers[(offset / 4) as usize]
            }
            _ => 0,
        }
    }

    fn write_word(&mut self, offset: u64, value: u32) {
        match offset {
            OFF_CFG => self.cfg = value,
            OFF_SWT if value & 0xFF == SW_TRIGGER_KEY => self.software_trigger(),
            OFF_SWT => {}
            OFF_FIFO => {
                self.fifo
                    .lock()
                    .expect("Apollo4 ADC FIFO mutex poisoned")
                    .pop_front();
            }
            OFF_FIFOPR => {}
            OFF_SLOT0CFG..=0x28 if offset % 4 == 0 => {
                self.slots[((offset - OFF_SLOT0CFG) / 4) as usize] = value;
            }
            _ if offset < ADC_REGISTER_BYTES && offset % 4 == 0 => {
                self.other_registers[(offset / 4) as usize] = value;
            }
            _ => {}
        }
    }

    fn read_fifo_pop_word(&self) -> u32 {
        self.fifo_word(self.cfg & CFG_DFIFORDEN != 0)
    }
}

impl Peripheral for Apollo4Adc {
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let register = offset & !3;
        let lane = (offset & 3) as u32;
        let word = if register == OFF_FIFOPR && self.cfg & CFG_DFIFORDEN != 0 {
            if lane == 0 {
                let value = self.read_fifo_pop_word();
                *self
                    .byte_read_cache
                    .lock()
                    .expect("Apollo4 ADC byte cache mutex poisoned") = value;
                value
            } else {
                *self
                    .byte_read_cache
                    .lock()
                    .expect("Apollo4 ADC byte cache mutex poisoned")
            }
        } else {
            self.word(register)
        };
        Ok(((word >> (lane * 8)) & 0xFF) as u8)
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if offset == OFF_FIFOPR {
            Ok(self.read_fifo_pop_word())
        } else {
            Ok(self.word(offset))
        }
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        let word = self.word(offset & !3);
        Some(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let register = offset & !3;
        let lane = ((offset & 3) * 8) as u32;
        let merged = (self.word(register) & !(0xFF << lane)) | (u32::from(value) << lane);
        self.write_word(register, merged);
        Ok(())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_word(offset, value);
        Ok(())
    }

    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        match self.inputs_mv.get_mut(channel as usize) {
            Some(input) => {
                *input = millivolts;
                true
            }
            None => false,
        }
    }

    fn adc_channel_count(&self) -> Option<u8> {
        Some(EXTERNAL_CHANNELS as u8)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_CFG: u32 = CFG_ADCEN | CFG_DFIFORDEN | CFG_TRIGSEL_SOFTWARE | CFG_CLKSEL_HFRC_24MHZ;
    const TRACKED_SLOT0: u32 = SLOT_ENABLE | (32 << SLOT_TRACKING_SHIFT);

    fn trigger(adc: &mut Apollo4Adc) -> u32 {
        adc.write_u32(OFF_SWT, SW_TRIGGER_KEY).unwrap();
        adc.read_u32(OFF_FIFOPR).unwrap()
    }

    #[test]
    fn software_scan_quantizes_the_routed_input_and_fifo_pop_is_destructive() {
        let mut adc = Apollo4Adc::new();
        assert!(adc.set_adc_channel_input(0, 595));
        adc.write_u32(OFF_CFG, VALID_CFG).unwrap();
        adc.write_u32(OFF_CALCTRL, CALCTRL_REQUIRED).unwrap();
        adc.write_u32(OFF_SLOT0CFG, TRACKED_SLOT0).unwrap();

        let sample = trigger(&mut adc);
        assert_eq!(sample & 0x000F_FFFF, 2048 << FIFO_FRACTION_BITS);
        assert_eq!((sample >> 20) & 0xFF, 1);
        assert_eq!((adc.read_u32(OFF_FIFO).unwrap() >> 20) & 0xFF, 0);
    }

    #[test]
    fn invalid_clock_and_tracking_time_do_not_produce_samples() {
        let mut adc = Apollo4Adc::new();
        assert!(adc.set_adc_channel_input(0, 595));
        adc.write_u32(OFF_CFG, VALID_CFG).unwrap();
        adc.write_u32(OFF_SLOT0CFG, TRACKED_SLOT0).unwrap();
        adc.write_u32(OFF_SWT, SW_TRIGGER_KEY).unwrap();
        assert_eq!(
            adc.read_u32(OFF_FIFO).unwrap(),
            0,
            "startup delays are required"
        );

        adc.write_u32(OFF_CALCTRL, CALCTRL_REQUIRED).unwrap();
        adc.write_u32(OFF_CFG, VALID_CFG & !CFG_CLKSEL_MASK)
            .unwrap();
        adc.write_u32(OFF_SWT, SW_TRIGGER_KEY).unwrap();
        assert_eq!(adc.read_u32(OFF_FIFO).unwrap(), 0);

        adc.write_u32(OFF_CFG, VALID_CFG).unwrap();
        adc.write_u32(OFF_CALCTRL, CALCTRL_REQUIRED).unwrap();
        adc.write_u32(OFF_SLOT0CFG, SLOT_ENABLE | (31 << SLOT_TRACKING_SHIFT))
            .unwrap();
        adc.write_u32(OFF_SWT, SW_TRIGGER_KEY).unwrap();
        assert_eq!(adc.read_u32(OFF_FIFO).unwrap(), 0);
    }

    #[test]
    fn external_mux_has_eight_inputs_and_saturates_at_the_reference() {
        let mut adc = Apollo4Adc::new();
        assert_eq!(adc.adc_channel_count(), Some(8));
        assert!(!adc.set_adc_channel_input(8, 500));
        assert!(adc.set_adc_channel_input(7, 1250));
        adc.write_u32(OFF_CFG, VALID_CFG).unwrap();
        adc.write_u32(OFF_CALCTRL, CALCTRL_REQUIRED).unwrap();
        adc.write_u32(OFF_SLOT0CFG, TRACKED_SLOT0 | (7 << SLOT_CHANNEL_SHIFT))
            .unwrap();
        let sample = trigger(&mut adc);
        assert_eq!(sample & 0x000F_FFFF, 4095 << FIFO_FRACTION_BITS);
    }
}
