// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266EX external TOUT (A0) sampling. The datasheet §4.9 specifies
//! one 10-bit input at 0..1 V. The input here is the chip pad voltage,
//! after any board divider. VDD33 measurement and RF calibration are absent.
//!
//! Espressif does not publish this register map. The observed start bit,
//! sample count and inverted sample format follow pvvx/esp8266web 0de8a99,
//! include/hw/esp8266.h and info/libs/phy/sar_read_fast.c. Each start
//! captures one to eight samples immediately, all at the held pad level.

use crate::{Peripheral, SimResult};

const CFG: usize = 0x50;
const DATA: usize = 0x80;
const START: u8 = 1 << 1;

#[derive(Debug)]
pub(crate) struct Esp8266SarAdc {
    regs: [u8; 256],
    tout_mv: u16,
}

impl Esp8266SarAdc {
    pub(crate) fn new() -> Self {
        Self {
            regs: [0; 256],
            tout_mv: 0,
        }
    }

    fn sample(&self) -> u32 {
        let code = u32::from(self.tout_mv.min(1000)) * 1023 / 1000;
        // The fast read path inverts 11 bits, corrects the low byte by
        // (b - 21) * 279 / 256, then rounds half up to ten bits. Choose
        // the smallest low byte in the corrected code's rounding interval.
        let doubled = code * 2;
        let lower = (doubled & 0xff).saturating_sub(1);
        let low = 21 + (lower * 256).div_ceil(279);
        !((doubled & 0x700) | low) & 0x7ff
    }
}

impl Peripheral for Esp8266SarAdc {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn adc_channel_count(&self) -> Option<u8> {
        Some(1)
    }

    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        if channel != 0 {
            return false;
        }
        self.tout_mv = millivolts;
        true
    }

    fn clear_adc_channel_input(&mut self, channel: u8) -> bool {
        self.set_adc_channel_input(channel, 0)
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.regs.get(offset as usize).copied()
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.peek(offset).unwrap_or_default())
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let index = offset as usize;
        if index >= self.regs.len() || (DATA..DATA + 32).contains(&index) {
            return Ok(());
        }
        if index == CFG && value & START != 0 {
            let count = usize::from((value >> 2) & 7) + 1;
            let sample = self.sample().to_le_bytes();
            for word in self.regs[DATA..DATA + 4 * count].chunks_exact_mut(4) {
                word.copy_from_slice(&sample);
            }
            self.regs[index] = value & !START;
        } else if index == CFG + 3 {
            self.regs[index] = value & !7; // R_STATE[26:24] reads idle.
        } else {
            self.regs[index] = value;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tout_is_drivable_and_release_returns_to_zero() {
        let mut adc = Esp8266SarAdc::new();
        assert_eq!(adc.adc_channel_count(), Some(1));
        assert!(adc.set_adc_channel_input(0, 500));
        assert!(!adc.set_adc_channel_input(1, 800));
        assert!(!adc.clear_adc_channel_input(1));
        let half = adc.sample();
        assert!(adc.clear_adc_channel_input(0));
        assert_ne!(adc.sample(), half);
        assert_eq!(adc.sample(), Esp8266SarAdc::new().sample());
    }
}
