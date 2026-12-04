// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! nRF51 single-sample ADC (Nordic nRF51 Reference Manual v3.0.1, ADC chapter).
//! Samples held pad voltages using the internal bandgap. Conversion completes
//! at the next peripheral tick. VDD and external reference selections,
//! conversion latency, loading and calibration are outside this model.

use crate::{Peripheral, PeripheralTickResult, SimResult};

const START: u64 = 0x000;
const STOP: u64 = 0x004;
const END: u64 = 0x100;
const INTENSET: u64 = 0x304;
const INTENCLR: u64 = 0x308;
const BUSY: u64 = 0x400;
const ENABLE: u64 = 0x500;
const CONFIG: u64 = 0x504;
const RESULT: u64 = 0x508;

// Nordic nrf51.svd v522, ADC.CONFIG.
const CONFIG_RESET: u32 = 0x18;
const CONFIG_MASK: u32 = (0x3ff << 8) | 0x7f;
const BANDGAP_MV: u32 = 1200;

#[derive(Debug)]
pub(super) struct Nrf51Adc {
    end: bool,
    interrupt_enabled: bool,
    enabled: bool,
    config: u32,
    pending_config: Option<u32>,
    result: u32,
    inputs_mv: [u16; 8],
}

impl Default for Nrf51Adc {
    fn default() -> Self {
        Self {
            end: false,
            interrupt_enabled: false,
            enabled: false,
            config: CONFIG_RESET,
            pending_config: None,
            result: 0,
            inputs_mv: [0; 8],
        }
    }
}

impl Nrf51Adc {
    fn convert(&self, config: u32) -> u32 {
        let psel = (config >> 8) & 0xff;
        if !psel.is_power_of_two() || (config >> 5) & 0x3 != 0 {
            return 0;
        }
        let (numerator, denominator) = match (config >> 2) & 0x7 {
            0 => (1, 1),
            1 => (2, 3),
            2 => (1, 3),
            _ => return 0,
        };
        let resolution = config & 0x3;
        if resolution == 3 {
            return 0;
        }
        let levels = 1 << (8 + resolution);
        let input_mv = u32::from(self.inputs_mv[psel.trailing_zeros() as usize]);
        (input_mv * numerator * levels / (denominator * BANDGAP_MV)).min(levels - 1)
    }
}

impl Peripheral for Nrf51Adc {
    fn set_adc_channel_input(&mut self, channel: u8, millivolts: u16) -> bool {
        let Some(input) = self.inputs_mv.get_mut(usize::from(channel)) else {
            return false;
        };
        *input = millivolts;
        true
    }

    fn clear_adc_channel_input(&mut self, channel: u8) -> bool {
        self.set_adc_channel_input(channel, 0)
    }

    fn adc_channel_count(&self) -> Option<u8> {
        Some(self.inputs_mv.len() as u8)
    }

    fn irq_line_level(&self) -> Option<bool> {
        Some(self.end && self.interrupt_enabled)
    }

    fn on_system_reset(&mut self) {
        *self = Self {
            inputs_mv: self.inputs_mv,
            ..Self::default()
        };
    }

    fn read(&self, _offset: u64) -> SimResult<u8> {
        Ok(0)
    }

    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(match offset {
            END => u32::from(self.end),
            INTENSET | INTENCLR => u32::from(self.interrupt_enabled),
            BUSY => u32::from(self.pending_config.is_some()),
            ENABLE => u32::from(self.enabled),
            CONFIG => self.config,
            RESULT => self.result,
            _ => 0,
        })
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let bit = value & 1 != 0;
        match offset {
            START if bit && self.enabled && self.pending_config.is_none() => {
                self.pending_config = Some(self.config);
            }
            STOP if bit => self.pending_config = None,
            END => self.end = bit,
            INTENSET if bit => self.interrupt_enabled = true,
            INTENCLR if bit => self.interrupt_enabled = false,
            ENABLE => {
                self.enabled = bit;
                if !bit {
                    self.pending_config = None;
                }
            }
            CONFIG => self.config = value & CONFIG_MASK,
            _ => {}
        }
        Ok(())
    }

    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn tick(&mut self) -> PeripheralTickResult {
        let Some(config) = self.pending_config.take() else {
            return PeripheralTickResult::default();
        };
        self.result = self.convert(config);
        self.end = true;
        PeripheralTickResult {
            irq: self.interrupt_enabled,
            fired_events: vec![END as u32],
            ..PeripheralTickResult::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nrf51_adc_starts_stops_and_reports_the_configured_resolution() {
        let mut adc = Nrf51Adc::default();
        assert_eq!(adc.read_u32(CONFIG).unwrap(), CONFIG_RESET);
        assert!(adc.set_adc_channel_input(7, 1800));
        assert!(!adc.set_adc_channel_input(8, 1800));

        adc.write_u32(START, 1).unwrap();
        assert_eq!(adc.read_u32(BUSY).unwrap(), 0, "ADC starts disabled");
        adc.write_u32(ENABLE, 1).unwrap();
        adc.write_u32(INTENSET, 1).unwrap();
        adc.write_u32(0x300, 0).unwrap(); // ADC only exposes INTENSET and INTENCLR.
        assert_eq!(adc.read_u32(INTENSET).unwrap(), 1);
        adc.write_u32(CONFIG, 0x8000 | (2 << 2) | 2).unwrap();
        adc.write_u32(START, 1).unwrap();
        assert_eq!(adc.read_u32(BUSY).unwrap(), 1);
        adc.write_u32(STOP, 1).unwrap();
        assert!(adc.tick().fired_events.is_empty());
        assert_eq!(adc.read_u32(BUSY).unwrap(), 0);

        for (fields, code) in [(0, 255), ((1 << 2) | 1, 511), ((2 << 2) | 2, 512)] {
            adc.write_u32(CONFIG, 0x8000 | fields).unwrap();
            adc.write_u32(START, 1).unwrap();
            assert!(adc.tick().irq);
            assert_eq!(adc.irq_line_level(), Some(true));
            assert_eq!(adc.read_u32(RESULT).unwrap(), code);
            adc.write_u32(END, 0).unwrap();
            assert_eq!(adc.irq_line_level(), Some(false));
        }
        adc.write_u32(INTENCLR, 1).unwrap();
        adc.write_u32(START, 1).unwrap();
        assert!(!adc.tick().irq);
        assert_eq!(adc.irq_line_level(), Some(false));
    }
}
