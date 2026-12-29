// SPDX-License-Identifier: MIT

//! One depth-first 1x1 block, U55 32x8 or U85 64x16.
//! Accept a single fixed-width MLW slice. Reject zero runs and unary
//! coding rather than interpreting compressed data as raw weights.

use super::{pool::requantize, BUS_ERROR, PARSE_ERROR};
use crate::Bus;

#[derive(Default, Debug)]
pub(super) struct Pointwise {
    pub regions: [u16; 2],
    pub streams: [u32; 4],
    pub block_depth_m1: u16,
    weights: Vec<i16>,
    params: Vec<(i64, u32, u16)>,
}

struct Bits<'a> {
    bus: &'a dyn Bus,
    address: u64,
    remaining: u32,
    data: u64,
    available: u32,
}
impl Bits<'_> {
    fn take(&mut self, n: u32) -> Result<u64, u32> {
        while self.available < n {
            if self.remaining == 0 {
                return Err(PARSE_ERROR);
            }
            let byte = self.bus.read_u8(self.address).map_err(|_| BUS_ERROR)?;
            self.address += 1;
            self.remaining -= 1;
            self.data |= u64::from(byte) << self.available;
            self.available += 8;
        }
        let v = self.data & ((1u64 << n) - 1);
        self.data >>= n;
        self.available -= n;
        Ok(v)
    }
}

impl Pointwise {
    pub fn load(
        &mut self,
        bus: &dyn Bus,
        bases: &[u64; 8],
        outputs: u16,
        u85: bool,
    ) -> Result<(), u32> {
        let count = if u85 { 1024 } else { 256 };
        if self.block_depth_m1 < outputs - 1 {
            return Err(PARSE_ERROR);
        }
        let stream = |i: usize| {
            let base = *bases.get(self.regions[i] as usize).ok_or(PARSE_ERROR)?;
            let address = base
                .checked_add(self.streams[2 * i] as u64)
                .ok_or(BUS_ERROR)?;
            let remaining = self.streams[2 * i + 1];
            if address > u32::MAX as u64 || address + u64::from(remaining) > 1 << 32 {
                return Err(BUS_ERROR);
            }
            Ok(Bits {
                bus,
                address,
                remaining,
                data: 0,
                available: 0,
            })
        };
        let mut w = stream(0)?;
        if w.take(3)? != 6
            || w.take(15)? != count - 1
            || w.take(3)? != 7
            || w.take(1)? != 0
            || w.take(1)? != 1
        {
            return Err(PARSE_ERROR);
        }
        let offset = w.take(5)?;
        let size = w.take(5)?;
        let bits = w.take(3)? as u32 + 2;
        let mut palette = Vec::new();
        if size != 0 {
            for _ in 0..=size {
                palette.push(w.take(bits)?);
            }
        }
        let width = if size == 0 { bits } else { size.ilog2() + 1 };
        self.weights.clear();
        for _ in 0..count {
            let idx = w.take(width)?;
            let raw = if let Some(&v) = palette.get(idx as usize) {
                v
            } else {
                idx - palette.len() as u64 + offset
            };
            if raw > 511 {
                return Err(PARSE_ERROR);
            }
            let magnitude = (raw >> 1) as i16;
            self.weights
                .push(if raw & 1 == 0 { magnitude } else { -magnitude });
        }
        if w.take(3)? != 7 {
            return Err(PARSE_ERROR);
        }
        let mut b = stream(1)?;
        self.params.clear();
        for _ in 0..outputs {
            let bias = if u85 {
                i64::from(b.take(32)? as i32)
            } else {
                ((b.take(40)? << 24) as i64) >> 24
            };
            let scale = b.take(32)? as u32;
            let shift = b.take(6)? as u16;
            if b.take(if u85 { 10 } else { 2 })? != 0
                || !(31..=62).contains(&shift)
                || scale > i32::MAX as u32
            {
                return Err(PARSE_ERROR);
            }
            self.params.push((bias, scale, shift));
        }
        Ok(())
    }

    pub fn dot(
        &self,
        output: u32,
        inputs: u32,
        input: impl Fn(u32) -> Result<i32, u32>,
    ) -> Result<i32, u32> {
        let (mut acc, scale, shift) = self.params[output as usize];
        for i in 0..inputs {
            // Each U85 group of eight outputs spans 64 input channels.
            let idx = (output / 8) * 512 + (i / 8) * 64 + (output % 8) * 8 + i % 8;
            acc += i64::from(input(i)?) * i64::from(self.weights[idx as usize]);
        }
        if inputs == 64 {
            return Ok(requantize(i64::from(acc as i32), scale, shift));
        }
        // Wrap the 40-bit accumulator before applying the output scale.
        Ok(requantize((acc << 24) >> 24, scale, shift))
    }
}
