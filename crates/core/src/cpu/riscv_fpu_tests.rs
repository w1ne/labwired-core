// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

use super::fpu::*;
use super::*;

const VECTORS: &str = include_str!("../../tests/fixtures/rv32f/vectors.txt");

fn run_vectors(text: &str) -> usize {
    let mut checked = 0;
    for (line_no, line) in text.lines().enumerate() {
        for record in line.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let fields: Vec<&str> = record.split_whitespace().collect();
            let hex = |i: usize| u32::from_str_radix(fields[i], 16).unwrap();
            let rm = Rounding::from_bits(hex(1)).unwrap();
            let (a, b, c, want, want_flags) = (hex(2), hex(3), hex(4), hex(5), hex(6));
            let got = match fields[0] {
                "add" => add(a, b, rm),
                "sub" => sub(a, b, rm),
                "mul" => mul(a, b, rm),
                "div" => div(a, b, rm),
                "sqrt" => sqrt(a, rm),
                "fma" => fma(a, b, c, rm),
                "f2i" => to_i32(a, rm),
                "f2u" => to_u32(a, rm),
                "i2f" => from_i32(a as i32, rm),
                "u2f" => from_u32(a, rm),
                other => panic!("unknown op {other}"),
            };
            assert_eq!(
                got,
                (want, want_flags),
                "line {}, vector {}: {record} -> got {:08x} flags {:02x}",
                line_no + 1,
                checked + 1,
                got.0,
                got.1
            );
            checked += 1;
        }
    }
    checked
}

/// Every operation, in the four `<fenv.h>` rounding modes, against results
/// and exception flags produced by x86-64 hardware
/// (tests/fixtures/rv32f/gen_vectors.c).
#[test]
fn arithmetic_matches_host_ieee_hardware_vectors() {
    assert_eq!(run_vectors(VECTORS), 1446);
}

/// The same check over a larger generated file:
/// `LABWIRED_RV32F_VECTORS=/path/to/vectors.txt cargo test ... -- --ignored`.
#[test]
#[ignore = "needs LABWIRED_RV32F_VECTORS"]
fn arithmetic_matches_external_vector_file() {
    let path = std::env::var("LABWIRED_RV32F_VECTORS").expect("LABWIRED_RV32F_VECTORS");
    let checked = run_vectors(&std::fs::read_to_string(path).unwrap());
    println!("checked {checked} vectors");
}

const ONE: u32 = 0x3F80_0000;
const INF: u32 = 0x7F80_0000;
const SNAN: u32 = 0x7FA0_0000;
const NEG: u32 = 0x8000_0000;

#[test]
fn round_to_nearest_max_magnitude_breaks_ties_away_from_zero() {
    // 1 + 2^-24 is a tie between 1.0 and 1 + 2^-23.
    let half_ulp = 0x3380_0000;
    assert_eq!(add(ONE, half_ulp, Rounding::Rne), (ONE, FLAG_NX));
    assert_eq!(add(ONE, half_ulp, Rounding::Rmm), (ONE + 1, FLAG_NX));
    assert_eq!(
        add(ONE | NEG, half_ulp | NEG, Rounding::Rmm),
        ((ONE + 1) | NEG, FLAG_NX)
    );
    // 2.5 and -2.5.
    assert_eq!(to_i32(0x4020_0000, Rounding::Rne), (2, FLAG_NX));
    assert_eq!(to_i32(0x4020_0000, Rounding::Rmm), (3, FLAG_NX));
    assert_eq!(to_i32(0xC020_0000, Rounding::Rmm), (-3i32 as u32, FLAG_NX));
    // 2^24 + 1 is a tie between 2^24 and 2^24 + 2.
    assert_eq!(from_u32(0x0100_0001, Rounding::Rne), (0x4B80_0000, FLAG_NX));
    assert_eq!(from_u32(0x0100_0001, Rounding::Rmm), (0x4B80_0001, FLAG_NX));
}

#[test]
fn float_to_integer_saturates_and_raises_invalid() {
    let rtz = Rounding::Rtz;
    assert_eq!(to_i32(0x4F00_0000, rtz), (0x7FFF_FFFF, FLAG_NV)); // 2^31
    assert_eq!(to_i32(0xCF00_0000, rtz), (0x8000_0000, 0)); // -2^31 is exact
    assert_eq!(to_i32(0xCF00_0001, rtz), (0x8000_0000, FLAG_NV));
    assert_eq!(to_i32(INF, rtz), (0x7FFF_FFFF, FLAG_NV));
    assert_eq!(to_i32(INF | NEG, rtz), (0x8000_0000, FLAG_NV));
    assert_eq!(to_i32(CANONICAL_NAN, rtz), (0x7FFF_FFFF, FLAG_NV));
    assert_eq!(to_u32(0x4F80_0000, rtz), (0xFFFF_FFFF, FLAG_NV)); // 2^32
    assert_eq!(to_u32(0x4F7F_FFFF, rtz), (0xFFFF_FF00, 0));
    assert_eq!(to_u32(ONE | NEG, rtz), (0, FLAG_NV));
    // -0.5 truncates to an exact-range zero: inexact, not invalid.
    assert_eq!(to_u32(0xBF00_0000, rtz), (0, FLAG_NX));
    assert_eq!(to_u32(0xBF00_0000, Rounding::Rdn), (0, FLAG_NV));
    assert_eq!(to_u32(CANONICAL_NAN | NEG, rtz), (0xFFFF_FFFF, FLAG_NV));
}

#[test]
fn nan_results_are_canonical_and_signaling_operands_raise_invalid() {
    let rne = Rounding::Rne;
    let payload_nan = 0xFFC1_2345;
    assert_eq!(add(payload_nan, ONE, rne), (CANONICAL_NAN, 0));
    assert_eq!(mul(SNAN, ONE, rne), (CANONICAL_NAN, FLAG_NV));
    assert_eq!(sqrt(ONE | NEG, rne), (CANONICAL_NAN, FLAG_NV));
    assert_eq!(sub(INF, INF, rne), (CANONICAL_NAN, FLAG_NV));
    assert_eq!(div(0, NEG, rne), (CANONICAL_NAN, FLAG_NV));
    assert_eq!(div(ONE, NEG, rne), (INF | NEG, FLAG_DZ));
    // Infinity times zero is invalid even with a quiet NaN addend.
    assert_eq!(fma(INF, 0, CANONICAL_NAN, rne), (CANONICAL_NAN, FLAG_NV));
    assert_eq!(fma(ONE, ONE, CANONICAL_NAN, rne), (CANONICAL_NAN, 0));
}

#[test]
fn min_max_compare_and_classify_follow_the_f_extension() {
    assert_eq!(min_max(0, NEG, false), (NEG, 0));
    assert_eq!(min_max(0, NEG, true), (0, 0));
    assert_eq!(min_max(CANONICAL_NAN, ONE, false), (ONE, 0));
    assert_eq!(min_max(ONE, SNAN, true), (ONE, FLAG_NV));
    assert_eq!(min_max(SNAN, CANONICAL_NAN, true), (CANONICAL_NAN, FLAG_NV));

    assert_eq!(compare(0, NEG, Compare::Eq), (1, 0));
    assert_eq!(compare(ONE, CANONICAL_NAN, Compare::Eq), (0, 0));
    assert_eq!(compare(ONE, SNAN, Compare::Eq), (0, FLAG_NV));
    assert_eq!(compare(ONE, CANONICAL_NAN, Compare::Lt), (0, FLAG_NV));
    assert_eq!(compare(ONE | NEG, ONE, Compare::Lt), (1, 0));
    assert_eq!(compare(ONE, ONE, Compare::Le), (1, 0));

    let classes = [
        (INF | NEG, 0),
        (ONE | NEG, 1),
        (NEG | 1, 2),
        (NEG, 3),
        (0, 4),
        (1, 5),
        (ONE, 6),
        (INF, 7),
        (SNAN, 8),
        (CANONICAL_NAN, 9),
    ];
    for (bits, class) in classes {
        assert_eq!(classify(bits), 1 << class, "{bits:#010x}");
    }
}

// ---- Instruction-level tests on a QingKe V4F core -------------------------

const RAM: u32 = 0x2000_0000;

fn v4f_with(program: &[u32]) -> (RiscV, crate::bus::SystemBus) {
    let mut bus = crate::bus::SystemBus::new();
    let mut flash = vec![0u8; 0x200];
    for (i, word) in program.iter().enumerate() {
        flash[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    bus.flash.data = flash;
    let mut cpu = RiscV::new_for(RiscVCoreProfile::QingkeV4F);
    cpu.mtvec = 0x100;
    (cpu, bus)
}

fn step(cpu: &mut RiscV, bus: &mut crate::bus::SystemBus) {
    cpu.step(bus, &[], &crate::SimulationConfig::default())
        .unwrap();
}

fn op_fp(funct7: u32, rs2: u32, rs1: u32, rm: u32, rd: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (rm << 12) | (rd << 7) | 0x53
}

fn fused(major: u32, rs3: u32, rs2: u32, rs1: u32, rd: u32) -> u32 {
    (rs3 << 27) | (rs2 << 20) | (rs1 << 15) | (7 << 12) | (rd << 7) | major
}

#[test]
fn fp_instructions_trap_as_illegal_while_mstatus_fs_is_off() {
    let fadd = op_fp(0x00, 2, 1, 7, 3);
    let (mut cpu, mut bus) = v4f_with(&[fadd]);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.mcause, 2);
    assert_eq!(cpu.mepc, 0);
    assert_eq!(cpu.mtval, fadd);
    assert_eq!(cpu.pc, 0x100);
    // fcsr is illegal too.
    assert_eq!(cpu.read_csr(0x003), None);
}

#[test]
fn a_core_without_an_fpu_rejects_rv32f_encodings() {
    let (_, mut bus) = v4f_with(&[op_fp(0x00, 2, 1, 7, 3)]);
    let mut cpu = RiscV::new_for(RiscVCoreProfile::QingkeV4);
    assert!(!cpu.write_csr(0x003, 0));
    cpu.write_csr(0x300, 0x7888);
    assert_eq!(cpu.mstatus & MSTATUS_FS, 0);
    assert!(cpu
        .step(&mut bus, &[], &crate::SimulationConfig::default())
        .is_err());
}

#[test]
fn arithmetic_instructions_use_frm_and_accumulate_fflags() {
    let program = [
        op_fp(0x00, 2, 1, 7, 3),  // fadd.s  f3, f1, f2, dyn
        op_fp(0x00, 2, 1, 0, 4),  // fadd.s  f4, f1, f2, rne
        op_fp(0x0C, 5, 1, 7, 6),  // fdiv.s  f6, f1, f5
        fused(0x43, 1, 1, 1, 7),  // fmadd.s  f7, f1, f1, f1 :  1*1+1
        fused(0x47, 1, 1, 1, 8),  // fmsub.s  f8 :              1*1-1
        fused(0x4B, 1, 1, 1, 9),  // fnmsub.s f9 :            -(1*1)+1
        fused(0x4F, 1, 1, 1, 10), // fnmadd.s f10:            -(1*1)-1
        op_fp(0x00, 2, 1, 5, 11), // fadd.s with reserved rm 5
    ];
    let (mut cpu, mut bus) = v4f_with(&program);
    assert!(cpu.write_csr(0x300, 0x2000)); // FS = Initial
    assert!(cpu.write_csr(0x002, 3)); // frm = RUP
    cpu.f[1] = ONE;
    cpu.f[2] = 0x3380_0000; // 2^-24
    cpu.f[5] = 0;
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.f[3], ONE + 1, "dynamic rounding takes frm (RUP)");
    assert_eq!(cpu.read_csr(0x001), Some(FLAG_NX));
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.f[4], ONE, "static RNE overrides frm");
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.f[6], INF);
    assert_eq!(cpu.read_csr(0x003), Some((3 << 5) | FLAG_DZ | FLAG_NX));
    for _ in 0..4 {
        step(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.f[7], 0x4000_0000);
    // An exact cancellation is -0 when rounding down, +0 otherwise (RUP here).
    assert_eq!(cpu.f[8], 0);
    assert_eq!(cpu.f[9], 0);
    assert_eq!(cpu.f[10], 0xC000_0000);
    assert_eq!(cpu.mstatus & MSTATUS_FS, MSTATUS_FS, "FS is Dirty");
    let pc = cpu.pc;
    step(&mut cpu, &mut bus);
    assert_eq!((cpu.mcause, cpu.mepc), (2, pc), "reserved rounding mode");
    assert_eq!(cpu.f[11], 0);
}

#[test]
fn moves_conversions_and_comparisons_cross_the_register_files() {
    let program = [
        op_fp(0x78, 0, 5, 0, 1),  // fmv.w.x  f1, x5
        op_fp(0x70, 0, 1, 0, 6),  // fmv.x.w  x6, f1
        op_fp(0x60, 0, 1, 1, 7),  // fcvt.w.s x7, f1, rtz
        op_fp(0x60, 1, 1, 1, 8),  // fcvt.wu.s x8, f1, rtz
        op_fp(0x68, 0, 7, 7, 2),  // fcvt.s.w f2, x7
        op_fp(0x68, 1, 9, 7, 3),  // fcvt.s.wu f3, x9
        op_fp(0x50, 2, 1, 1, 10), // flt.s  x10, f1, f2
        op_fp(0x50, 1, 2, 0, 11), // fle.s  x11, f2, f1
        op_fp(0x50, 2, 2, 2, 12), // feq.s  x12, f2, f2
        op_fp(0x10, 1, 2, 1, 4),  // fsgnjn.s f4, f2, f1
        op_fp(0x10, 1, 2, 2, 5),  // fsgnjx.s f5, f2, f1
        op_fp(0x14, 2, 1, 0, 13), // fmin.s f13, f1, f2
        op_fp(0x14, 2, 1, 1, 14), // fmax.s f14, f1, f2
        op_fp(0x2C, 0, 3, 7, 15), // fsqrt.s f15, f3
        op_fp(0x70, 0, 1, 1, 13), // fclass.s x13, f1
    ];
    let (mut cpu, mut bus) = v4f_with(&program);
    assert!(cpu.write_csr(0x300, 0x6000));
    cpu.x[5] = 0xC070_0000; // -3.75
    cpu.x[9] = 0xFFFF_FFFF;
    for _ in 0..program.len() {
        step(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.f[1], 0xC070_0000);
    assert_eq!(cpu.x[6], 0xC070_0000);
    assert_eq!(cpu.x[7], -3i32 as u32);
    assert_eq!(cpu.x[8], 0, "negative to unsigned saturates at 0");
    assert_eq!(cpu.f[2], 0xC040_0000, "-3.0");
    assert_eq!(cpu.f[3], 0x4F80_0000, "0xFFFFFFFF rounds to 2^32");
    assert_eq!(cpu.x[10], 1, "-3.75 < -3.0");
    assert_eq!(cpu.x[11], 0);
    assert_eq!(cpu.x[12], 1);
    assert_eq!(cpu.f[4], 0x4040_0000, "sign is the inverse of f1's");
    assert_eq!(cpu.f[5], 0x4040_0000, "sign is f2 xor f1");
    assert_eq!(cpu.f[13], 0xC070_0000);
    assert_eq!(cpu.f[14], 0xC040_0000);
    assert_eq!(cpu.f[15], 0x4780_0000, "sqrt(2^32) = 65536");
    assert_eq!(cpu.x[13], 1 << 1, "negative normal");
    assert_eq!(cpu.fcsr & 0x1F, FLAG_NV | FLAG_NX);
}

#[test]
fn loads_and_stores_move_raw_bits_in_both_encodings() {
    // flw f1, 8(x5); fsw f1, 12(x5); c.flw f8, 8(x9); c.fsw f8, 16(x9);
    // c.flwsp f2, 12(sp); c.fswsp f2, 20(sp)
    let flw = (8 << 20) | (5 << 15) | (2 << 12) | (1 << 7) | 0x07;
    let fsw = (1 << 20) | (5 << 15) | (2 << 12) | (12 << 7) | 0x27;
    let c_flw = 0x6000 | (1 << 10) | (1 << 7); // uimm 8, rs1' x9, rd' f8
    let c_fsw = 0xE000 | (2 << 10) | (1 << 7); // uimm 16
    let c_flwsp = 0x6002 | (2 << 7) | (3 << 4); // uimm 12, rd f2
    let c_fswsp = 0xE002 | (5 << 9) | (2 << 2); // uimm 20, rs2 f2
    let program = [flw, fsw, c_flw | (c_fsw << 16), c_flwsp | (c_fswsp << 16)];
    let (mut cpu, mut bus) = v4f_with(&program);
    assert!(cpu.write_csr(0x300, 0x6000));
    cpu.x[5] = RAM;
    cpu.x[9] = RAM;
    cpu.x[2] = RAM;
    bus.write_u32(u64::from(RAM) + 8, 0xDEAD_BEEF).unwrap();
    for _ in 0..6 {
        step(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.f[1], 0xDEAD_BEEF);
    assert_eq!(cpu.f[8], 0xDEAD_BEEF);
    assert_eq!(cpu.f[2], 0xDEAD_BEEF, "c.flwsp read the word fsw stored");
    for offset in [12, 16, 20] {
        assert_eq!(bus.read_u32(u64::from(RAM) + offset).unwrap(), 0xDEAD_BEEF);
    }
    assert_eq!(cpu.pc, 16);
}

#[test]
fn snapshots_carry_the_fp_state_only_on_an_fpu_core() {
    let mut cpu = RiscV::new_for(RiscVCoreProfile::QingkeV4F);
    cpu.f[7] = ONE;
    cpu.fcsr = 0x61;
    let json = cpu.snapshot();
    let (kind, blob) = cpu.runtime_snapshot().unwrap();

    let mut restored = RiscV::new_for(RiscVCoreProfile::QingkeV4F);
    restored.apply_snapshot(&json);
    assert_eq!((restored.f[7], restored.fcsr), (ONE, 0x61));
    let mut restored = RiscV::new_for(RiscVCoreProfile::QingkeV4F);
    restored.apply_runtime_snapshot(kind, &blob).unwrap();
    assert_eq!((restored.f[7], restored.fcsr), (ONE, 0x61));

    // A core without an FPU writes the previous layouts, and its blob still
    // loads on an FPU core with the FP state at reset.
    let plain = RiscV::new_for(RiscVCoreProfile::QingkeV4);
    let crate::snapshot::CpuSnapshot::RiscV(plain_json) = plain.snapshot() else {
        panic!("RiscV snapshot");
    };
    assert!(plain_json.fp.is_none());
    let (kind, plain_blob) = plain.runtime_snapshot().unwrap();
    assert_eq!(plain_blob.len() + 33 * 4, blob.len());
    restored.apply_runtime_snapshot(kind, &plain_blob).unwrap();
    assert_eq!((restored.f[7], restored.fcsr), (0, 0));
}
