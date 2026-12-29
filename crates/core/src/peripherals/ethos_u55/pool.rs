// SPDX-License-Identifier: MIT

//! One untiled 8-bit NHWC input and output with matching quantization.
//! Process one kernel sample per tick, independent of tensor dimensions.
use super::{BUS_ERROR, PARSE_ERROR};
use crate::Bus;

#[derive(Default, Debug)]
pub(super) struct Pool {
    pub fields: [u16; 32],
    pub kernel: [u16; 8],
    pub layout: [u32; 23],
    work: Option<Window>,
}

#[derive(Debug)]
struct Window {
    src: u32,
    dst: u32,
    x: u32,
    y: u32,
    c: u32,
    dx: u32,
    dy: u32,
    peak: i32,
    min: i32,
    max: i32,
}

impl Pool {
    pub fn start(&mut self, bases: &[u64; 8]) -> Result<(), u32> {
        let f = &self.fields;
        let k = &self.kernel;
        // Reject padding, upscale, tiled buffers, dilation and rescaling.
        if f[..4] != [0; 4]
            || f[7] != 0
            || f[5] > 1
            || f[5] != f[0x14]
            || f[9] != f[0x18]
            || f[4] != f[0x13]
            || f[0x11] != f[0x1a]
            || f[0x12] != f[0x1b]
            || k[2] & !3 != 0
            || k[5] != 0
        {
            return Err(PARSE_ERROR);
        }
        let (sx, sy) = self.stride();
        if u32::from(f[0x11]) * sx + u32::from(k[0]) > u32::from(f[10])
            || u32::from(f[0x12]) * sy + u32::from(k[1]) > u32::from(f[11])
        {
            return Err(PARSE_ERROR);
        }
        let base = |i: usize| {
            let b = *bases.get(f[i + 15] as usize).ok_or(PARSE_ERROR)?;
            u32::try_from(b)
                .ok()
                .and_then(|v| v.checked_add(self.layout[i]))
                .ok_or(BUS_ERROR)
        };
        let (lo, hi) = if f[5] == 1 { (-128, 127) } else { (0, 255) };
        let min = lo.max(k[6] as i16 as i32);
        let max = hi.min(k[7] as i16 as i32);
        if min > max {
            return Err(PARSE_ERROR);
        }
        self.work = Some(Window {
            src: base(0)?,
            dst: base(16)?,
            x: 0,
            y: 0,
            c: 0,
            dx: 0,
            dy: 0,
            peak: lo,
            min,
            max,
        });
        Ok(())
    }

    fn stride(&self) -> (u32, u32) {
        let s = u32::from(self.kernel[2]);
        (1 + (s & 1), 1 + ((s >> 1) & 1))
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub fn sample(&mut self, bus: &mut dyn Bus) -> Result<(), u32> {
        let (sx, sy) = self.stride();
        let Some(mut w) = self.work.take() else {
            return Ok(());
        };
        let addr = |start: u32, i: usize, x: u32, y: u32, c: u32| {
            let s = &self.layout[i + 4..=i + 6];
            let a = u64::from(start)
                + u64::from(s[0]) * u64::from(x)
                + u64::from(s[1]) * u64::from(y)
                + u64::from(s[2]) * u64::from(c);
            if a > u32::MAX as u64 {
                Err(BUS_ERROR)
            } else {
                Ok(a)
            }
        };
        let a = addr(w.src, 0, w.x * sx + w.dx, w.y * sy + w.dy, w.c)?;
        let v = bus.read_u8(a).map_err(|_| BUS_ERROR)?;
        let signed = self.fields[5] == 1;
        w.peak = w.peak.max(if signed { v as i8 as i32 } else { v as i32 });
        w.dx += 1;
        if w.dx > u32::from(self.kernel[0]) {
            w.dx = 0;
            w.dy += 1;
        }
        if w.dy > u32::from(self.kernel[1]) {
            bus.write_u8(
                addr(w.dst, 16, w.x, w.y, w.c)?,
                w.peak.clamp(w.min, w.max) as u8,
            )
            .map_err(|_| BUS_ERROR)?;
            w.peak = i32::MIN;
            w.dy = 0;
            w.c += 1;
            if w.c > u32::from(self.fields[0x13]) {
                w.c = 0;
                w.x += 1;
                if w.x > u32::from(self.fields[0x11]) {
                    w.x = 0;
                    w.y += 1;
                    if w.y > u32::from(self.fields[0x12]) {
                        return Ok(());
                    }
                }
            }
        }
        self.work = Some(w);
        Ok(())
    }
}
