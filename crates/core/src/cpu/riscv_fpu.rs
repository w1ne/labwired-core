// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! RV32F single-precision arithmetic for the RV32 core (`RiscVCoreProfile::
//! QingkeV4F`, the CH32V30x). Every operation takes and returns raw IEEE 754
//! binary32 bit patterns plus the `fflags` bits it raises, in all five RISC-V
//! rounding modes.
//!
//! Method: the operands are widened to `f64`, where a binary32 product is
//! exact and a sum, quotient or square root is correctly rounded with an
//! error term that an error-free transformation recovers (TwoSum, or the FMA
//! residual). The pair (`f64` value, sign of the error) is then rounded once
//! to binary32 by [`round_pack`], the Berkeley SoftFloat `roundPackToF32`
//! algorithm, which also yields the inexact, overflow and underflow flags.
//! Tininess is detected after rounding, as the RISC-V F extension requires.
//! NaN results are the canonical quiet NaN (0x7FC00000); payloads are not
//! propagated.

use super::RiscV;
use crate::{Bus, SimResult};

pub const FLAG_NV: u32 = 0x10;
pub const FLAG_DZ: u32 = 0x08;
pub const FLAG_OF: u32 = 0x04;
pub const FLAG_UF: u32 = 0x02;
pub const FLAG_NX: u32 = 0x01;

pub const CANONICAL_NAN: u32 = 0x7FC0_0000;
const SIGN: u32 = 0x8000_0000;

/// `mstatus.FS` (bits 14:13). Zero disables the FPU: every F instruction and
/// every access to `fflags`/`frm`/`fcsr` raises an illegal-instruction trap.
pub const MSTATUS_FS: u32 = 0x0000_6000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rounding {
    /// Round to nearest, ties to even.
    Rne,
    /// Round towards zero.
    Rtz,
    /// Round down, towards negative infinity.
    Rdn,
    /// Round up, towards positive infinity.
    Rup,
    /// Round to nearest, ties to maximum magnitude.
    Rmm,
}

impl Rounding {
    /// Decode a 3-bit `rm`/`frm` value. 5 and 6 are reserved; 7 (dynamic) is
    /// resolved by the caller before it gets here.
    pub fn from_bits(bits: u32) -> Option<Self> {
        Some(match bits {
            0 => Self::Rne,
            1 => Self::Rtz,
            2 => Self::Rdn,
            3 => Self::Rup,
            4 => Self::Rmm,
            _ => return None,
        })
    }
}

fn is_nan(bits: u32) -> bool {
    bits & 0x7FFF_FFFF > 0x7F80_0000
}

fn is_signaling(bits: u32) -> bool {
    is_nan(bits) && bits & 0x0040_0000 == 0
}

fn is_inf(bits: u32) -> bool {
    bits & 0x7FFF_FFFF == 0x7F80_0000
}

fn is_zero(bits: u32) -> bool {
    bits & 0x7FFF_FFFF == 0
}

fn negative(bits: u32) -> bool {
    bits & SIGN != 0
}

fn signed_zero(neg: bool) -> u32 {
    if neg {
        SIGN
    } else {
        0
    }
}

fn signed_inf(neg: bool) -> u32 {
    signed_zero(neg) | 0x7F80_0000
}

/// The result of an operation with at least one NaN operand.
fn nan_result(operands: &[u32]) -> (u32, u32) {
    let flags = if operands.iter().any(|&b| is_signaling(b)) {
        FLAG_NV
    } else {
        0
    };
    (CANONICAL_NAN, flags)
}

fn wide(bits: u32) -> f64 {
    f64::from(f32::from_bits(bits))
}

fn shift_right_jam(value: u64, dist: u32) -> u64 {
    if dist == 0 {
        value
    } else if dist < 64 {
        (value >> dist) | u64::from(value << (64 - dist) != 0)
    } else {
        u64::from(value != 0)
    }
}

/// Berkeley SoftFloat `softfloat_roundPackToF32`. `sig` carries the
/// significand with its leading one at bit 30 and seven rounding bits; the
/// value is `sig / 2^30 * 2^(exp + 1 - 127)`.
fn round_pack(neg: bool, mut exp: i32, mut sig: u32, rm: Rounding) -> (u32, u32) {
    let near_even = rm == Rounding::Rne;
    let increment: u32 = match rm {
        Rounding::Rne | Rounding::Rmm => 0x40,
        Rounding::Rtz => 0,
        Rounding::Rdn => {
            if neg {
                0x7F
            } else {
                0
            }
        }
        Rounding::Rup => {
            if neg {
                0
            } else {
                0x7F
            }
        }
    };
    let mut flags = 0;
    let mut round_bits = sig & 0x7F;
    if !(0..0xFD).contains(&exp) {
        if exp < 0 {
            // Tininess after rounding.
            let tiny = exp < -1 || u64::from(sig) + u64::from(increment) < 0x8000_0000;
            sig = shift_right_jam(u64::from(sig), exp.unsigned_abs()) as u32;
            exp = 0;
            round_bits = sig & 0x7F;
            if tiny && round_bits != 0 {
                flags |= FLAG_UF;
            }
        } else if exp > 0xFD || u64::from(sig) + u64::from(increment) >= 0x8000_0000 {
            let bits = signed_inf(neg) - u32::from(increment == 0);
            return (bits, FLAG_OF | FLAG_NX);
        }
    }
    sig = (sig + increment) >> 7;
    if round_bits != 0 {
        flags |= FLAG_NX;
    }
    if round_bits == 0x40 && near_even {
        sig &= !1;
    }
    if sig == 0 {
        exp = 0;
    }
    (
        signed_zero(neg)
            .wrapping_add((exp as u32) << 23)
            .wrapping_add(sig),
        flags,
    )
}

/// Round `hi + e` to binary32, where `hi` is a finite non-zero `f64` and `e`
/// is a real number with the sign of `err`, smaller than half a unit in the
/// last place of `hi` (zero when `err` is zero). A binary32 rounding boundary
/// is an exact `f64`, so `e` can only decide the sticky bit.
fn round_wide(hi: f64, err: f64, rm: Rounding) -> (u32, u32) {
    let bits = hi.to_bits();
    let neg = bits >> 63 != 0;
    let biased = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1 << 52) - 1);
    // Two extra low bits hold the sticky contribution of `e`.
    let (mut mant, exp2) = if biased == 0 {
        (frac << 2, -1022)
    } else {
        ((frac | (1 << 52)) << 2, biased - 1023)
    };
    if err != 0.0 {
        if (err > 0.0) != neg {
            mant |= 1;
        } else {
            mant -= 1;
        }
    }
    let top = 63 - mant.leading_zeros() as i32;
    let sig = if top >= 30 {
        shift_right_jam(mant, (top - 30) as u32)
    } else {
        mant << (30 - top)
    } as u32;
    round_pack(neg, exp2 - 54 + top + 126, sig, rm)
}

pub fn add(a: u32, b: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) || is_nan(b) {
        return nan_result(&[a, b]);
    }
    if is_inf(a) || is_inf(b) {
        if is_inf(a) && is_inf(b) && negative(a) != negative(b) {
            return (CANONICAL_NAN, FLAG_NV);
        }
        return (if is_inf(a) { a } else { b }, 0);
    }
    let (x, y) = (wide(a), wide(b));
    let sum = x + y;
    if sum == 0.0 {
        // Exact zero: equal-signed zeros keep their sign, a cancellation is
        // +0 except when rounding down.
        let neg = if negative(a) == negative(b) {
            negative(a)
        } else {
            rm == Rounding::Rdn
        };
        return (signed_zero(neg), 0);
    }
    let virtual_y = sum - x;
    let err = (x - (sum - virtual_y)) + (y - virtual_y);
    round_wide(sum, err, rm)
}

pub fn sub(a: u32, b: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) || is_nan(b) {
        return nan_result(&[a, b]);
    }
    add(a, b ^ SIGN, rm)
}

pub fn mul(a: u32, b: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) || is_nan(b) {
        return nan_result(&[a, b]);
    }
    let neg = negative(a) != negative(b);
    if is_inf(a) || is_inf(b) {
        if is_zero(a) || is_zero(b) {
            return (CANONICAL_NAN, FLAG_NV);
        }
        return (signed_inf(neg), 0);
    }
    if is_zero(a) || is_zero(b) {
        return (signed_zero(neg), 0);
    }
    round_wide(wide(a) * wide(b), 0.0, rm)
}

pub fn div(a: u32, b: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) || is_nan(b) {
        return nan_result(&[a, b]);
    }
    let neg = negative(a) != negative(b);
    if is_inf(a) {
        if is_inf(b) {
            return (CANONICAL_NAN, FLAG_NV);
        }
        return (signed_inf(neg), 0);
    }
    if is_inf(b) {
        return (signed_zero(neg), 0);
    }
    if is_zero(b) {
        if is_zero(a) {
            return (CANONICAL_NAN, FLAG_NV);
        }
        return (signed_inf(neg), FLAG_DZ);
    }
    if is_zero(a) {
        return (signed_zero(neg), 0);
    }
    let (x, y) = (wide(a), wide(b));
    let quotient = x / y;
    // x - quotient * y is exact; the true quotient is quotient + residual / y.
    let residual = (-quotient).mul_add(y, x);
    let err = if y < 0.0 { -residual } else { residual };
    round_wide(quotient, err, rm)
}

pub fn sqrt(a: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) {
        return nan_result(&[a]);
    }
    if is_zero(a) {
        return (a, 0);
    }
    if negative(a) {
        return (CANONICAL_NAN, FLAG_NV);
    }
    if is_inf(a) {
        return (a, 0);
    }
    let x = wide(a);
    let root = x.sqrt();
    let residual = (-root).mul_add(root, x);
    round_wide(root, residual, rm)
}

/// Fused `a * b + c` with a single rounding.
pub fn fma(a: u32, b: u32, c: u32, rm: Rounding) -> (u32, u32) {
    // Infinity times zero is invalid even when the addend is a quiet NaN.
    if (is_inf(a) && is_zero(b)) || (is_zero(a) && is_inf(b)) {
        return (CANONICAL_NAN, FLAG_NV);
    }
    if is_nan(a) || is_nan(b) || is_nan(c) {
        return nan_result(&[a, b, c]);
    }
    let product_neg = negative(a) != negative(b);
    if is_inf(a) || is_inf(b) {
        if is_inf(c) && negative(c) != product_neg {
            return (CANONICAL_NAN, FLAG_NV);
        }
        return (signed_inf(product_neg), 0);
    }
    if is_inf(c) {
        return (c, 0);
    }
    let product = wide(a) * wide(b);
    let addend = wide(c);
    let sum = product + addend;
    if sum == 0.0 {
        let both_zero_same_sign = product == 0.0 && product_neg == negative(c);
        let neg = if both_zero_same_sign {
            product_neg
        } else {
            rm == Rounding::Rdn
        };
        return (signed_zero(neg), 0);
    }
    let virtual_addend = sum - product;
    let err = (product - (sum - virtual_addend)) + (addend - virtual_addend);
    round_wide(sum, err, rm)
}

fn round_to_integral(value: f64, rm: Rounding) -> f64 {
    match rm {
        Rounding::Rne => value.round_ties_even(),
        Rounding::Rtz => value.trunc(),
        Rounding::Rdn => value.floor(),
        Rounding::Rup => value.ceil(),
        Rounding::Rmm => value.round(),
    }
}

/// FCVT.W.S: out-of-range values and NaN saturate and raise invalid.
pub fn to_i32(a: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) {
        return (0x7FFF_FFFF, FLAG_NV);
    }
    let value = wide(a);
    let rounded = round_to_integral(value, rm);
    if rounded < -2_147_483_648.0 {
        (0x8000_0000, FLAG_NV)
    } else if rounded > 2_147_483_647.0 {
        (0x7FFF_FFFF, FLAG_NV)
    } else {
        let flags = if rounded != value { FLAG_NX } else { 0 };
        (rounded as i32 as u32, flags)
    }
}

/// FCVT.WU.S.
pub fn to_u32(a: u32, rm: Rounding) -> (u32, u32) {
    if is_nan(a) {
        return (0xFFFF_FFFF, FLAG_NV);
    }
    let value = wide(a);
    let rounded = round_to_integral(value, rm);
    if rounded < 0.0 {
        (0, FLAG_NV)
    } else if rounded > 4_294_967_295.0 {
        (0xFFFF_FFFF, FLAG_NV)
    } else {
        let flags = if rounded != value { FLAG_NX } else { 0 };
        (rounded as u32, flags)
    }
}

/// FCVT.S.W.
pub fn from_i32(value: i32, rm: Rounding) -> (u32, u32) {
    if value == 0 {
        return (0, 0);
    }
    round_wide(f64::from(value), 0.0, rm)
}

/// FCVT.S.WU.
pub fn from_u32(value: u32, rm: Rounding) -> (u32, u32) {
    if value == 0 {
        return (0, 0);
    }
    round_wide(f64::from(value), 0.0, rm)
}

/// FMIN.S / FMAX.S (F extension 2.2: IEEE 754-2019 minimumNumber and
/// maximumNumber, with -0 ordered below +0).
pub fn min_max(a: u32, b: u32, max: bool) -> (u32, u32) {
    let flags = if is_signaling(a) || is_signaling(b) {
        FLAG_NV
    } else {
        0
    };
    let bits = match (is_nan(a), is_nan(b)) {
        (true, true) => CANONICAL_NAN,
        (true, false) => b,
        (false, true) => a,
        (false, false) => {
            let (x, y) = (f32::from_bits(a), f32::from_bits(b));
            let a_is_less = x < y || (x == y && negative(a) && !negative(b));
            if a_is_less != max {
                a
            } else {
                b
            }
        }
    };
    (bits, flags)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    Eq,
    Lt,
    Le,
}

/// FEQ.S is a quiet comparison (invalid on a signaling NaN only); FLT.S and
/// FLE.S are signaling (invalid on any NaN).
pub fn compare(a: u32, b: u32, kind: Compare) -> (u32, u32) {
    if is_nan(a) || is_nan(b) {
        let invalid = kind != Compare::Eq || is_signaling(a) || is_signaling(b);
        return (0, if invalid { FLAG_NV } else { 0 });
    }
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    let result = match kind {
        Compare::Eq => x == y,
        Compare::Lt => x < y,
        Compare::Le => x <= y,
    };
    (u32::from(result), 0)
}

/// FCLASS.S one-hot class mask.
pub fn classify(a: u32) -> u32 {
    let neg = negative(a);
    let exp = (a >> 23) & 0xFF;
    let frac = a & 0x007F_FFFF;
    let bit = if exp == 0xFF {
        if frac == 0 {
            if neg {
                0
            } else {
                7
            }
        } else if is_signaling(a) {
            8
        } else {
            9
        }
    } else if exp == 0 {
        match (frac == 0, neg) {
            (true, true) => 3,
            (true, false) => 4,
            (false, true) => 2,
            (false, false) => 5,
        }
    } else if neg {
        1
    } else {
        6
    };
    1 << bit
}

/// What [`RiscV::execute_fp`] did with an opcode the integer decoder left
/// `Unknown`.
pub(super) enum FpOutcome {
    /// Retired; continue with the next instruction.
    Retired,
    /// Raised an illegal-instruction trap (FPU off, or a reserved rounding
    /// mode). The trap is already taken.
    Trapped,
    /// Not an RV32F / RV32FC encoding.
    NotFp,
}

impl RiscV {
    fn fp_illegal(&mut self, opcode: u32) -> SimResult<FpOutcome> {
        // EXT_ILL reports only the lazy-enable case, not e.g. a reserved rm.
        if !self.fp_enabled() {
            self.note_fpu_illegal();
        }
        self.mtval = opcode;
        self.handle_trap(2, self.pc);
        Ok(FpOutcome::Trapped)
    }

    pub(super) fn fp_enabled(&self) -> bool {
        self.mstatus & MSTATUS_FS != 0
    }

    /// An executed F instruction, or a write to `fcsr`, leaves `mstatus.FS`
    /// Dirty (QingKe V4 manual, Table 8-5: "if the value is 1 or 2, the field
    /// will be updated to 3 when the floating-point instruction is executed").
    pub(super) fn fp_mark_dirty(&mut self) {
        self.mstatus |= MSTATUS_FS;
    }

    fn fp_write(&mut self, rd: usize, bits: u32, flags: u32) {
        self.f[rd] = bits;
        self.fcsr |= flags;
    }

    fn fp_write_int(&mut self, rd: usize, value: u32, flags: u32) {
        self.write_reg(rd as u8, value);
        self.fcsr |= flags;
    }

    /// Execute one RV32F or RV32FC instruction. `opcode` is the raw
    /// instruction word (16 significant bits for a compressed one).
    pub(super) fn execute_fp(
        &mut self,
        bus: &mut dyn Bus,
        opcode: u32,
        inst_len: u32,
    ) -> SimResult<FpOutcome> {
        let outcome = if inst_len == 2 {
            self.execute_fp_compressed(bus, opcode)?
        } else {
            self.execute_fp_word(bus, opcode)?
        };
        if matches!(outcome, FpOutcome::Retired) {
            self.fp_mark_dirty();
        }
        Ok(outcome)
    }

    fn execute_fp_word(&mut self, bus: &mut dyn Bus, opcode: u32) -> SimResult<FpOutcome> {
        let rd = ((opcode >> 7) & 0x1F) as usize;
        let funct3 = (opcode >> 12) & 0x7;
        let rs1 = ((opcode >> 15) & 0x1F) as usize;
        let rs2 = ((opcode >> 20) & 0x1F) as usize;
        let major = opcode & 0x7F;
        match major {
            // FLW
            0x07 if funct3 == 2 => {
                let imm = (opcode as i32) >> 20;
                self.fp_load(bus, opcode, rd, self.x[rs1].wrapping_add(imm as u32))
            }
            // FSW
            0x27 if funct3 == 2 => {
                let imm = (((opcode as i32) >> 25) << 5) | ((opcode >> 7) & 0x1F) as i32;
                self.fp_store(bus, opcode, rs2, self.x[rs1].wrapping_add(imm as u32))
            }
            // FMADD.S, FMSUB.S, FNMSUB.S, FNMADD.S (fmt = 00)
            0x43 | 0x47 | 0x4B | 0x4F if (opcode >> 25) & 0x3 == 0 => {
                let Some(rm) = self.fp_rounding(funct3) else {
                    return self.fp_illegal(opcode);
                };
                let rs3 = (opcode >> 27) as usize;
                let (mut a, b, mut c) = (self.f[rs1], self.f[rs2], self.f[rs3]);
                // FMSUB negates the addend, FNMSUB the product, FNMADD both.
                if major == 0x47 || major == 0x4F {
                    c ^= SIGN;
                }
                if major == 0x4B || major == 0x4F {
                    a ^= SIGN;
                }
                let (bits, flags) = fma(a, b, c, rm);
                self.fp_write(rd, bits, flags);
                Ok(FpOutcome::Retired)
            }
            0x53 => self.execute_op_fp(opcode, rd, funct3, rs1, rs2),
            _ => Ok(FpOutcome::NotFp),
        }
    }

    fn execute_op_fp(
        &mut self,
        opcode: u32,
        rd: usize,
        funct3: u32,
        rs1: usize,
        rs2: usize,
    ) -> SimResult<FpOutcome> {
        let funct7 = opcode >> 25;
        // funct7 bit 0 set selects double precision, which RV32F lacks.
        if funct7 & 0x3 != 0 {
            return Ok(FpOutcome::NotFp);
        }
        if !self.fp_enabled() {
            return self.fp_illegal(opcode);
        }
        let (a, b) = (self.f[rs1], self.f[rs2]);
        match (funct7, rs2, funct3) {
            (0x00 | 0x04 | 0x08 | 0x0C, _, _) => {
                let Some(rm) = self.fp_rounding(funct3) else {
                    return self.fp_illegal(opcode);
                };
                let (bits, flags) = match funct7 {
                    0x00 => add(a, b, rm),
                    0x04 => sub(a, b, rm),
                    0x08 => mul(a, b, rm),
                    _ => div(a, b, rm),
                };
                self.fp_write(rd, bits, flags);
            }
            (0x2C, 0, _) => {
                let Some(rm) = self.fp_rounding(funct3) else {
                    return self.fp_illegal(opcode);
                };
                let (bits, flags) = sqrt(a, rm);
                self.fp_write(rd, bits, flags);
            }
            // FSGNJ.S, FSGNJN.S, FSGNJX.S
            (0x10, _, 0..=2) => {
                let sign = match funct3 {
                    0 => b & SIGN,
                    1 => !b & SIGN,
                    _ => (a ^ b) & SIGN,
                };
                self.fp_write(rd, (a & !SIGN) | sign, 0);
            }
            (0x14, _, 0 | 1) => {
                let (bits, flags) = min_max(a, b, funct3 == 1);
                self.fp_write(rd, bits, flags);
            }
            // FCVT.W.S / FCVT.WU.S
            (0x60, 0 | 1, _) => {
                let Some(rm) = self.fp_rounding(funct3) else {
                    return self.fp_illegal(opcode);
                };
                let (value, flags) = if rs2 == 0 {
                    to_i32(a, rm)
                } else {
                    to_u32(a, rm)
                };
                self.fp_write_int(rd, value, flags);
            }
            // FMV.X.W / FCLASS.S
            (0x70, 0, 0) => self.fp_write_int(rd, a, 0),
            (0x70, 0, 1) => self.fp_write_int(rd, classify(a), 0),
            (0x50, _, 0..=2) => {
                let kind = match funct3 {
                    2 => Compare::Eq,
                    1 => Compare::Lt,
                    _ => Compare::Le,
                };
                let (value, flags) = compare(a, b, kind);
                self.fp_write_int(rd, value, flags);
            }
            // FCVT.S.W / FCVT.S.WU
            (0x68, 0 | 1, _) => {
                let Some(rm) = self.fp_rounding(funct3) else {
                    return self.fp_illegal(opcode);
                };
                let (bits, flags) = if rs2 == 0 {
                    from_i32(self.x[rs1] as i32, rm)
                } else {
                    from_u32(self.x[rs1], rm)
                };
                self.fp_write(rd, bits, flags);
            }
            // FMV.W.X
            (0x78, 0, 0) => self.fp_write(rd, self.x[rs1], 0),
            _ => return Ok(FpOutcome::NotFp),
        }
        Ok(FpOutcome::Retired)
    }

    /// Resolve an instruction's `rm` field against `fcsr.frm`. `None` means a
    /// reserved mode, or an FPU that is switched off: both are illegal.
    fn fp_rounding(&self, rm: u32) -> Option<Rounding> {
        if !self.fp_enabled() {
            return None;
        }
        let bits = if rm == 7 { (self.fcsr >> 5) & 0x7 } else { rm };
        Rounding::from_bits(bits)
    }

    fn fp_load(
        &mut self,
        bus: &mut dyn Bus,
        opcode: u32,
        rd: usize,
        addr: u32,
    ) -> SimResult<FpOutcome> {
        if !self.fp_enabled() {
            return self.fp_illegal(opcode);
        }
        let bits = self.load(bus, addr, 4)?;
        self.fp_write(rd, bits, 0);
        Ok(FpOutcome::Retired)
    }

    fn fp_store(
        &mut self,
        bus: &mut dyn Bus,
        opcode: u32,
        rs2: usize,
        addr: u32,
    ) -> SimResult<FpOutcome> {
        if !self.fp_enabled() {
            return self.fp_illegal(opcode);
        }
        self.store(bus, addr, 4, self.f[rs2])?;
        Ok(FpOutcome::Retired)
    }

    /// RV32FC: C.FLW, C.FSW, C.FLWSP, C.FSWSP.
    fn execute_fp_compressed(&mut self, bus: &mut dyn Bus, opcode: u32) -> SimResult<FpOutcome> {
        let funct3 = (opcode >> 13) & 0x7;
        match (opcode & 0x3, funct3) {
            (0, 3) | (0, 7) => {
                let reg = (((opcode >> 2) & 0x7) + 8) as usize;
                let base = self.x[(((opcode >> 7) & 0x7) + 8) as usize];
                let offset =
                    ((opcode >> 7) & 0x38) | ((opcode >> 4) & 0x4) | ((opcode << 1) & 0x40);
                if funct3 == 3 {
                    self.fp_load(bus, opcode, reg, base.wrapping_add(offset))
                } else {
                    self.fp_store(bus, opcode, reg, base.wrapping_add(offset))
                }
            }
            (2, 3) => {
                let rd = ((opcode >> 7) & 0x1F) as usize;
                let offset =
                    ((opcode >> 7) & 0x20) | ((opcode >> 2) & 0x1C) | ((opcode << 4) & 0xC0);
                self.fp_load(bus, opcode, rd, self.x[2].wrapping_add(offset))
            }
            (2, 7) => {
                let rs2 = ((opcode >> 2) & 0x1F) as usize;
                let offset = ((opcode >> 7) & 0x3C) | ((opcode >> 1) & 0xC0);
                self.fp_store(bus, opcode, rs2, self.x[2].wrapping_add(offset))
            }
            _ => Ok(FpOutcome::NotFp),
        }
    }
}
