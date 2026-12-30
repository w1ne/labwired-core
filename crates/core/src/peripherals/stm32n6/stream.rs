// SPDX-License-Identifier: MIT
//! STM32N657 Neural-ART direct streaming subset, polled single-frame operation.
//! Register facts from STM32N6xx ATON.h (ST image classification 42033642).
//! Two raw streams and scalar ARITH0. No epoch controller or timing model.
use crate::{Bus, Peripheral, SimResult, SimulationError::MemoryViolation};

const ENABLE: u32 = 1;
const TO_BUS: u32 = 1 << 3;
const RAW8: u32 = (8 << 16) | (1 << 8) | (1 << 2);
const RELU: u32 = 1 << 25;
const SAT: u32 = 1 << 6;
const OUT_BYTE: u32 = 1 << 26;

#[derive(Default, Debug)]
struct Stream {
    ctrl: u32,
    address: u32,
    count: u32,
    limit_en: u32,
    limit: u32,
    route: u32,
}

impl Stream {
    fn valid(&self, direction: u32) -> bool {
        self.ctrl == RAW8 | direction | ENABLE
            && self.limit_en == 6 && self.limit == 1 && self.count != 0
            // Restrict DMA to the board's AXISRAM data window. No MMIO recursion.
            && self.address >= 0x341c_0000
            && self.address.checked_add(self.count).is_some_and(|end| end <= 0x3420_0000)
    }
}

#[derive(Default, Debug)]
pub struct Npu {
    clocks: [u32; 5],
    busif: [u32; 2],
    interrupt: u32,
    events: u32,
    switch: u32,
    x_route: u32,
    streams: [Stream; 2],
    arithmetic: u32,
    coefficients: u32,
    input_format: u32,
}

impl Npu {
    fn register(&mut self, offset: u64) -> SimResult<&mut u32> {
        Ok(match offset {
            0 | 8 | 12 | 16 => &mut self.clocks[offset as usize / 4],
            0x1000 => &mut self.interrupt,
            0x2000 | 0x3000 => &mut self.busif[(offset as usize >> 12) - 2],
            0x4000 => &mut self.switch,
            0x4008 | 0x400c => &mut self.streams[(offset as usize - 0x4008) / 4].route,
            0x4078 => &mut self.x_route, // destination plug 28
            0x5000..=0x6fff => {
                let s = &mut self.streams[(offset as usize >> 12) - 5];
                match offset & 0xfff {
                    0 => &mut s.ctrl,
                    8 => &mut s.address,
                    12 => &mut s.count,
                    0x30 => &mut s.limit_en,
                    0x34 => &mut s.limit,
                    _ => return Err(MemoryViolation(offset)),
                }
            }
            0x17000 => &mut self.arithmetic,
            0x1701c => &mut self.coefficients,
            0x17034 => &mut self.input_format,
            _ => return Err(MemoryViolation(offset)),
        })
    }

    fn transfer(&self, bus: &mut dyn Bus) -> Option<()> {
        // The switch's first context selects an input link in bits 7:1.
        let src = match self.x_route {
            1 => 0,
            3 => 1,
            _ => return None,
        };
        let (x, y) = (&self.streams[src], &self.streams[1 - src]);
        if !x.valid(0)
            || !y.valid(TO_BUS)
            || y.route != (18 << 1) | ENABLE
            || x.count != y.count
            || self.input_format != 0x1001
            || self.arithmetic & !RELU != OUT_BYTE | SAT | ENABLE
            || self.switch != ENABLE
            || self.busif != [ENABLE; 2]
            || self.clocks[0] != ENABLE
            || self.clocks[2..].contains(&0)
            || self.interrupt != ENABLE
        {
            return None;
        }
        let a = self.coefficients as i16 as i32;
        let c = (self.coefficients >> 16) as i16 as i32;
        let min = if self.arithmetic & RELU != 0 { 0 } else { -128 };
        for i in 0..x.count {
            let input = bus.read_u8(u64::from(x.address + i)).ok()? as i8;
            let value = (a * i32::from(input) + c).clamp(min, 127);
            bus.write_u8(u64::from(y.address + i), value as u8).ok()?;
        }
        Some(())
    }
}

impl Peripheral for Npu {
    fn read(&self, offset: u64) -> SimResult<u8> {
        match offset {
            0x1008..=0x100b => Ok(self.events.to_le_bytes()[(offset & 3) as usize]),
            _ => Err(MemoryViolation(offset)),
        }
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let shift = (offset & 3) * 8;
        if offset & !3 == 0x1010 {
            self.events &= !(u32::from(value) << shift);
        } else {
            let reg = self.register(offset & !3)?;
            *reg = (*reg & !(0xff << shift)) | (u32::from(value) << shift);
        }
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn needs_bus_tick(&self) -> bool {
        self.streams.iter().all(|s| s.ctrl & ENABLE != 0)
    }
    fn tick_with_bus(&mut self, bus: &mut dyn Bus) {
        if self.transfer(bus).is_some() {
            self.events |= 3;
            for stream in &mut self.streams {
                stream.ctrl &= !ENABLE;
            }
        }
    }
}
