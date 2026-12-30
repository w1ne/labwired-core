// SPDX-License-Identifier: MIT

//! Untiled 8-bit NHWC tensors with per-tensor quantization.
//! Process one kernel sample per tick, independent of tensor dimensions.
use super::{BUS_ERROR, PARSE_ERROR};
use crate::Bus;

#[derive(Default, Debug)]
pub(super) struct Pool {
    pub conv: super::pointwise::Pointwise,
    pub fields: [u16; 32],
    pub kernel: [u16; 8],
    pub layout: [u32; 31],
    pub second: [u16; 16],
    pub scale: u32,
    pub shift: u16,
    pub acc_format: u16,
    pub operands: [u32; 2],
    work: Option<Window>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Op {
    Pool,
    Conv,
    Mul,
    Add,
    Sub,
    Min,
    Max,
}

#[derive(Debug)]
struct Window {
    op: Op,
    rhs: u32,
    src: u32,
    dst: u32,
    output_strides: [u32; 3],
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
    pub fn load_weights(&mut self, bus: &dyn Bus, bases: &[u64; 8], u85: bool) -> Result<(), u32> {
        let result = self.conv.load(bus, bases, self.fields[0x13] + 1, u85);
        if result.is_err() {
            self.work = None;
        }
        result
    }
    pub fn start(&mut self, bases: &[u64; 8], op: Op, u85: bool) -> Result<(), u32> {
        let f = &self.fields;
        let k = &self.kernel;
        let scaled = matches!(op, Op::Mul | Op::Add | Op::Sub);
        // Global OFM multiplier, TFL double rounding, 16-bit operand scales.
        if scaled
            && (!(31..=62).contains(&self.shift)
                || self.scale > i32::MAX as u32
                || (op != Op::Mul && self.operands.iter().any(|&v| v > 65535)))
        {
            return Err(PARSE_ERROR);
        }
        if op == Op::Conv {
            // U85 dense 64x16, signed int8, reset I32 accumulator, per-channel scales.
            let valid = if u85 {
                f[4] == 63 && f[0x13] == 15 && f[5] == 1 && self.acc_format == 0x300
            } else {
                f[4] < 32 && f[0x13] < 8
            };
            if !valid || k[..3] != [0; 3] {
                return Err(PARSE_ERROR);
            }
        }
        // U85 OFM_PRECISION[13:11]. Keep the input traversal and permute the
        // destination strides once, without changing the saved command registers.
        let transpose = if u85 && op == Op::Pool {
            f[0x14] & 0x3800
        } else {
            0
        };
        let (x, y, c) = (self.layout[20], self.layout[21], self.layout[22]);
        let output_strides = match transpose >> 11 {
            0 => [x, y, c], // HWC
            1 => [y, x, c], // WHC
            2 => [c, y, x], // HCW
            3 => [y, c, x], // WCH
            6 => [c, x, y], // CHW
            7 => [x, c, y], // CWH
            _ => return Err(PARSE_ERROR),
        };
        // Reject padding, upscale, tiled buffers and dilation.
        if f[..4] != [0; 4]
            || f[7] != 0
            || f[5] > 1
            || f[0x14] & !transpose != (f[5] | (u16::from(scaled || (u85 && op != Op::Conv)) << 8))
            || (op != Op::Conv && !scaled && f[9] != f[0x18])
            || (op != Op::Conv && f[4] != f[0x13])
            || f[0x11] != f[0x1a]
            || f[0x12] != f[0x1b]
            || (op == Op::Pool && k[2] & !3 != 0)
            || k[5] != 0
        {
            return Err(PARSE_ERROR);
        }
        let (sx, sy, kw, kh) = self.geometry(op);
        if u32::from(f[0x11]) * sx + kw > u32::from(f[10])
            || u32::from(f[0x12]) * sy + kh > u32::from(f[11])
        {
            return Err(PARSE_ERROR);
        }
        let base = |i: usize, region: u16| {
            let b = *bases.get(region as usize).ok_or(PARSE_ERROR)?;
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
            op,
            src: base(0, f[15])?,
            dst: base(16, f[31])?,
            output_strides,
            rhs: if matches!(op, Op::Pool | Op::Conv) {
                0
            } else {
                let r = &self.second;
                if r[0] != 0
                    || r[5] != f[5]
                    || (!scaled && r[9] != f[9])
                    || r[10] != f[0x11]
                    || r[11] != f[0x12]
                    || (!scaled && (self.scale != 1 || self.shift != 0))
                {
                    return Err(PARSE_ERROR);
                }
                base(24, r[15])?
            },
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

    // Vela preserves pooling registers between commands. Comparisons
    // always address the two inputs at the output coordinate.
    fn geometry(&self, op: Op) -> (u32, u32, u32, u32) {
        if op != Op::Pool {
            return (1, 1, 0, 0);
        }
        let s = u32::from(self.kernel[2]);
        (
            1 + (s & 1),
            1 + ((s >> 1) & 1),
            self.kernel[0] as u32,
            self.kernel[1] as u32,
        )
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub fn sample(&mut self, bus: &mut dyn Bus) -> Result<(), u32> {
        let Some(mut w) = self.work.take() else {
            return Ok(());
        };
        let (sx, sy, kw, kh) = self.geometry(w.op);
        let addr = |start: u32, s: &[u32], x: u32, y: u32, c: u32| {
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
        let src = |c| {
            addr(
                w.src,
                &self.layout[4..7],
                w.x * sx + w.dx,
                w.y * sy + w.dy,
                c,
            )
        };
        let read = |a| {
            let v = bus.read_u8(a).map_err(|_| BUS_ERROR)?;
            Ok::<_, u32>(if self.fields[5] == 1 {
                v as i8 as i32
            } else {
                v as i32
            })
        };
        let lhs = || read(src(w.c)?);
        w.peak = match w.op {
            Op::Conv => self
                .conv
                .dot(w.c, u32::from(self.fields[4]) + 1, |i| {
                    Ok(read(src(i)?)? - i32::from(self.fields[9] as i16))
                })?
                .saturating_add(i32::from(self.fields[0x18] as i16)),
            Op::Pool => w.peak.max(lhs()?),
            Op::Mul | Op::Add | Op::Sub => {
                let rhs = read(addr(w.rhs, &self.layout[28..31], w.x, w.y, w.c)?)?;
                let a = i64::from(lhs()?) - i64::from(self.fields[9] as i16);
                let b = i64::from(rhs) - i64::from(self.second[9] as i16);
                let acc = if w.op == Op::Mul {
                    a * b
                } else {
                    let sign = if w.op == Op::Add { 1 } else { -1 };
                    a * i64::from(self.operands[0]) + sign * b * i64::from(self.operands[1])
                };
                requantize(acc, self.scale, self.shift)
                    .saturating_add(i32::from(self.fields[0x18] as i16))
            }
            Op::Min => lhs()?.min(read(addr(w.rhs, &self.layout[28..31], w.x, w.y, w.c)?)?),
            Op::Max => lhs()?.max(read(addr(w.rhs, &self.layout[28..31], w.x, w.y, w.c)?)?),
        };
        w.dx += 1;
        if w.dx > kw {
            w.dx = 0;
            w.dy += 1;
        }
        if w.dy > kh {
            bus.write_u8(
                addr(w.dst, &w.output_strides, w.x, w.y, w.c)?,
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

// The high multiply rounds ties toward positive infinity. The second
// divide rounds ties away from zero (Vela fp_math, TFL mode).
pub(super) fn requantize(acc: i64, scale: u32, shift: u16) -> i32 {
    let product = i128::from(acc) * i128::from(scale);
    let mut value = (product + (1i128 << 30)) >> 31;
    if shift > 31 {
        value = (value + (1i128 << (shift - 32)) - i128::from(value < 0)) >> (shift - 31);
    }
    value.clamp(i32::MIN as i128, i32::MAX as i128) as i32
}
