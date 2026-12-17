// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! RISC-V bit-manipulation (Zba/Zbb/Zbs) and code-size (Zcb/Zcmp) decoding.
//!
//! `decode_rv32` leaves every one of these encodings `Unknown`, so a core
//! without the extensions keeps trapping on them. A core that implements
//! them (see `RiscVCoreProfile::has_zb_zc`) decodes the `Unknown` result
//! again with [`decode_zb_zc`]. Zcb forms that are plain base instructions
//! (`c.lbu` → `lbu`, `c.not` → `xori -1`, `c.mul` → `mul`, ...) expand to the
//! base variant; only the genuinely new operations get their own variants.
//! Encodings are checked in the tests against the GNU assembler for
//! `rv32imafc_zba_zbb_zbs_zcb_zcmp` (ESP-IDF `riscv32-esp-elf` toolchain).

use super::riscv::Instruction;

/// A Zba/Zbb/Zbs operation. `eval(a, b)` takes `rs1` and either `rs2` or the
/// shift-amount immediate; unary operations ignore `b`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ZbOp {
    Sh1add,
    Sh2add,
    Sh3add,
    Andn,
    Orn,
    Xnor,
    Min,
    Minu,
    Max,
    Maxu,
    Rol,
    Ror,
    Clz,
    Ctz,
    Cpop,
    SextB,
    SextH,
    ZextH,
    OrcB,
    Rev8,
    Bclr,
    Bset,
    Binv,
    Bext,
}

impl ZbOp {
    pub fn eval(self, a: u32, b: u32) -> u32 {
        let bit = 1u32 << (b & 31);
        match self {
            Self::Sh1add => (a << 1).wrapping_add(b),
            Self::Sh2add => (a << 2).wrapping_add(b),
            Self::Sh3add => (a << 3).wrapping_add(b),
            Self::Andn => a & !b,
            Self::Orn => a | !b,
            Self::Xnor => !(a ^ b),
            Self::Min => (a as i32).min(b as i32) as u32,
            Self::Minu => a.min(b),
            Self::Max => (a as i32).max(b as i32) as u32,
            Self::Maxu => a.max(b),
            Self::Rol => a.rotate_left(b & 31),
            Self::Ror => a.rotate_right(b & 31),
            Self::Clz => a.leading_zeros(),
            Self::Ctz => a.trailing_zeros(),
            Self::Cpop => a.count_ones(),
            Self::SextB => a as u8 as i8 as i32 as u32,
            Self::SextH => a as u16 as i16 as i32 as u32,
            Self::ZextH => a & 0xFFFF,
            Self::OrcB => {
                u32::from_le_bytes(a.to_le_bytes().map(|x| if x == 0 { 0 } else { 0xFF }))
            }
            Self::Rev8 => a.swap_bytes(),
            Self::Bclr => a & !bit,
            Self::Bset => a | bit,
            Self::Binv => a ^ bit,
            Self::Bext => (a >> (b & 31)) & 1,
        }
    }
}

/// Decode a Zba/Zbb/Zbs (32-bit) or Zcb/Zcmp (16-bit) encoding, or `None`.
pub fn decode_zb_zc(inst: u32) -> Option<Instruction> {
    if inst & 3 == 3 {
        decode_zb(inst)
    } else {
        decode_zc(inst as u16)
    }
}

fn decode_zb(inst: u32) -> Option<Instruction> {
    use ZbOp::*;
    let rd = ((inst >> 7) & 0x1F) as u8;
    let rs1 = ((inst >> 15) & 0x1F) as u8;
    let rs2 = ((inst >> 20) & 0x1F) as u8;
    let funct3 = (inst >> 12) & 7;
    let funct7 = inst >> 25;
    let op = match inst & 0x7F {
        0x33 => match (funct7, funct3) {
            (0x10, 2) => Sh1add,
            (0x10, 4) => Sh2add,
            (0x10, 6) => Sh3add,
            (0x20, 7) => Andn,
            (0x20, 6) => Orn,
            (0x20, 4) => Xnor,
            (0x05, 4) => Min,
            (0x05, 5) => Minu,
            (0x05, 6) => Max,
            (0x05, 7) => Maxu,
            (0x30, 1) => Rol,
            (0x30, 5) => Ror,
            (0x24, 1) => Bclr,
            (0x14, 1) => Bset,
            (0x34, 1) => Binv,
            (0x24, 5) => Bext,
            (0x04, 4) if rs2 == 0 => ZextH,
            _ => return None,
        },
        0x13 => {
            // RV32 shift immediates: imm[11:5] selects the operation and
            // shamt is imm[4:0]; funct7 bit 0 (shamt[5]) set is reserved.
            let unary = match (funct7, rs2, funct3) {
                (0x30, 0, 1) => Some(Clz),
                (0x30, 1, 1) => Some(Ctz),
                (0x30, 2, 1) => Some(Cpop),
                (0x30, 4, 1) => Some(SextB),
                (0x30, 5, 1) => Some(SextH),
                (0x14, 7, 5) => Some(OrcB),
                (0x34, 0x18, 5) => Some(Rev8),
                _ => None,
            };
            let op = match unary {
                Some(op) => op,
                None => match (funct7, funct3) {
                    (0x24, 1) => Bclr,
                    (0x14, 1) => Bset,
                    (0x34, 1) => Binv,
                    (0x24, 5) => Bext,
                    (0x30, 5) => Ror,
                    _ => return None,
                },
            };
            return Some(Instruction::ZbImm {
                op,
                rd,
                rs1,
                imm: rs2,
            });
        }
        _ => return None,
    };
    Some(Instruction::Zb { op, rd, rs1, rs2 })
}

/// Zcmp `rlist` (4..=15) → the stack-adjust base for RV32, or `None` when the
/// list is reserved.
pub fn zcmp_stack_base(rlist: u8) -> Option<u32> {
    match rlist {
        4..=7 => Some(16),
        8..=11 => Some(32),
        12..=14 => Some(48),
        15 => Some(64),
        _ => None,
    }
}

/// Bytes a `cm.push`/`cm.pop` moves `sp` by: the list's base plus
/// `spimm * 16`. Only called for decoded (non-reserved) lists.
pub fn zcmp_stack_adj(rlist: u8, spimm: u8) -> u32 {
    zcmp_stack_base(rlist).unwrap_or(0) + 16 * u32::from(spimm)
}

/// Zcmp `rlist` → the saved registers, in the order the spec stores them
/// (highest address first): s11..s0 then ra. `rlist == 15` is {ra, s0-s11}.
pub fn zcmp_regs(rlist: u8) -> impl Iterator<Item = usize> {
    const ORDER: [usize; 13] = [27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 9, 8, 1];
    let count = match rlist {
        4..=14 => usize::from(rlist - 3),
        15 => 13,
        _ => 0,
    };
    ORDER[ORDER.len() - count..].iter().copied()
}

/// Zcmp `sreg` field (r1s'/r2s') → x8, x9, x18..x23.
fn zcmp_sreg(field: u16) -> u8 {
    let f = (field & 7) as u8;
    if f < 2 {
        8 + f
    } else {
        16 + f
    }
}

fn decode_zc(inst: u16) -> Option<Instruction> {
    let rs1p = (((inst >> 7) & 7) + 8) as u8;
    let rdp = (((inst >> 2) & 7) + 8) as u8;
    let funct3 = inst >> 13;
    match (inst & 3, funct3) {
        // Zcb loads/stores: 100 funct3[12:10] rs1' uimm rd'/rs2' 00.
        (0, 4) => {
            let b6 = (inst >> 6) & 1;
            let b5 = i32::from((inst >> 5) & 1);
            let byte_off = i32::from(b6) | (b5 << 1);
            let half_off = b5 << 1;
            Some(match ((inst >> 10) & 7, b6) {
                (0, _) => Instruction::Lbu {
                    rd: rdp,
                    rs1: rs1p,
                    imm: byte_off,
                },
                (1, 0) => Instruction::Lhu {
                    rd: rdp,
                    rs1: rs1p,
                    imm: half_off,
                },
                (1, 1) => Instruction::Lh {
                    rd: rdp,
                    rs1: rs1p,
                    imm: half_off,
                },
                (2, _) => Instruction::Sb {
                    rs1: rs1p,
                    rs2: rdp,
                    imm: byte_off,
                },
                (3, 0) => Instruction::Sh {
                    rs1: rs1p,
                    rs2: rdp,
                    imm: half_off,
                },
                _ => return None,
            })
        }
        // Zcb arithmetic: 100 111 rd' funct2 ... 01.
        (1, 4) if (inst >> 10) & 7 == 7 => {
            let rd = rs1p;
            match ((inst >> 5) & 3, (inst >> 2) & 7) {
                (3, 0) => Some(Instruction::Andi {
                    rd,
                    rs1: rd,
                    imm: 0xFF,
                }),
                (3, 1) => Some(Instruction::ZbImm {
                    op: ZbOp::SextB,
                    rd,
                    rs1: rd,
                    imm: 0,
                }),
                (3, 2) => Some(Instruction::ZbImm {
                    op: ZbOp::ZextH,
                    rd,
                    rs1: rd,
                    imm: 0,
                }),
                (3, 3) => Some(Instruction::ZbImm {
                    op: ZbOp::SextH,
                    rd,
                    rs1: rd,
                    imm: 0,
                }),
                // 100 is c.zext.w, RV64 only.
                (3, 5) => Some(Instruction::Xori {
                    rd,
                    rs1: rd,
                    imm: -1,
                }),
                (2, _) => Some(Instruction::Mul {
                    rd,
                    rs1: rd,
                    rs2: rdp,
                }),
                _ => None,
            }
        }
        // Zcmp: quadrant 2, funct3 101 (the RV32DC c.fsdsp slot).
        (2, 5) => {
            let rlist = ((inst >> 4) & 0xF) as u8;
            let spimm = ((inst >> 2) & 3) as u8;
            match (inst >> 8) & 0x1F {
                0b11000 | 0b11010 | 0b11100 | 0b11110 if zcmp_stack_base(rlist).is_none() => None,
                0b11000 => Some(Instruction::CmPush { rlist, spimm }),
                0b11010 => Some(Instruction::CmPop {
                    rlist,
                    spimm,
                    ret: false,
                }),
                0b11110 => Some(Instruction::CmPop {
                    rlist,
                    spimm,
                    ret: true,
                }),
                0b11100 => Some(Instruction::CmPopretz { rlist, spimm }),
                _ if (inst >> 10) & 7 == 0b011 => {
                    let r1s = zcmp_sreg(inst >> 7);
                    let r2s = zcmp_sreg(inst >> 2);
                    match (inst >> 5) & 3 {
                        // mvsa01 with r1s == r2s is reserved.
                        1 if r1s != r2s => Some(Instruction::CmMvsa01 { r1s, r2s }),
                        3 => Some(Instruction::CmMva01s { r1s, r2s }),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}
