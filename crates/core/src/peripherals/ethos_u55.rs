// SPDX-License-Identifier: MIT

//! Functional Ethos-U55 and U85 queue control and external DMA. Register layout
//! and command encoding per Arm U55 TRM ch. 4. Behavior cross-checked
//! against Renode ARM_EthosU55 (renode-infrastructure c822309f, MIT).
//! One command or DMA word per bus tick, no performance model. Only
//! 32-bit bus addresses and aligned external transfers are supported.
//! U85 supports external linear DMA, identity-scale 8-bit max pooling and min/max,
//! and a single 64x16 signed pointwise block with per-channel scaling.
//! U55: Depth-first 1x1 convolution (one block), untiled max pooling, min/max and scaled 8-bit MUL/ADD/SUB are supported. Other commands and internal
//! SRAM accesses report a parse error.

mod pointwise;
mod pool;

use crate::{Bus, Peripheral, SimResult};

const RUN: u32 = 1;
const IRQ: u32 = 2;
const BUS_ERROR: u32 = 4;
const PARSE_ERROR: u32 = 16;
const END: u32 = 32;

#[derive(Default, Debug)]
pub struct EthosU<const U85: bool> {
    resume: bool,
    pool: pool::Pool,
    status: u32,
    queue: u64,
    size: u32,
    cursor: u32,
    bases: [u64; 8],
    regions: [u16; 2],
    offsets: [u32; 2],
    length: u32,
    transfer: Option<(u32, u32, u32)>,
}

pub type EthosU55 = EthosU<false>;
pub type EthosU85 = EthosU<true>;

impl<const U85: bool> EthosU<U85> {
    fn reg(&self, off: u64) -> u32 {
        match off {
            0 if U85 => 0x2000_7001,
            0 => 0x1010_4201,
            4 => self.status,
            0x10 => self.queue as u32,
            0x14 => (self.queue >> 32) as u32,
            0x18 => self.cursor,
            0x20 => self.size,
            0x28 if U85 => 0x2000_0118, // U85-256, command stream v1
            0x28 => 0x3008,             // 48 KiB, 256 MAC configuration
            0x80..=0xbc => (self.bases[((off - 0x80) / 8) as usize] >> ((off & 4) * 8)) as u32,
            _ => 0,
        }
    }

    fn fetch(&mut self, bus: &dyn Bus) -> Result<u32, u32> {
        if self.cursor >= self.size || self.size & 3 != 0 || self.queue & 3 != 0 {
            return Err(PARSE_ERROR);
        }
        let addr = u32::try_from(self.queue)
            .ok()
            .and_then(|base| base.checked_add(self.cursor))
            .ok_or(BUS_ERROR)?;
        let word = bus.read_u32(addr.into()).map_err(|_| BUS_ERROR)?;
        self.cursor += 4;
        Ok(word)
    }

    fn address(&self, i: usize) -> Result<u32, u32> {
        let base = *self
            .bases
            .get(self.regions[i] as usize)
            .ok_or(PARSE_ERROR)?;
        let addr = u32::try_from(base)
            .ok()
            .and_then(|b| b.checked_add(self.offsets[i]))
            .ok_or(BUS_ERROR)?;
        addr.checked_add(self.length - 1).ok_or(BUS_ERROR)?;
        if addr & 3 != 0 {
            return Err(PARSE_ERROR);
        }
        Ok(addr)
    }

    fn advance(&mut self, bus: &mut dyn Bus) -> Result<(), u32> {
        if self.pool.busy() {
            return self.pool.sample(bus);
        }
        if let Some((src, dst, left)) = self.transfer.take() {
            let word = bus.read_u32(src.into()).map_err(|_| BUS_ERROR)?;
            bus.write_u32(dst.into(), word).map_err(|_| BUS_ERROR)?;
            if left > 4 {
                self.transfer = Some((src + 4, dst + 4, left - 4));
            }
            return Ok(());
        }
        let cmd = self.fetch(bus)?;
        let arg = (cmd >> 16) as u16;
        match cmd as u16 {
            op @ (0 | 1) => {
                self.status |= IRQ | (cmd & 0xffff_0000);
                if op == 0 {
                    self.status &= !RUN;
                    self.resume = U85 && self.cursor < self.size;
                    if !self.resume {
                        self.status |= END;
                    }
                }
            }
            0x12e if U85 && arg == 0 => {} // dense weights
            0x124 if U85 => self.pool.acc_format = arg,
            0x4024 if U85 && (31..=62).contains(&arg) => {
                self.pool.scale = self.fetch(bus)?;
                self.pool.shift = arg;
            }
            0x006 if U85 && (!matches!(arg, 3 | 4) || self.pool.operands != [1, 1]) => {
                return Err(PARSE_ERROR)
            }
            0x108 if U85 && arg == 0 => {} // no IFM broadcast
            0x4024 if U85 => {
                // With a unit multiplier and no shift both rounding modes are exact.
                if !matches!(arg, 0 | 0x2000) || self.fetch(bus)? != 1 {
                    return Err(PARSE_ERROR);
                }
                self.pool.scale = 1;
                self.pool.shift = 0;
            }
            0x002 if arg == 0 => {
                self.pool.start(&self.bases, pool::Op::Conv, U85)?;
                self.pool.load_weights(bus, &self.bases, U85)?;
            }
            0x117 => self.pool.conv.block_depth_m1 = arg,
            0x128 | 0x129 => self.pool.conv.regions[(cmd & 1) as usize] = arg,
            0x4020..=0x4023 if arg == 0 => {
                self.pool.conv.streams[(cmd & 3) as usize] = self.fetch(bus)?
            }
            0x005 if arg == 0 => {
                if U85 && (self.pool.scale != 1 || self.pool.shift != 0) {
                    return Err(PARSE_ERROR);
                }
                self.pool.start(&self.bases, pool::Op::Pool, U85)?;
            }
            0x006 if arg == 0 => self.pool.start(&self.bases, pool::Op::Mul, false)?,
            0x006 if arg == 1 => self.pool.start(&self.bases, pool::Op::Add, false)?,
            0x006 if arg == 2 => self.pool.start(&self.bases, pool::Op::Sub, false)?,
            0x006 if arg == 3 => self.pool.start(&self.bases, pool::Op::Min, U85)?,
            0x006 if arg == 4 => self.pool.start(&self.bases, pool::Op::Max, U85)?,
            0x180 | 0x185 | 0x189..=0x18c | 0x18f => self.pool.second[(cmd & 15) as usize] = arg,
            0x18d => {} // IFM2 internal buffer allocation
            0x4080..=0x4086 if arg == 0 => {
                self.pool.layout[24 + (cmd & 7) as usize] = self.fetch(bus)?
            }
            0x4024 if arg <= 63 => {
                self.pool.scale = self.fetch(bus)?;
                self.pool.shift = arg;
            }
            0x4025 | 0x4026 if arg == 0 => {
                self.pool.operands[(cmd as u16 - 0x4025) as usize] = self.fetch(bus)?
            }

            0x100..=0x105
            | 0x107
            | 0x109..=0x10c
            | 0x10f
            | 0x111..=0x114
            | 0x118
            | 0x11a..=0x11c
            | 0x11f => self.pool.fields[(cmd & 31) as usize] = arg,
            0x120..=0x122 | 0x125..=0x127 => self.pool.kernel[(cmd & 7) as usize] = arg,
            // Block and internal buffer scheduling do not affect the untiled result.
            0x10d | 0x115..=0x116 | 0x124 | 0x12d | 0x12f => {}
            0x4000..=0x4006 | 0x4010..=0x4016 if arg == 0 => {
                self.pool.layout[(cmd & 31) as usize] = self.fetch(bus)?
            }
            0x130..=0x131 => self.regions[(cmd & 1) as usize] = arg,
            0x4030..=0x4031 if arg == 0 => self.offsets[(cmd & 1) as usize] = self.fetch(bus)?,
            0x4032 if arg == 0 => self.length = self.fetch(bus)?,
            0x10 if arg == 0 && self.length != 0 && self.length & 3 == 0 => {
                self.transfer = Some((self.address(0)?, self.address(1)?, self.length));
            }
            0x11 => {} // In-order execution already drained the transfer.
            _ => return Err(PARSE_ERROR),
        }
        Ok(())
    }
}

impl<const U85: bool> Peripheral for EthosU<U85> {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.reg(offset & !3).to_le_bytes()[(offset & 3) as usize])
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let mut bytes = self.reg(offset & !3).to_le_bytes();
        bytes[(offset & 3) as usize] = value;
        self.write_u32(offset & !3, u32::from_le_bytes(bytes))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset {
            8 => {
                self.status &= !(value & (0xffff_0000 | IRQ));
                if value & RUN != 0 && self.status & RUN == 0 {
                    self.status = (self.status & (0xffff_0000 | IRQ)) | RUN;
                    if !self.resume {
                        self.cursor = 0;
                    }
                    self.resume = false;
                }
            }
            12 => *self = Self::default(),
            _ if self.status & RUN != 0 => {}
            0x20 => {
                self.resume = false;
                self.size = value;
            }
            0x10 | 0x14 | 0x80..=0xbc => {
                let reg = if offset < 0x80 {
                    self.resume = false;
                    &mut self.queue
                } else {
                    &mut self.bases[((offset - 0x80) / 8) as usize]
                };
                let shift = (offset & 4) * 8;
                *reg = (*reg & !(0xffff_ffffu64 << shift)) | ((value as u64) << shift);
            }
            _ => {}
        }
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn needs_bus_tick(&self) -> bool {
        self.status & RUN != 0
    }
    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        if let Err(fault) = self.advance(bus) {
            self.status = (self.status & !RUN) | fault;
            if U85 && fault == PARSE_ERROR {
                self.status |= IRQ;
            }
        }
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.status & IRQ != 0)
    }
}
