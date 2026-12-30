// SPDX-License-Identifier: MIT
//! STM32N657 FSBL control registers. Layout from ST CMSIS Device N6
//! (81fe2fe8). Latch configuration only. No power or clock propagation.
pub mod stream;
use crate::{Peripheral, SimResult};

#[derive(Debug)]
pub enum Control {
    Rcc([u8; 128]),
    Pwr([u8; 12]),
    Syscfg([u8; 104]),
}

impl Peripheral for Control {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(match self {
            Self::Rcc(r) if (0x200..0x280).contains(&offset) => r[offset as usize - 0x200],
            Self::Pwr(r) if (0x34..0x40).contains(&offset) => r[offset as usize - 0x34],
            Self::Syscfg(r) if offset < 104 => r[offset as usize],
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        match self {
            Self::Rcc(r) => {
                let reg = offset & 0x7ff;
                if (0x210..0x280).contains(&reg) && reg & !3 != 0x230 {
                    let byte = &mut r[reg as usize - 0x200];
                    match offset >> 11 {
                        0 => *byte = value,
                        1 => *byte |= value,
                        2 => *byte &= !value,
                        _ => {}
                    }
                }
            }
            Self::Pwr(r) if (0x34..0x40).contains(&offset) => r[offset as usize - 0x34] = value,
            Self::Syscfg(r) if matches!(offset & !3, 0x10 | 0x44 | 0x4c | 0x54 | 0x5c | 0x64) => {
                r[offset as usize] = value
            }
            _ => {}
        }
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

// Eight startup descriptor pairs. This only records the configuration.
// The CPU does not enforce security attribution or change security state.
#[derive(Debug, Default)]
pub struct SauRegisters {
    control: u8,
    selected: u8,
    regions: [[u8; 8]; 8],
}

impl Peripheral for SauRegisters {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(match offset {
            0 => self.control,
            4 => self.regions.len() as u8,
            8 => self.selected,
            12..=19 => self.regions[self.selected as usize][offset as usize - 12],
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        match offset {
            0 => self.control = value & 3,
            8 => self.selected = value & 7,
            12..=19 => {
                let mask = match offset {
                    12 => 0xe0,
                    16 => 0xe3,
                    _ => 0xff,
                };
                self.regions[self.selected as usize][offset as usize - 12] = value & mask;
            }
            _ => {}
        }
        Ok(())
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
