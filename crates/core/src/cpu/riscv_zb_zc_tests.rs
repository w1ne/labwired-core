// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Zba/Zbb/Zbs, Zcb, Zcmp and the Espressif coprocessor CSRs on the
//! `EspressifHp` profile. Every encoding below was produced by ESP-IDF's
//! `riscv32-esp-elf-as -march=rv32imafc_zicsr_zba_zbb_zbs_zcb_zcmp`
//! (esp-16.1.0_20260609) and matches the words in the ESP32-S31
//! `button_led_test.elf` / `esp32s31_rev0_rom.elf` disassembly.

use super::*;
use crate::decoder::riscv::ZbOp;

const RAM: u32 = 0x2000_0000;

fn hp_with(insns: &[u32]) -> (RiscV, crate::bus::SystemBus) {
    let code: Vec<u8> = insns
        .iter()
        .flat_map(|&w| {
            if w & 3 == 3 {
                w.to_le_bytes().to_vec()
            } else {
                (w as u16).to_le_bytes().to_vec()
            }
        })
        .collect();
    let mut bus = crate::bus::SystemBus::new();
    let mut flash = vec![0u8; 0x200];
    flash[..code.len()].copy_from_slice(&code);
    bus.flash.data = flash;
    let mut cpu = RiscV::new_for(RiscVCoreProfile::EspressifHp);
    cpu.mtvec = 0x100;
    (cpu, bus)
}

fn step(cpu: &mut RiscV, bus: &mut crate::bus::SystemBus) -> SimResult<()> {
    cpu.step(bus, &[], &crate::SimulationConfig::default())
}

fn word(bus: &crate::bus::SystemBus, addr: u32) -> u32 {
    bus.read_u32(u64::from(addr)).unwrap()
}

/// Decode as the `EspressifHp` step path does.
fn decode_hp(w: u32) -> Instruction {
    match decode_rv32(w) {
        Instruction::Unknown(_) => decode_zb_zc(w).unwrap_or(Instruction::Unknown(w)),
        i => i,
    }
}

#[test]
fn bitmanip_encodings_decode_on_hp_and_stay_unknown_on_the_base_isa() {
    use ZbOp::*;
    #[rustfmt::skip]
    let reg: &[(u32, ZbOp, u8, u8, u8)] = &[
        (0x20b5a7b3, Sh1add, 15, 11, 11), (0x2124c933, Sh2add, 18, 9, 18),
        (0x20f66633, Sh3add, 12, 12, 15), (0x40f57533, Andn, 10, 10, 15),
        (0x4106e833, Orn, 16, 13, 16),    (0x40c5c533, Xnor, 10, 11, 12),
        (0x0a6446b3, Min, 13, 8, 6),      (0x0ac55633, Minu, 12, 10, 12),
        (0x0af767b3, Max, 15, 14, 15),    (0x0a977733, Maxu, 14, 14, 9),
        (0x60c59533, Rol, 10, 11, 12),    (0x60c5d533, Ror, 10, 11, 12),
        (0x48a898b3, Bclr, 17, 17, 10),   (0x28c01533, Bset, 10, 0, 12),
        (0x4887d733, Bext, 14, 15, 8),    (0x68c59533, Binv, 10, 11, 12),
        (0x08054933, ZextH, 18, 10, 0),
    ];
    for &(w, op, rd, rs1, rs2) in reg {
        assert_eq!(
            decode_hp(w),
            Instruction::Zb { op, rd, rs1, rs2 },
            "{w:08x}"
        );
        assert_eq!(decode_rv32(w), Instruction::Unknown(w), "{w:08x}");
    }
    #[rustfmt::skip]
    let imm: &[(u32, ZbOp, u8, u8, u8)] = &[
        (0x60855513, Ror, 10, 10, 8),   (0x60069793, Clz, 15, 13, 0),
        (0x60149693, Ctz, 13, 9, 1),    (0x60259593, Cpop, 11, 11, 2),
        (0x60459513, SextB, 10, 11, 4), (0x60561593, SextH, 11, 12, 5),
        (0x2875d513, OrcB, 10, 11, 7),  (0x69855513, Rev8, 10, 10, 24),
        (0x49e79793, Bclr, 15, 15, 30), (0x29579793, Bset, 15, 15, 21),
        (0x49855513, Bext, 10, 10, 24), (0x69e61913, Binv, 18, 12, 30),
    ];
    for &(w, op, rd, rs1, shamt) in imm {
        assert_eq!(
            decode_hp(w),
            Instruction::ZbImm {
                op,
                rd,
                rs1,
                imm: shamt
            },
            "{w:08x}"
        );
        // The base decoder used to read bclri/bexti/rori as SLLI/SRAI.
        assert_eq!(decode_rv32(w), Instruction::Unknown(w), "{w:08x}");
    }
}

#[test]
fn bitmanip_semantics() {
    use ZbOp::*;
    let a = 0x8000_00F0u32;
    let cases = [
        (Sh1add, a, 1, 0x0000_01E1),
        (Sh2add, 3, 4, 16),
        (Sh3add, 3, 4, 28),
        (Andn, 0xFF, 0x0F, 0xF0),
        (Orn, 0, 0xFFFF_FFF0, 0xF),
        (Xnor, 0xF0F0, 0xFF00, 0xFFFF_F00F),
        (Min, a, 1, a),
        (Minu, a, 1, 1),
        (Max, a, 1, 1),
        (Maxu, a, 1, a),
        (Rol, a, 4, 0x0000_0F08),
        (Ror, a, 36, 0x0800_000F),
        (Clz, 0, 0, 32),
        (Clz, 0x0001_0000, 0, 15),
        (Ctz, 0, 0, 32),
        (Ctz, a, 0, 4),
        (Cpop, a, 0, 5),
        (SextB, 0x80, 0, 0xFFFF_FF80),
        (SextH, 0x7FFF, 0, 0x7FFF),
        (SextH, 0x1_8000, 0, 0xFFFF_8000),
        (ZextH, 0xABCD_1234, 0, 0x1234),
        (OrcB, 0x0100_8000, 0, 0xFF00_FF00),
        (Rev8, 0x1122_3344, 0, 0x4433_2211),
        (Bclr, a, 31, 0xF0),
        (Bset, 0, 33, 2),
        (Binv, a, 4, 0x8000_00E0),
        (Bext, a, 31, 1),
        (Bext, a, 3, 0),
    ];
    for (op, x, y, want) in cases {
        assert_eq!(op.eval(x, y), want, "{op:?}({x:#x}, {y:#x})");
    }
}

#[test]
fn zcb_encodings_expand_to_base_and_zb_operations() {
    let zb = |op, rd| Instruction::ZbImm {
        op,
        rd,
        rs1: rd,
        imm: 0,
    };
    let cases = [
        (
            0x801c,
            Instruction::Lbu {
                rd: 15,
                rs1: 8,
                imm: 0,
            },
        ),
        (
            0x807c,
            Instruction::Lbu {
                rd: 15,
                rs1: 8,
                imm: 3,
            },
        ),
        (
            0x8528,
            Instruction::Lhu {
                rd: 10,
                rs1: 10,
                imm: 2,
            },
        ),
        (
            0x865c,
            Instruction::Lh {
                rd: 15,
                rs1: 12,
                imm: 0,
            },
        ),
        (
            0x867c,
            Instruction::Lh {
                rd: 15,
                rs1: 12,
                imm: 2,
            },
        ),
        (
            0x8b98,
            Instruction::Sb {
                rs1: 15,
                rs2: 14,
                imm: 0,
            },
        ),
        (
            0x885c,
            Instruction::Sb {
                rs1: 8,
                rs2: 15,
                imm: 1,
            },
        ),
        (
            0x8c30,
            Instruction::Sh {
                rs1: 8,
                rs2: 12,
                imm: 2,
            },
        ),
        (
            0x9de1,
            Instruction::Andi {
                rd: 11,
                rs1: 11,
                imm: 0xFF,
            },
        ),
        (0x9de5, zb(ZbOp::SextB, 11)),
        (0x9de9, zb(ZbOp::ZextH, 11)),
        (0x9fed, zb(ZbOp::SextH, 15)),
        (
            0x9ff5,
            Instruction::Xori {
                rd: 15,
                rs1: 15,
                imm: -1,
            },
        ),
        (
            0x9d5d,
            Instruction::Mul {
                rd: 10,
                rs1: 10,
                rs2: 15,
            },
        ),
    ];
    for (w, want) in cases {
        assert_eq!(decode_rv32(w), Instruction::Unknown(w), "{w:04x}");
        assert_eq!(decode_hp(w), want, "{w:04x}");
    }
    // c.zext.w is RV64-only; Zcb memory funct 100 is reserved.
    for w in [0x9df1, 0x9000] {
        assert_eq!(decode_hp(w), Instruction::Unknown(w), "{w:04x}");
    }
}

#[test]
fn zcmp_encodings_decode() {
    let cases = [
        (0xb87e, Instruction::CmPush { rlist: 7, spimm: 3 }), // {ra,s0-s2},-64
        (0xb842, Instruction::CmPush { rlist: 4, spimm: 0 }), // {ra},-16
        (
            0xb8fe,
            Instruction::CmPush {
                rlist: 15,
                spimm: 3,
            },
        ), // {ra,s0-s11},-112
        (
            0xba66,
            Instruction::CmPop {
                rlist: 6,
                spimm: 1,
                ret: false,
            },
        ), // {ra,s0-s1},32
        (
            0xbe52,
            Instruction::CmPop {
                rlist: 5,
                spimm: 0,
                ret: true,
            },
        ), // popret {ra,s0},16
        (0xbc86, Instruction::CmPopretz { rlist: 8, spimm: 1 }), // popretz {ra,s0-s3},48
        (0xac6a, Instruction::CmMva01s { r1s: 8, r2s: 18 }),
        (0xac26, Instruction::CmMvsa01 { r1s: 8, r2s: 9 }),
        (0xafba, Instruction::CmMvsa01 { r1s: 23, r2s: 22 }),
    ];
    for (w, want) in cases {
        assert_eq!(decode_rv32(w), Instruction::Unknown(w), "{w:04x}");
        assert_eq!(decode_hp(w), want, "{w:04x}");
    }
    // Reserved: rlist < 4, and cm.mvsa01 with r1s == r2s.
    for w in [0xb832, 0xac22] {
        assert_eq!(decode_hp(w), Instruction::Unknown(w), "{w:04x}");
    }
}

#[test]
fn cm_push_mv_pop_frame_layout() {
    // cm.push {ra,s0-s2},-64 ; cm.mvsa01 s0,s1 ; cm.mva01s s0,s2 ; cm.pop {ra,s0-s1},32
    let (mut cpu, mut bus) = hp_with(&[0xb87e, 0xac26, 0xac6a, 0xba66]);
    let sp = RAM + 0x100;
    cpu.x[2] = sp;
    cpu.x[1] = 0x1111;
    cpu.x[8] = 0x8888;
    cpu.x[9] = 0x9999;
    cpu.x[18] = 0x1818;
    cpu.x[10] = 0xA0;
    cpu.x[11] = 0xA1;
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[2], sp - 64);
    // Highest register number at the highest address, ra lowest (Zc spec).
    assert_eq!(
        [sp - 4, sp - 8, sp - 12, sp - 16].map(|a| word(&bus, a)),
        [0x1818, 0x9999, 0x8888, 0x1111]
    );
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!((cpu.x[8], cpu.x[9]), (0xA0, 0xA1));
    cpu.x[18] = 0x55;
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!((cpu.x[10], cpu.x[11]), (0xA0, 0x55));
    cpu.x[2] = sp - 32;
    for (a, v) in [(sp - 4, 0x91), (sp - 8, 0x81), (sp - 12, 0x11)] {
        bus.write_u32(u64::from(a), v).unwrap();
    }
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(
        (cpu.x[9], cpu.x[8], cpu.x[1], cpu.x[2]),
        (0x91, 0x81, 0x11, sp)
    );
    assert_eq!(cpu.pc, 8);
}

#[test]
fn cm_popretz_zeroes_a0_and_returns_through_ra() {
    let (mut cpu, mut bus) = hp_with(&[0xbc86]);
    let sp = RAM + 0x100;
    cpu.x[2] = sp - 48;
    cpu.x[10] = 0xDEAD;
    for (i, v) in [0x33u32, 0x32, 0x9, 0x8, 0x41].into_iter().enumerate() {
        bus.write_u32(u64::from(sp - 4 * (i as u32 + 1)), v)
            .unwrap();
    }
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(
        (cpu.x[19], cpu.x[18], cpu.x[9], cpu.x[8]),
        (0x33, 0x32, 0x9, 0x8)
    );
    assert_eq!((cpu.x[1], cpu.x[2], cpu.x[10]), (0x41, sp, 0));
    assert_eq!(cpu.pc, 0x40, "the return target clears bit 0");
}

#[test]
fn zcb_and_zb_execute_on_the_step_path() {
    // c.lbu a5,3(s0) ; c.sh a2,2(s0) ; c.not a5 ; c.mul a0,a5 ;
    // sh2add s2,s1,s2 ; bexti a0,a0,24
    let (mut cpu, mut bus) = hp_with(&[0x807c, 0x8c30, 0x9ff5, 0x9d5d, 0x2124c933, 0x49855513]);
    cpu.x[8] = RAM;
    bus.write_u32(u64::from(RAM), 0xAB00_0000).unwrap();
    cpu.x[12] = 0xBEEF_8001;
    cpu.x[10] = 3;
    cpu.x[9] = 5;
    cpu.x[18] = 1;
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[15], 0xAB);
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(word(&bus, RAM), 0x8001_0000);
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[15], !0xABu32);
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[10], 3u32.wrapping_mul(!0xAB));
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[18], 21);
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(cpu.x[10], (3u32.wrapping_mul(!0xAB) >> 24) & 1);
    assert_eq!(cpu.pc, 16);
}

#[test]
fn espressif_pie_opcodes_trap_illegal_without_side_effects() {
    // esp.vst.128.ip q0,a0,16 and esp.movx.r.sar a1 (rtos_save_pie_coproc).
    for op in [0x8311_009f_u32, 0x80c0_219b] {
        let (mut cpu, mut bus) = hp_with(&[op]);
        cpu.x[10] = RAM;
        cpu.x[11] = 7;
        step(&mut cpu, &mut bus).unwrap();
        assert_eq!((cpu.mcause, cpu.mepc, cpu.mtval, cpu.pc), (2, 0, op, 0x100));
        assert_eq!((cpu.x[10], cpu.x[11], word(&bus, RAM)), (RAM, 7, 0));
        assert_eq!(cpu.ext_ill, 0, "hart 0 reports no PIE reason");
    }
}

#[test]
fn unimplemented_opcodes_fail_closed() {
    // LOAD with reserved funct3 7: no extension claims it; simulation stops.
    let (mut cpu, mut bus) = hp_with(&[0x0000_7003]);
    assert!(step(&mut cpu, &mut bus).is_err());
    // Zb/Zcb/Zcmp words on a core without them stop the simulation.
    for w in [0x20b5_a7b3_u32, 0xb87e, 0x9d5d, 0x8311_009f] {
        let (_, mut bus) = hp_with(&[w]);
        let mut cpu = RiscV::new_for(RiscVCoreProfile::Esp32C3);
        assert!(step(&mut cpu, &mut bus).is_err(), "{w:08x}");
    }
}

#[test]
fn fpu_is_lazily_enabled_through_mstatus_fs_and_ext_ill() {
    // fadd.s fa0,fa0,fa1 ; csrrw a0,0x7f0,zero (ESP-IDF riscv/vectors.S)
    let fadd = 0x00b5_7553;
    let (mut cpu, mut bus) = hp_with(&[fadd, 0x7f00_1573]);
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!((cpu.mcause, cpu.mtval, cpu.ext_ill), (2, fadd, 1));
    cpu.pc = 4;
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!((cpu.x[10], cpu.ext_ill), (1, 0), "read-and-clear");
    // An fcsr access with FS Off reports the FPU reason too.
    assert!(cpu.csr_read_or_trap(0x003, 0x0030_25f3).is_none());
    assert_eq!(cpu.ext_ill, 1);
    // Enabled: the instruction retires and FS becomes Dirty.
    let (mut cpu, mut bus) = hp_with(&[fadd]);
    assert!(cpu.write_csr(0x300, 0x2000));
    cpu.f[10] = 0x3F80_0000;
    cpu.f[11] = 0x3F80_0000;
    step(&mut cpu, &mut bus).unwrap();
    assert_eq!(
        (cpu.f[10], cpu.mstatus & fpu::MSTATUS_FS),
        (0x4000_0000, 0x6000)
    );
}

#[test]
fn coprocessor_state_csrs_keep_lazy_context_switch_off() {
    let mut cpu = RiscV::new_for(RiscVCoreProfile::EspressifHp);
    // PIE: hart 0 has none, so the state reads Off after any write.
    assert!(cpu.write_csr(0x7F2, 1));
    assert_eq!(cpu.read_csr(0x7F2), Some(0));
    // HWLP: software sets Off/Initial/Clean; only hardware makes it Dirty.
    assert!(cpu.write_csr(0x7F1, 2));
    assert_eq!(cpu.read_csr(0x7F1), Some(2));
    assert!(cpu.write_csr(0x7F1, 3));
    assert_eq!(cpu.read_csr(0x7F1), Some(2));
    for (i, csr) in (0x7C6..=0x7CB).enumerate() {
        assert!(cpu.write_csr(csr, 0x100 + i as u32));
        assert_eq!(cpu.read_csr(csr), Some(0x100 + i as u32));
    }
    // The C3/C6 profile does not grow these CSRs.
    let c3 = RiscV::new_for(RiscVCoreProfile::Esp32C3);
    assert_eq!((c3.read_csr(0x7F0), c3.read_csr(0x7F2)), (None, None));
}

/// Every integer instruction in an `objdump -d` listing decodes on the
/// `EspressifHp` profile (RV32F words are decoded by the FPU at execute time;
/// `esp.*` words must trap). Run against the ESP32-S31 app and ROM with
/// `LABWIRED_S31_OBJDUMP=app.dis:rom.dis cargo test ... -- --ignored`.
#[test]
#[ignore = "needs LABWIRED_S31_OBJDUMP"]
fn objdump_listing_decodes_on_the_hp_profile() {
    let paths = std::env::var("LABWIRED_S31_OBJDUMP").expect("LABWIRED_S31_OBJDUMP");
    let (mut checked, mut missing) = (0usize, Vec::new());
    for path in paths.split(':') {
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let mut cols = line.split('\t');
            let (Some(addr), Some(enc), Some(mnem)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let enc = enc.trim();
            if !addr.trim_end().ends_with(':') || !(enc.len() == 4 || enc.len() == 8) {
                continue;
            }
            let Ok(w) = u32::from_str_radix(enc, 16) else {
                continue;
            };
            let m = mnem.trim();
            if (m.starts_with('f') && !m.starts_with("fence")) || m.starts_with("esp.") {
                assert!(!m.starts_with("esp.") || is_esp_coproc_opcode(w), "{line}");
                continue;
            }
            checked += 1;
            if matches!(decode_hp(w), Instruction::Unknown(_)) {
                missing.push(line.to_string());
            }
        }
    }
    println!(
        "checked {checked} instructions, {} undecoded",
        missing.len()
    );
    // What is left is padding and literal data, never an instruction.
    let data = [".word", ".short", ".insn", "unimp"];
    for l in &missing {
        assert!(data.iter().any(|d| l.contains(d)), "undecoded: {l}");
    }
}
