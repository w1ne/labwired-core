use super::*;
use crate::bus::CpuWritePolicy;
use crate::{DmaRequest, Machine, SimulationConfig};
use std::collections::HashMap;

struct MockBus {
    mem: HashMap<u64, u8>,
    config: SimulationConfig,
}

impl MockBus {
    fn new() -> Self {
        Self {
            mem: HashMap::new(),
            config: SimulationConfig::default(),
        }
    }
}

impl Bus for MockBus {
    fn read_u8(&self, addr: u64) -> SimResult<u8> {
        Ok(*self.mem.get(&addr).unwrap_or(&0))
    }
    fn write_u8(&mut self, addr: u64, value: u8) -> SimResult<()> {
        self.mem.insert(addr, value);
        Ok(())
    }
    fn tick_peripherals(&mut self) -> Vec<u32> {
        Vec::new()
    }
    fn execute_dma(&mut self, _requests: &[DmaRequest]) -> SimResult<()> {
        Ok(())
    }
    fn config(&self) -> &SimulationConfig {
        &self.config
    }
}

fn run_test_instr(cpu: &mut CortexM, bus: &mut MockBus, instr_bin: u32, is_32bit: bool) {
    let pc = cpu.pc;
    if is_32bit {
        bus.write_u16(pc as u64, (instr_bin >> 16) as u16).unwrap();
        bus.write_u16((pc + 2) as u64, (instr_bin & 0xFFFF) as u16)
            .unwrap();
    } else {
        bus.write_u16(pc as u64, instr_bin as u16).unwrap();
    }
    cpu.step_internal(bus, &[], &bus.config.clone()).unwrap();
}

/// A 16-bit data-processing instruction inside an IT block must NOT set
/// flags: its `setflags` is `!InITBlock()`.
///
/// Leaking them corrupts the CONDITION of every instruction still to run in
/// the same block, and the failure is invisible — the block simply does
/// less than the compiler intended.
///
/// Measured on real compiler output. `attachInterrupt` compiled to
///
/// ```text
///   cmp   r2, #1        ; Z=1, C=1  → LS true
///   itt   ls
///   orrls r2, r1        ; leaked Z=0 …
///   strls r2, [r3,#…]   ; … so LS was false here and the STORE VANISHED
/// ```
///
/// The register write never happened and the peripheral was never armed.
/// LSL and the arithmetic forms already carried this guard, with a note
/// citing an earlier H563/WBA52 regression; the logical and multiply forms
/// did not.
#[test]
fn armv7m_sixteen_bit_dp_does_not_set_flags_inside_an_it_block() {
    // ORR, the exact instruction that was measured, plus its siblings.
    // Each is `<op> r2, r1` in its 16-bit T1 encoding.
    for (name, encoding) in [
        ("orr", 0x430Au16),
        ("and", 0x400Au16),
        ("eor", 0x404Au16),
        ("bic", 0x438Au16),
        ("mul", 0x434Au16),
    ] {
        let mut bus = MockBus::new();
        let mut cpu = CortexM::new();
        cpu.pc = 0x1000;

        // Set Z=1 and C=1, the flags `cmp r2, #1` leaves when r2 == 1.
        cpu.write_reg(1, 1);
        cpu.write_reg(2, 1);
        run_test_instr(&mut cpu, &mut bus, 0x2A01, false); // cmp r2, #1
        assert!(((cpu.xpsr >> 30) & 1 == 1), "{name}: setup expects Z set");
        let carry_before = cpu.get_carry();

        // `itt ls` then the instruction under test.
        run_test_instr(&mut cpu, &mut bus, 0xBF9C, false);
        assert_ne!(cpu.it_state, 0, "{name}: IT block did not open");
        run_test_instr(&mut cpu, &mut bus, encoding as u32, false);

        assert!(
            ((cpu.xpsr >> 30) & 1 == 1),
            "{name} inside an IT block cleared Z — the next conditional \
                 instruction in the block would be skipped"
        );
        assert_eq!(
            cpu.get_carry(),
            carry_before,
            "{name} inside an IT block moved C"
        );
    }
}

/// ...and OUTSIDE an IT block the same encoding DOES set them. Without
/// this the guard could be a blanket "never set flags", which would break
/// every ordinary `orrs`.
#[test]
fn armv7m_sixteen_bit_dp_still_sets_flags_outside_an_it_block() {
    let mut bus = MockBus::new();
    let mut cpu = CortexM::new();
    cpu.pc = 0x1000;

    cpu.write_reg(1, 0);
    cpu.write_reg(2, 1);
    run_test_instr(&mut cpu, &mut bus, 0x2A01, false); // cmp r2, #1 → Z=1
    assert!((cpu.xpsr >> 30) & 1 == 1);

    // `ands r2, r1` with r1 = 0 → result 0 … Z stays set. Use ORR with a
    // non-zero result instead, which must CLEAR Z.
    cpu.write_reg(1, 4);
    run_test_instr(&mut cpu, &mut bus, 0x430A, false); // orrs r2, r1
    assert_eq!(cpu.read_reg(2), 5);
    assert!(
        (cpu.xpsr >> 30) & 1 != 1,
        "orrs outside an IT block must update Z"
    );
}

/// `MOV PC, Rm` is a branch (BXWritePC), not a register write.
///
/// rustc lowers a dense byte `match` to `ADR`/`ADD Rd, Rn, idx LSL #2`/
/// `MOV PC, Rd` over a table of 4-byte `B.W` entries. Advancing PC after
/// the write lands 2 bytes into the selected entry, so its second halfword
/// runs as a stray instruction and control falls through to the NEXT
/// entry — every match arm silently executes its successor's.
#[test]
fn armv7m_mov_to_pc_branches_instead_of_advancing() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x451A;
    cpu.r5 = 0x45B0; // a 4-aligned jump-table entry, as ADD LSL #2 produces
    run_test_instr(&mut cpu, &mut bus, 0x46AF, false); // MOV pc, r5
    assert_eq!(cpu.pc, 0x45B0, "MOV PC, Rm must branch to Rm exactly");

    // Thumb bit is the instruction-set selector, never part of the address.
    cpu.pc = 0x451A;
    cpu.r5 = 0x45B1;
    run_test_instr(&mut cpu, &mut bus, 0x46AF, false);
    assert_eq!(cpu.pc, 0x45B0, "MOV PC, Rm must clear the Thumb bit");
}

/// 16-bit `ADD Rdn, Rm` and `MOV Rd, Rm` read PC as the instruction address
/// plus 4 (ARMv7-M ARM A5.1.2 / A7.7.4 / A7.7.77), like every other Thumb
/// instruction that reads PC.
///
/// Measured on the FB200 stock firmware: its `sprintf` builds a callback as
/// `ldr r1, [pc, #20]; add r1, pc` (0x1d96: 0xffffffe5 + 0x1d9c = 0x1d81).
/// Reading the raw instruction address gave 0x1d7d, a `pop {r4, pc}` two
/// bytes short of the callback; the `blx` then popped a stack word into PC,
/// ran into DTCM and HardFaulted, so the Bluetooth bring-up never sent an
/// AT command.
#[test]
fn armv7m_add_and_mov_high_register_read_pc_plus_4() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1D98;
    cpu.r1 = 0xFFFF_FFE5;
    run_test_instr(&mut cpu, &mut bus, 0x4479, false); // ADD r1, pc
    assert_eq!(cpu.r1, 0x1D81, "ADD r1, pc reads PC as insn + 4");
    assert_eq!(cpu.pc, 0x1D9A);

    cpu.pc = 0x2000;
    run_test_instr(&mut cpu, &mut bus, 0x4678, false); // MOV r0, pc
    assert_eq!(cpu.r0, 0x2004, "MOV r0, pc reads PC as insn + 4");

    // ADD pc, r0: a branch to insn + 4 + r0 (Thumb bit cleared).
    cpu.pc = 0x3000;
    cpu.r0 = 0x11;
    run_test_instr(&mut cpu, &mut bus, 0x4487, false); // ADD pc, r0
    assert_eq!(cpu.pc, 0x3014, "ADD pc, r0 branches to insn + 4 + r0");
}

/// A non-PC destination keeps plain register-move semantics.
#[test]
fn armv7m_mov_reg_still_moves_and_advances_for_normal_registers() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x451A;
    cpu.r5 = 0x45B1;
    run_test_instr(&mut cpu, &mut bus, 0x462F, false); // MOV r7, r5
    assert_eq!(cpu.r7, 0x45B1);
    assert_eq!(cpu.pc, 0x451C, "a normal MOV advances one halfword");
}

#[test]
fn armv7m_ldrexb_strexb_supports_atomic_bool_compare_exchange() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r0 = 0x3000;
    cpu.r1 = 0xAA;
    bus.write_u8(0x3000, 0).unwrap();

    // LDREXB r1, [r0] and STREXB r2, r1, [r0], emitted by Rust's
    // AtomicBool::compare_exchange on thumbv7em-none-eabi.
    run_test_instr(&mut cpu, &mut bus, 0xE8D01F4F, true);
    assert_eq!(cpu.r1, 0, "LDREXB loads exactly one byte");
    cpu.r1 = 1;
    run_test_instr(&mut cpu, &mut bus, 0xE8C01F42, true);
    assert_eq!(bus.read_u8(0x3000).unwrap(), 1, "STREXB stores one byte");
    assert_eq!(cpu.r2, 0, "uncontended exclusive store succeeds");
}

#[test]
fn armv7m_strexb_fails_without_matching_unchanged_reservation() {
    for case in ["none", "address", "write"] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r0 = 0x3000;
        cpu.r1 = 1;
        bus.write_u8(0x3000, 0).unwrap();
        if case != "none" {
            run_test_instr(&mut cpu, &mut bus, 0xE8D03F4F, true); // ldrexb r3,[r0]
        }
        if case == "address" {
            cpu.r0 = 0x3001;
        } else if case == "write" {
            bus.write_u8(0x3000, 7).unwrap();
        }
        run_test_instr(&mut cpu, &mut bus, 0xE8C01F42, true);
        assert_eq!(cpu.r2, 1, "{case} invalidates exclusive store");
    }
}

/// LDAEXB opens the same exclusive monitor as LDREXB (Armv8-M ARM B9.2:
/// one local monitor per PE). pico-sdk's RP2350 `hw_claim_lock` is
///
/// ```text
///   ldaexb r1, [r3] ; movs r2, #1 ; cmp r1, #0 ; bne ; strexb r1, r2, [r3]
/// ```
///
/// LDAEXB used to load without a reservation, so the STREXB always reported
/// failure and arduino-pico on rp2350-zero spun in this loop before main.
#[test]
fn armv8m_ldaexb_reservation_serves_strexb_and_stlexb() {
    for (store, name) in [
        (0xE8C3_2F41u32, "strexb r1,r2,[r3]"),
        (0xE8C3_2FC1, "stlexb r1,r2,[r3]"),
    ] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r3 = 0x3000;
        cpu.r2 = 1;
        bus.write_u8(0x3000, 0).unwrap();
        run_test_instr(&mut cpu, &mut bus, 0xE8D3_1FCF, true); // ldaexb r1, [r3]
        assert_eq!(cpu.r1, 0, "LDAEXB loads one byte");
        run_test_instr(&mut cpu, &mut bus, store, true);
        assert_eq!(cpu.r1, 0, "{name} after LDAEXB must succeed");
        assert_eq!(bus.read_u8(0x3000).unwrap(), 1, "{name} stores the byte");
    }
}

/// Word exclusives share the one local monitor with the sub-word forms:
/// every pairing of LDREX/LDAEX with STREX/STLEX succeeds and stores.
#[test]
fn armv8m_word_load_exclusive_serves_strex_and_stlex() {
    let pairs = [
        (0xE8D0_1FEFu32, 0xE8C0_1FE2u32, "ldaex -> stlex"),
        (0xE8D0_1FEF, 0xE840_1200, "ldaex -> strex"),
        (0xE850_1F00, 0xE8C0_1FE2, "ldrex -> stlex"),
        (0xE850_1F00, 0xE840_1200, "ldrex -> strex"),
    ];
    for (load, store, name) in pairs {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r0 = 0x3000;
        bus.write_u32(0x3000, 0x1234_5678).unwrap();
        run_test_instr(&mut cpu, &mut bus, load, true); // r1 = [r0]
        assert_eq!(cpu.r1, 0x1234_5678, "{name}: load-exclusive reads the word");
        cpu.r1 = 0xCAFE_F00D;
        cpu.r2 = 0xFFFF_FFFF;
        run_test_instr(&mut cpu, &mut bus, store, true); // r2 = status
        assert_eq!(cpu.r2, 0, "{name}: store-exclusive must succeed");
        assert_eq!(bus.read_u32(0x3000).unwrap(), 0xCAFE_F00D, "{name}: stored");
    }
}

/// With no open reservation every store-exclusive form fails (Rd = 1) and
/// leaves memory untouched: the monitor is in Open Access state.
#[test]
fn armv8m_store_exclusive_without_load_exclusive_fails_for_all_forms() {
    let forms = [
        (0xE840_1200u32, "strex"),
        (0xE8C0_1F42, "strexb"),
        (0xE8C0_1F52, "strexh"),
        (0xE8C0_1FE2, "stlex"),
        (0xE8C0_1FC2, "stlexb"),
        (0xE8C0_1FD2, "stlexh"),
    ];
    for (store, name) in forms {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r0 = 0x3000;
        cpu.r1 = 0xA5A5_A5A5;
        cpu.r2 = 0;
        bus.write_u32(0x3000, 0).unwrap();
        run_test_instr(&mut cpu, &mut bus, store, true);
        assert_eq!(
            cpu.r2, 1,
            "{name} without a reservation must report failure"
        );
        assert_eq!(bus.read_u32(0x3000).unwrap(), 0, "{name} must not store");
    }
}

/// STLEXB/STLEXH with no open reservation fail and store nothing, like
/// STREXB/STREXH (the monitor is Open Access after reset).
#[test]
fn armv8m_stlexb_fails_without_reservation() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r3 = 0x3000;
    cpu.r2 = 1;
    bus.write_u8(0x3000, 0).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0xE8C3_2FC1, true); // stlexb r1, r2, [r3]
    assert_eq!(cpu.r1, 1, "no reservation: STLEXB reports failure");
    assert_eq!(bus.read_u8(0x3000).unwrap(), 0, "and does not store");
}

/// LDREXH/STREXH (ARMv7-M A7.7.54 / A7.7.169, T1). CODAL's reference
/// counter (`RefCounted::incr`, micro:bit V2) is the retry loop
///
/// ```text
///   ldrexh r3, [r4] ; adds r3, #2 ; strexh r2, r3, [r4] ; cmp r2, #0 ; bne
/// ```
///
/// Both halves used to fall into the load-acquire/store-release arms with an
/// unmatched size field (sz = 5) and retire as silent no-ops: r3 was never
/// loaded, memory never written, and r2 never written, so the `bne` spun
/// forever on whatever r2 held.
#[test]
fn armv7m_ldrexh_strexh_supports_halfword_atomic_increment() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r4 = 0x3000;
    cpu.r2 = 0xFFFF; // stale value the unfixed loop spun on
    cpu.r3 = 0x8000_311E;
    bus.write_u16(0x3000, 0x1235).unwrap();
    bus.write_u16(0x3002, 0xBEEF).unwrap();

    run_test_instr(&mut cpu, &mut bus, 0xE8D43F5F, true); // ldrexh r3,[r4]
    assert_eq!(cpu.r3, 0x1235, "LDREXH zero-extends exactly one halfword");
    cpu.r3 += 2;
    run_test_instr(&mut cpu, &mut bus, 0xE8C43F52, true); // strexh r2,r3,[r4]
    assert_eq!(cpu.r2, 0, "uncontended exclusive store succeeds");
    assert_eq!(
        bus.read_u16(0x3000).unwrap(),
        0x1237,
        "STREXH stores the halfword"
    );
    assert_eq!(
        bus.read_u16(0x3002).unwrap(),
        0xBEEF,
        "STREXH must not touch the neighbouring halfword"
    );
}

#[test]
fn armv7m_strexh_fails_without_matching_unchanged_reservation() {
    for case in ["none", "address", "write"] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r0 = 0x3000;
        cpu.r1 = 1;
        bus.write_u16(0x3000, 0).unwrap();
        if case != "none" {
            run_test_instr(&mut cpu, &mut bus, 0xE8D03F5F, true); // ldrexh r3,[r0]
        }
        if case == "address" {
            cpu.r0 = 0x3002;
        } else if case == "write" {
            bus.write_u16(0x3000, 7).unwrap();
        }
        run_test_instr(&mut cpu, &mut bus, 0xE8C01F52, true); // strexh r2,r1,[r0]
        assert_eq!(cpu.r2, 1, "{case} invalidates exclusive store");
    }
}

/// `if (x < 1.0f)` on -mfloat-abi=hard, verbatim from the micro:bit V2
/// CODAL base image (0x34e74):
///
/// ```text
///   vcmpe.f32 s15, s14 ; vmrs APSR_nzcv, fpscr ; bmi ...
/// ```
///
/// Each case checks the FPSCR result and the APSR flags the branch reads.
#[test]
fn vcmpe_f32_then_vmrs_apsr_nzcv_sets_branch_flags() {
    let nan = 0x7FC0_0000u32;
    let cases: [(&str, u32, u32, u32); 5] = [
        ("less", 0.5f32.to_bits(), 1.0f32.to_bits(), 0b1000),
        ("equal", 1.0f32.to_bits(), 1.0f32.to_bits(), 0b0110),
        ("greater", 2.0f32.to_bits(), 1.0f32.to_bits(), 0b0010),
        ("-0 == +0", (-0.0f32).to_bits(), 0.0f32.to_bits(), 0b0110),
        ("unordered", nan, 1.0f32.to_bits(), 0b0011),
    ];
    for (name, s15, s14, want) in cases {
        let (mut cpu, mut bus, _fp) = fp_core();
        cpu.pc = 0x2000;
        cpu.fpu_s[15] = s15;
        cpu.fpu_s[14] = s14;
        cpu.xpsr = 0x0100_0000 | (0b0101 << 28); // stale flags, Thumb bit
        run_test_instr(&mut cpu, &mut bus, 0xEEF47AC7, true); // vcmpe.f32 s15, s14
        assert_eq!(cpu.fpscr >> 28, want, "{name}: FPSCR.NZCV");
        assert_eq!(cpu.xpsr >> 28, 0b0101, "{name}: VCMP must not touch APSR");
        run_test_instr(&mut cpu, &mut bus, 0xEEF1FA10, true); // vmrs APSR_nzcv, fpscr
        assert_eq!(cpu.xpsr >> 28, want, "{name}: APSR.NZCV after VMRS");
        assert_eq!(
            cpu.xpsr & 0x0FFF_FFFF,
            0x0100_0000,
            "{name}: rest of xPSR kept"
        );
        assert_eq!(cpu.pc, 0x2008, "{name}: both are 32-bit instructions");
    }
}

#[test]
fn vcmp_f32_with_zero_and_fz_flushes_denormals() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.pc = 0x2000;
    cpu.fpu_s[15] = 0x0000_0001; // smallest positive denormal
    run_test_instr(&mut cpu, &mut bus, 0xEEF57A40, true); // vcmp.f32 s15, #0.0
    assert_eq!(cpu.fpscr >> 28, 0b0010, "denormal > 0 without FZ");

    cpu.fpscr |= crate::cpu::cortex_m::FPSCR_FZ;
    run_test_instr(&mut cpu, &mut bus, 0xEEF57AC0, true); // vcmpe.f32 s15, #0.0
    assert_eq!(cpu.fpscr >> 28, 0b0110, "FZ flushes the denormal to +0");
}

#[test]
fn vmsr_vmrs_round_trip_fpscr() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.pc = 0x2000;
    cpu.r0 = 0xFFFF_FFFF;
    run_test_instr(&mut cpu, &mut bus, 0xEEE10A10, true); // vmsr fpscr, r0
    assert_eq!(
        cpu.fpscr,
        crate::cpu::cortex_m::FPSCR_WRITABLE_MASK,
        "RES0 bits read as zero"
    );
    run_test_instr(&mut cpu, &mut bus, 0xEEF11A10, true); // vmrs r1, fpscr
    assert_eq!(cpu.r1, crate::cpu::cortex_m::FPSCR_WRITABLE_MASK);
}

/// VABS/VNEG/VSQRT/VNMUL.F32 — all present in the micro:bit V2 CODAL base
/// image (6 / 17 / 5 / 6 sites) and none decoded before, so each raised
/// UNDEFINSTR the first time its path ran.
#[test]
fn vfp_unary_ops_and_vnmul_f32() {
    let nan = 0x7F80_0001u32; // signalling NaN, payload 1
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.pc = 0x2000;
    cpu.fpu_s[0] = (-2.5f32).to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEB00AC0, true); // vabs.f32 s0, s0
    assert_eq!(f32::from_bits(cpu.fpu_s[0]), 2.5);
    cpu.fpu_s[1] = (-2.5f32).to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEB10A60, true); // vneg.f32 s0, s1
    assert_eq!(f32::from_bits(cpu.fpu_s[0]), 2.5, "vneg of -2.5");
    cpu.fpu_s[1] = nan;
    run_test_instr(&mut cpu, &mut bus, 0xEEB10A60, true); // vneg.f32 s0, s1
    assert_eq!(
        cpu.fpu_s[0],
        nan | 0x8000_0000,
        "VNEG flips the sign, never quiets"
    );

    cpu.fpu_s[2] = 2.0f32.to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEF10AC1, true); // vsqrt.f32 s1, s2
    assert_eq!(f32::from_bits(cpu.fpu_s[1]), 2.0f32.sqrt());
    cpu.fpu_s[2] = (-1.0f32).to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEF10AC1, true); // vsqrt.f32 s1, s2
    assert_eq!(
        cpu.fpu_s[1], 0x7FC0_0000,
        "sqrt of a negative is the default NaN"
    );
    cpu.fpu_s[2] = (-0.0f32).to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEF10AC1, true); // vsqrt.f32 s1, s2
    assert_eq!(cpu.fpu_s[1], 0x8000_0000, "sqrt(-0) = -0");

    cpu.fpu_s[4] = 3.0f32.to_bits();
    cpu.fpu_s[5] = 0.5f32.to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEE627A42, true); // vnmul.f32 s15, s4, s4
    assert_eq!(f32::from_bits(cpu.fpu_s[15]), -9.0);
    run_test_instr(&mut cpu, &mut bus, 0xEE627A62, true); // vnmul.f32 s15, s4, s5
    assert_eq!(f32::from_bits(cpu.fpu_s[15]), -1.5);
    assert_eq!(cpu.pc, 0x2000 + 4 * 8);
}

/// ADR.W T2 (`SUBW Rd, PC, #imm12`) is `Align(PC, 4) - imm12`. It was
/// decoded as the ADD form, so a return address built with
/// `subw lr, pc, #9` came out 18 bytes high (0x1131 instead of 0x111F at
/// 0x1126) and pointed into the middle of a 32-bit instruction.
#[test]
fn adr_w_t2_subtracts_from_aligned_pc() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1126;
    run_test_instr(&mut cpu, &mut bus, 0xF2AF0E09, true); // subw lr, pc, #9
    assert_eq!(cpu.lr, 0x111F, "Align(0x112A, 4) - 9");
    assert_eq!(cpu.pc, 0x112A);

    // The ADD form (ADR.W T3), also at an address that is not word aligned
    // (a different one: the decode cache is keyed by PC).
    cpu.pc = 0x2126;
    run_test_instr(&mut cpu, &mut bus, 0xF20F0E09, true); // addw lr, pc, #9
    assert_eq!(cpu.lr, 0x2131, "Align(0x212A, 4) + 9");
}

#[test]
fn exception_entry_clears_byte_exclusive_reservation() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.exclusive_subword = Some((0x3000, crate::cpu::cortex_m::AccessWidth::Byte, 0));
    bus.write_u16(0x1000, 0xBF00).unwrap();
    bus.write_u32(16 * 4, 0x5001).unwrap();
    cpu.set_exception_pending(16);
    let cfg = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.exclusive_subword, None);
}

#[test]
fn cortex_m4_qadd16_and_usat_encode_clamped_coolant_byte() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r0 = 40;
    cpu.r1 = 90;

    // Emitted for i16::saturating_add(40).clamp(0, 255) as u8.
    run_test_instr(&mut cpu, &mut bus, 0xFA91F010, true); // qadd16 r0,r1,r0
    assert_eq!(cpu.r0 & 0xffff, 130);
    run_test_instr(&mut cpu, &mut bus, 0xF3800008, true); // usat r0,#8,r0
    assert_eq!(cpu.r0, 130);
}

#[test]
fn cortex_m4_ssat_saturates_signed_values_and_sets_q() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // ssat r0, #7, r3 saturates to 7 signed bits, range -64..63.
    cpu.pc = 0x2200;
    cpu.r3 = 40;
    run_test_instr(&mut cpu, &mut bus, 0xF3030006, true);
    assert_eq!(cpu.r0, 40);
    assert_eq!(cpu.xpsr & (1 << 27), 0, "no saturation means Q stays clear");

    // 100 clamps to 63 and sets Q.
    cpu.pc = 0x2204;
    cpu.r3 = 100;
    run_test_instr(&mut cpu, &mut bus, 0xF3030006, true);
    assert_eq!(cpu.r0, 63);
    assert_ne!(cpu.xpsr & (1 << 27), 0, "clamping sets Q");

    // -200 clamps to -64.
    cpu.pc = 0x2208;
    cpu.r3 = (-200i32) as u32;
    run_test_instr(&mut cpu, &mut bus, 0xF3030006, true);
    assert_eq!(cpu.r0 as i32, -64);

    // LSL #4 then saturate: 100 << 4 = 1600 -> 63 in r1 (h2 bits 14-12 = 1).
    cpu.pc = 0x220C;
    cpu.r3 = 100;
    run_test_instr(&mut cpu, &mut bus, 0xF3031106, true);
    assert_eq!(cpu.r1, 63);
}

#[test]
fn cps_faultmask_set_clear_and_mask() {
    // CPSID f (0xB671) sets FAULTMASK; CPSIE f (0xB661) clears it. Zephyr's
    // fault handler toggles FAULTMASK; an unmodelled CPS-f decoded as Unknown
    // and the fault path ("ESF could not be retrieved") failed.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    // Sequential PCs so the decode cache doesn't reuse the first opcode.
    cpu.pc = 0x1000;
    run_test_instr(&mut cpu, &mut bus, 0xB671, false); // CPSID f @0x1000
    assert!(cpu.faultmask, "CPSID f sets FAULTMASK");
    run_test_instr(&mut cpu, &mut bus, 0xB661, false); // CPSIE f @0x1002
    assert!(!cpu.faultmask, "CPSIE f clears FAULTMASK");

    // FAULTMASK masks a normal IRQ but NOT NMI (exception 2).
    cpu.pc = 0x2000;
    cpu.sp = 0x2000_0040;
    cpu.faultmask = true;
    bus.write_u16(0x2000, 0xBF00).unwrap(); // NOP
    bus.write_u32(0x40, 0x0000_5000 | 1).unwrap(); // exc 16 vector
    cpu.set_exception_pending(16);
    let cfg = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, 0x2002, "FAULTMASK must mask the IRQ; the NOP runs");

    // NMI (exception 2) still preempts under FAULTMASK.
    cpu.pc = 0x3000;
    bus.write_u32(0x08, 0x0000_6000 | 1).unwrap(); // exc 2 (NMI) vector
    cpu.set_exception_pending(2);
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, 0x6000, "NMI is never masked by FAULTMASK");
}

#[test]
fn basepri_masks_equal_or_lower_priority_exceptions() {
    // A non-zero BASEPRI masks any exception whose priority value is >=
    // BASEPRI. Zephyr raises BASEPRI to guard scheduler critical sections; an
    // unmodelled BASEPRI let the timer IRQ fire inside them and corrupt state.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x2000_0040;
    bus.write_u16(0x1000, 0xBF00).unwrap(); // NOP at 0x1000
                                            // Exception 16 (IRQ 0). With no NVIC wired, its priority reads 0xFF.
    let handler = 0x0000_5000u32;
    bus.write_u32(0x40, handler | 1).unwrap(); // VTOR=0 → vector[16] at 0x40
    cpu.set_exception_pending(16);

    let cfg = bus.config.clone();
    // BASEPRI=0x80 masks priority 0xFF (>= 0x80): the NOP runs, no vectoring.
    cpu.basepri = 0x80;
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(
        cpu.pc, 0x1002,
        "BASEPRI must mask exc 16; the NOP should run"
    );

    // Clearing BASEPRI lets the still-pending exception through.
    cpu.basepri = 0;
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(
        cpu.pc,
        handler & !1,
        "with BASEPRI=0 the pending exception is taken"
    );
}

#[test]
fn aircr_priority_group_uses_only_group_bits_for_preemption_and_basepri() {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let mut cpu = CortexM::new();
    cpu.priority_group.store(5, Ordering::Relaxed);

    // PRIGROUP=5 assigns [7:6] to group priority and [5:0] to subpriority.
    assert_eq!(cpu.group_priority(0x80), 0x80);
    assert_eq!(cpu.group_priority(0x9F), 0x80);
    assert_eq!(cpu.group_priority(0xC0), 0xC0);

    // Priority boosting is qualified by the same group split: BASEPRI=0x80
    // masks a priority in that group even when its subpriority bits differ.
    cpu.basepri = 0x80;
    assert!(cpu.masked_by_basepri(0x9F));
    assert!(!cpu.masked_by_basepri(0x7F));

    // On ARMv6-M and ARMv8-M Baseline, PRIGROUP is reserved and all
    // implemented priority bits are group priority.
    let faults = Arc::new(crate::peripherals::scb::ScbFaultState::default());
    faults.armv6m.store(true, Ordering::Relaxed);
    faults
        .priority_group_supported
        .store(false, Ordering::Relaxed);
    cpu.set_shared_faults(faults);
    assert_eq!(cpu.group_priority(0x9F), 0x9F);
}

#[test]
fn mrs_ipsr_reads_active_exception() {
    // `mrs Rd, IPSR` (sysm = 5) must return the current exception number,
    // not 0. Zephyr's _isr_wrapper computes the IRQ line as `IPSR - 16` to
    // index the software ISR table; an IPSR of 0 made the index -16, so it
    // `blx`-ed a garbage handler and executed rodata as code. Bare-metal and
    // FreeRTOS firmware never hit this because they don't dispatch ISRs by
    // reading IPSR.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.active_exception = 33; // e.g. an IRQ exception (16 + IRQ 17)

    // mrs r3, IPSR = 0xF3EF 8305
    run_test_instr(&mut cpu, &mut bus, 0xF3EF8305, true);

    assert_eq!(cpu.r3, 33, "MRS IPSR must read the active exception number");
}

#[test]
fn ldr_to_pc_register_offset_branches_to_target() {
    // `ldr.w pc, [r3, r0, lsl #2]` = 0xF853 0xF020 is GCC's switch
    // jump-table idiom. It must branch to the loaded value, not loaded+4:
    // the load-to-PC path was leaving pc_increment at 4, so PC landed one
    // instruction past the real target. That corrupted control flow into
    // Zephyr's onoff state machine (process_event's EVT_START dispatch),
    // tripping `__ASSERT(state == ONOFF_STATE_OFF)` and hanging boot.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r3 = 0x2000; // jump-table base
    cpu.r0 = 2; // case index
                // [0x2000 + (2 << 2)] = [0x2008] holds the (thumb) target 0x5001.
    bus.write_u32(0x2008, 0x5001).unwrap();

    run_test_instr(&mut cpu, &mut bus, 0xF853F020, true);

    assert_eq!(
        cpu.pc, 0x5000,
        "ldr.w pc,[rn,rm,lsl#n] must branch to the loaded target (thumb bit \
             cleared), not target+4"
    );
}

#[test]
fn test_arm_dataproc_complex() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // Test CLZ
    cpu.r1 = 0x0000FFFF;
    // Instruction::Clz { rd: 0, rm: 1 }
    // Encoding for CLZ R0, R1 is 0xFAB1 F081
    run_test_instr(&mut cpu, &mut bus, 0xFAB1F081, true);
    assert_eq!(cpu.r0, 16);

    // Test RBIT
    cpu.r1 = 0x00000001;
    // RBIT R0, R1 is 0xFA91 F0A1
    run_test_instr(&mut cpu, &mut bus, 0xFA91F0A1, true);
    assert_eq!(cpu.r0, 0x80000000);

    // Test UDIV
    cpu.r1 = 100;
    cpu.r2 = 10;
    // UDIV R0, R1, R2 is 0xFBB1 F0F2
    run_test_instr(&mut cpu, &mut bus, 0xFBB1F0F2, true);
    assert_eq!(cpu.r0, 10);
}

#[test]
fn test_svc_pends_and_takes_svcall_exception() {
    // Zephyr's fatal path, irq_offload, and userspace syscalls all execute
    // `svc`. Without taking the SVCall exception the PC sticks on the
    // instruction forever (ztest hangs). Executing SVC must pend SVCall
    // (exception 11) and the next step must vector to its handler with a
    // standard 8-word exception frame.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x2000_0040;

    // VTOR defaults to 0, so the SVCall vector (exc 11) is at 11*4 = 0x2C.
    let handler = 0x0000_5000u32;
    bus.write_u32(0x2C, handler | 1).unwrap(); // thumb bit set

    // SVC #2 at 0x1000.
    bus.write_u16(0x1000, 0xDF02).unwrap();

    let cfg = bus.config.clone();
    // 1st step executes SVC: pends SVCall, advances PC past the 16-bit instr.
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, 0x1002, "SVC should advance PC past the instruction");

    // 2nd step takes the exception: vector to the handler, stack the frame.
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, handler & !1, "should vector to the SVCall handler");
    assert_eq!(
        cpu.sp,
        0x2000_0040 - 32,
        "should push an 8-word exception frame"
    );
    assert_eq!(cpu.active_exception, 11, "SVCall is exception 11");
    // Stacked return address (frame + 24) is the instruction after the SVC.
    assert_eq!(bus.read_u32(cpu.sp as u64 + 24).unwrap(), 0x1002);
}

#[test]
fn test_strd_predec_writeback() {
    // e96d ce04 → strd ip, lr, [sp, #-16]!  (P=1, U=0, W=1).
    // libgcc __aeabi_uldivmod prologue used by the mbedTLS bignum/RSA
    // path: it stores ip,lr below SP and updates SP. Ignoring writeback
    // left SP stale so the matching `ldr lr,[sp,#4]` read a garbage
    // return address and the RSA verify wild-jumped.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x2000_0040;
    cpu.r12 = 0xAABB_CCDD;
    cpu.lr = 0x0800_5755;

    run_test_instr(&mut cpu, &mut bus, 0xE96DCE04, true);

    // SP updated to SP-16.
    assert_eq!(cpu.sp, 0x2000_0030);
    // Doubleword stored at the new SP.
    assert_eq!(bus.read_u32(0x2000_0030).unwrap(), 0xAABB_CCDD);
    assert_eq!(bus.read_u32(0x2000_0034).unwrap(), 0x0800_5755);
}

#[test]
fn test_ldrd_postindex_writeback() {
    // e8f1 2304 → ldrd r2, r3, [r1], #16  (P=0, U=1, W=1).
    // Post-indexed: load from [r1], then r1 += 16.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.set_register(1, 0x2000_0080);
    bus.write_u32(0x2000_0080, 0x1122_3344).unwrap();
    bus.write_u32(0x2000_0084, 0x5566_7788).unwrap();

    run_test_instr(&mut cpu, &mut bus, 0xE8F12304, true);

    assert_eq!(cpu.get_register(2), 0x1122_3344);
    assert_eq!(cpu.get_register(3), 0x5566_7788);
    // Base updated by +16 after the access.
    assert_eq!(cpu.get_register(1), 0x2000_0090);
}

#[test]
fn test_ldrd_offset_no_writeback() {
    // e9d1 0702 → ldrd r0, r7, [r1, #8]  (P=1, U=1, W=0): base unchanged.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.set_register(1, 0x2000_0100);
    bus.write_u32(0x2000_0108, 0xDEAD_BEEF).unwrap();
    bus.write_u32(0x2000_010C, 0xFEED_FACE).unwrap();

    run_test_instr(&mut cpu, &mut bus, 0xE9D10702, true);

    assert_eq!(cpu.get_register(0), 0xDEAD_BEEF);
    assert_eq!(cpu.get_register(7), 0xFEED_FACE);
    // Offset form: base register must be unchanged.
    assert_eq!(cpu.get_register(1), 0x2000_0100);
}

/// LDRD (literal) reads from Align(PC, 4) with PC = instruction + 4, as
/// `vldr_literal_uses_align_pc_plus_4` pins for VLDR. GCC emits it for 64-bit
/// constants (soft-float doubles, `uint64_t` literals); it used the bare
/// instruction address.
#[test]
fn test_ldrd_literal_base_is_aligned_pc_plus_4() {
    for (at, pool) in [(0x1000u32, 0x1014u64), (0x1002, 0x1014)] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = at;
        // Align(at + 4, 4) + 16.
        bus.write_u32(pool, 0x1122_3344).unwrap();
        bus.write_u32(pool + 4, 0x5566_7788).unwrap();
        // e9df 0104 → ldrd r0, r1, [pc, #16] (encoding checked with arm-none-eabi-as)
        run_test_instr(&mut cpu, &mut bus, 0xE9DF0104, true);
        assert_eq!(cpu.get_register(0), 0x1122_3344, "ldrd at 0x{at:x}");
        assert_eq!(cpu.get_register(1), 0x5566_7788, "ldrd at 0x{at:x}");
    }
}

// Helpers for flag inspection in arithmetic tests.
const C_BIT: u32 = 1 << 29;
const V_BIT: u32 = 1 << 28;
const Z_BIT: u32 = 1 << 30;
const N_BIT: u32 = 1 << 31;

#[test]
fn test_dataproc32_adc_carry_in() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // ADCS R3, R4, R5 with carry-in set: 1 + 1 + 1 = 3
    cpu.r4 = 1;
    cpu.r5 = 1;
    cpu.xpsr |= C_BIT; // carry-in = 1
    run_test_instr(&mut cpu, &mut bus, 0xEB540305, true);
    assert_eq!(cpu.r3, 3);
    assert_eq!(cpu.xpsr & C_BIT, 0); // no carry-out
}

#[test]
fn test_dataproc32_add_sets_carry_and_overflow() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // ADDS R2, R0, R1 : 0xFFFF_FFFF + 1 = 0, carry set, zero set
    cpu.r0 = 0xFFFF_FFFF;
    cpu.r1 = 1;
    run_test_instr(&mut cpu, &mut bus, 0xEB100201, true);
    assert_eq!(cpu.r2, 0);
    assert_ne!(cpu.xpsr & C_BIT, 0);
    assert_ne!(cpu.xpsr & Z_BIT, 0);
    assert_eq!(cpu.xpsr & V_BIT, 0);

    // ADDS overflow: 0x7FFF_FFFF + 1 = 0x8000_0000, V set, N set, C clear
    cpu.pc = 0x1000;
    cpu.r0 = 0x7FFF_FFFF;
    cpu.r1 = 1;
    run_test_instr(&mut cpu, &mut bus, 0xEB100201, true);
    assert_eq!(cpu.r2, 0x8000_0000);
    assert_ne!(cpu.xpsr & V_BIT, 0);
    assert_ne!(cpu.xpsr & N_BIT, 0);
    assert_eq!(cpu.xpsr & C_BIT, 0);
}

#[test]
fn test_simd_uadd8_sel_strlen_kernel() {
    // Reproduces newlib's optimised strlen inner loop, which was silently
    // NOP'd before UADD8/SEL were modelled (C strings measured as garbage).
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // Word bytes (LE lanes): [0x41 'A', 0x42 'B', 0x43 'C', 0x00 terminator]
    cpu.r2 = 0x0043_4241;
    cpu.r12 = 0xFFFF_FFFF; // ip = ~0
    cpu.r4 = 0;

    // UADD8 r2, r2, ip : GE[i] = (byte + 0xFF >= 0x100) = (byte != 0)
    run_test_instr(&mut cpu, &mut bus, 0xFA82_F24C, true);
    assert_eq!(cpu.get_ge(), 0b0111, "GE must flag the three nonzero bytes");

    // SEL r2, r4, ip : GE-set lanes take r4 (0x00), clear lanes take ip (0xFF).
    // Placed at the next PC (0x1004) so we don't overwrite a prefetched word.
    assert_eq!(cpu.pc, 0x1004);
    run_test_instr(&mut cpu, &mut bus, 0xFAA4_F28C, true);
    assert_eq!(
        cpu.r2, 0xFF00_0000,
        "only the null lane (byte 3) becomes 0xFF"
    );
}

#[test]
fn test_simd_usub8_ssub8_ge() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    // USUB8 r1, r2, r3 : GE[i] = (Rn.byte >= Rm.byte), result = wrapping diff
    cpu.r2 = 0x10_05_80_00;
    cpu.r3 = 0x08_05_7F_01;
    run_test_instr(&mut cpu, &mut bus, 0xFAC2_F143, true);
    // lanes: 0x00-0x01=0xFF(borrow,GE0), 0x80-0x7F=0x01(GE1), 0x05-0x05=0(GE1), 0x10-0x08=0x08(GE1)
    assert_eq!(cpu.r1, 0x08_00_01_FF);
    assert_eq!(cpu.get_ge(), 0b1110);
}

// The exact instruction LLVM emits for `u16::saturating_add` on thumbv7em,
// driven with the operands the ILI9341 lab firmware actually had in flight.
//
// Undecoded, this was a 4-byte skip that left Rd holding a stale operand, so
// `x.saturating_add(w - 1)` silently evaluated to `w - 1`: the firmware asked
// an ILI9341 for a window ending at column `w-1` instead of `x+w-1` and
// painted one row of a fourteen-row band. Nothing faulted.
#[test]
fn test_uqadd16_is_a_real_saturating_add_not_a_skip() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // UQADD16 r0, r2, r0  (0xFA92 F050) — the encoding from the lab ELF.
    // r2 = x = 48 (row origin), r0 = h - 1 = 13.
    cpu.r2 = 48;
    cpu.r0 = 13;
    run_test_instr(&mut cpu, &mut bus, 0xFA92_F050, true);
    assert_eq!(
        cpu.r0, 61,
        "the window's last row is origin + height - 1, not height - 1"
    );

    // Saturation is per lane and clamps at 0xFFFF; the upper halfword is an
    // independent lane, never a carry target for the lower one.
    cpu.pc = 0x1004;
    cpu.r2 = 0x0001_FF00;
    cpu.r0 = 0x0002_0200;
    run_test_instr(&mut cpu, &mut bus, 0xFA92_F050, true);
    assert_eq!(
        cpu.r0, 0x0003_FFFF,
        "low lane saturates at 0xFFFF without carrying into the high lane"
    );
}

#[test]
fn test_parallel_halfword_add_sub_variants() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // UQSUB16 r0, r2, r1 (0xFAD2 F051): unsigned saturating, floors at 0.
    cpu.r2 = 0x0005_0010;
    cpu.r1 = 0x0009_0003;
    run_test_instr(&mut cpu, &mut bus, 0xFAD2_F051, true);
    assert_eq!(cpu.r0, 0x0000_000D, "5-9 floors at 0; 0x10-3 = 0x0D");

    // UADD16 r0, r2, r1 (0xFA92 F041): wrapping, and GE carries per lane.
    cpu.pc = 0x1004;
    cpu.r2 = 0xFFFF_0001;
    cpu.r1 = 0x0001_0002;
    run_test_instr(&mut cpu, &mut bus, 0xFA92_F041, true);
    assert_eq!(
        cpu.r0, 0x0000_0003,
        "upper lane wraps rather than saturating"
    );
    assert_eq!(cpu.get_ge(), 0b1100, "only the wrapping lane carried out");

    // QADD16 r0, r2, r1 (0xFA92 F011): SIGNED saturation, clamps at i16::MAX.
    cpu.pc = 0x1008;
    cpu.r2 = 0x0000_7FFF;
    cpu.r1 = 0x0000_0001;
    run_test_instr(&mut cpu, &mut bus, 0xFA92_F011, true);
    assert_eq!(cpu.r0, 0x0000_7FFF, "signed saturation stops at 0x7FFF");

    // SSUB16 r0, r2, r1 (0xFAD2 F001): signed wrapping; GE = lane >= 0.
    cpu.pc = 0x100C;
    cpu.r2 = 0x0005_0001;
    cpu.r1 = 0x0002_0004;
    run_test_instr(&mut cpu, &mut bus, 0xFAD2_F001, true);
    assert_eq!(cpu.r0, 0x0003_FFFD, "1-4 = -3 in the low lane");
    assert_eq!(cpu.get_ge(), 0b1100, "only the non-negative lane sets GE");
}

#[test]
fn test_dataproc32_multiword_carry_chain() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // 64-bit add: (R1:R0) + (R4:R3) where low words overflow.
    // low: ADDS R2, R0, R1 -> R0=0xFFFF_FFFF + R1=1 -> 0, carry=1
    cpu.r0 = 0xFFFF_FFFF;
    cpu.r1 = 0x0000_0001;
    run_test_instr(&mut cpu, &mut bus, 0xEB100201, true); // ADDS R2,R0,R1
    assert_eq!(cpu.r2, 0);
    assert_ne!(cpu.xpsr & C_BIT, 0);

    // high: ADCS R5, R3, R4 -> 0x10 + 0x20 + carry(1) = 0x31
    cpu.r3 = 0x10;
    cpu.r4 = 0x20;
    run_test_instr(&mut cpu, &mut bus, 0xEB530504, true); // ADCS R5,R3,R4
    assert_eq!(cpu.r5, 0x31);
    // Full result: high=0x31, low=0 -> 0x0000_0031_0000_0000
}

#[test]
fn test_dataproc32_sbc_borrow() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // SBCS R2, R0, R1 with carry-in clear (borrow): 5 - 3 - 1 = 1
    cpu.r0 = 5;
    cpu.r1 = 3;
    cpu.xpsr &= !C_BIT; // carry-in 0 => borrow 1
    run_test_instr(&mut cpu, &mut bus, 0xEB700201, true);
    assert_eq!(cpu.r2, 1);
    assert_ne!(cpu.xpsr & C_BIT, 0); // no final borrow -> C set

    // SBCS producing a borrow: 0 - 1 - 0 = 0xFFFF_FFFE, C clear, N set
    cpu.pc = 0x1000;
    cpu.r0 = 0;
    cpu.r1 = 1;
    cpu.xpsr |= C_BIT; // carry-in 1 => borrow 0
    run_test_instr(&mut cpu, &mut bus, 0xEB700201, true);
    assert_eq!(cpu.r2, 0xFFFF_FFFF);
    assert_eq!(cpu.xpsr & C_BIT, 0); // borrow -> C clear
    assert_ne!(cpu.xpsr & N_BIT, 0);
}

#[test]
fn test_dataproc32_rsb() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // RSB R2, R0, R1 -> R2 = R1 - R0 = 30 - 10 = 20 (no flags)
    cpu.r0 = 10;
    cpu.r1 = 30;
    run_test_instr(&mut cpu, &mut bus, 0xEBC00201, true);
    assert_eq!(cpu.r2, 20);

    // RSBS R2, R0, R1 -> R2 = 0 - 5 = 0xFFFF_FFFB, flags set, C clear (borrow)
    // (pc advances naturally; the decode cache keys on pc, so we must not
    // re-use an address for a different opcode.)
    cpu.r0 = 5;
    cpu.r1 = 0;
    run_test_instr(&mut cpu, &mut bus, 0xEBD00201, true);
    assert_eq!(cpu.r2, 0xFFFF_FFFB);
    assert_ne!(cpu.xpsr & N_BIT, 0);
    assert_eq!(cpu.xpsr & C_BIT, 0);
}

#[test]
fn test_dataproc32_pkh() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // PKHBT R2, R0, R1 : low half from R0, high half from R1
    cpu.r0 = 0xAAAA_BBBB;
    cpu.r1 = 0xCCCC_DDDD;
    run_test_instr(&mut cpu, &mut bus, 0xEAC00201, true);
    assert_eq!(cpu.r2, 0xCCCC_BBBB);

    // PKHTB R2, R0, R1 (no shift written): the encoding's imm5 == 0 means
    // ASR #32 (DecodeImmShift), so the low half is Rm's sign fill, not Rm's
    // low half: 0xCCCC_DDDD is negative, giving 0xFFFF. (This test used to
    // expect 0xDDDD, i.e. it encoded the simulator's missing shift.)
    // pc advances naturally (decode cache keys on pc, not on opcode bytes).
    cpu.r0 = 0xAAAA_BBBB;
    cpu.r1 = 0xCCCC_DDDD;
    run_test_instr(&mut cpu, &mut bus, 0xEAC00221, true);
    assert_eq!(cpu.r2, 0xAAAA_FFFF);
}

#[test]
fn test_dataproc32_umaal() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;

    // UMAAL R0, R1, R2, R3 : (R1:R0) = R2*R3 + R0 + R1
    // R2=0xFFFF_FFFF, R3=0xFFFF_FFFF -> 0xFFFF_FFFE_0000_0001
    // + R0(0x10) + R1(0x20) -> 0xFFFF_FFFE_0000_0031
    cpu.r2 = 0xFFFF_FFFF;
    cpu.r3 = 0xFFFF_FFFF;
    cpu.r0 = 0x10;
    cpu.r1 = 0x20;
    run_test_instr(&mut cpu, &mut bus, 0xFBE20163, true);
    let result = ((cpu.r1 as u64) << 32) | (cpu.r0 as u64);
    assert_eq!(result, 0xFFFF_FFFE_0000_0031);
}

#[test]
fn test_arm_bitfield() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;

    // BFI R1, R0, 4, 8
    cpu.r0 = 0x000000FF;
    cpu.r1 = 0x00000000;
    // BFI R1, R0, 4, 8 is 0xF360 110B
    run_test_instr(&mut cpu, &mut bus, 0xF360110B, true);
    assert_eq!(cpu.r1, 0x00000FF0);

    // BFC R1, 4, 4
    cpu.r1 = 0xFFFFFFFF;
    // BFC R1, 4, 4 is 0xF36F 1107
    run_test_instr(&mut cpu, &mut bus, 0xF36F1107, true);
    assert_eq!(cpu.r1, 0xFFFFFF0F);

    // UBFX R1, R0, 4, 4
    cpu.r0 = 0x000000F0;
    // UBFX R1, R0, 4, 4 is 0xF3C0 1103
    run_test_instr(&mut cpu, &mut bus, 0xF3C01103, true);
    assert_eq!(cpu.r1, 0x0000000F);
}

#[test]
fn test_arm_dataproc_imm() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x3000;

    // ADC R0, R1, #0
    cpu.r1 = 10;
    cpu.xpsr |= 1 << 29; // Set Carry
                         // ADC.W R0, R1, #0 is 0xF141 0000
    run_test_instr(&mut cpu, &mut bus, 0xF1410000, true);
    assert_eq!(cpu.r0, 11);

    // SBC R0, R1, #0
    cpu.r1 = 10;
    cpu.xpsr &= !(1 << 29); // Clear Carry (Borrow)
                            // SBC.W R0, R1, #0 is 0xF161 0000
    run_test_instr(&mut cpu, &mut bus, 0xF1610000, true);
    assert_eq!(cpu.r0, 9);
}

#[test]
fn test_arm_ldrd_strd() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r2 = 0x5000;

    // STRD R0, R1, [R2, #8]
    cpu.r0 = 0x11111111;
    cpu.r1 = 0x22222222;
    // STRD R0, R1, [R2, #8] is 0xE9C2 0102
    run_test_instr(&mut cpu, &mut bus, 0xE9C20102, true);
    assert_eq!(bus.read_u32(0x5008).unwrap(), 0x11111111);
    assert_eq!(bus.read_u32(0x500C).unwrap(), 0x22222222);

    // LDRD R3, R4, [R2, #8]
    // LDRD R3, R4, [R2, #8] is 0xE9D2 3402
    run_test_instr(&mut cpu, &mut bus, 0xE9D23402, true);
    assert_eq!(cpu.r3, 0x11111111);
    assert_eq!(cpu.r4, 0x22222222);
}

#[test]
fn test_arm_ldrd_negative_offset() {
    // Regression: LDRD T1 with U=0 must subtract imm8*4 from the base.
    // `ldrd r0, r7, [r1, #-32]` = E951 0708 — mbedTLS AES round-key load.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r1 = 0x5020; // base = 0x5020; addr = 0x5020 - 32 = 0x5000
    bus.write_u32(0x5000, 0xDEAD_BEEF).unwrap();
    bus.write_u32(0x5004, 0xCAFE_BABE).unwrap();
    // E951 0708: ldrd r0, r7, [r1, #-32] (U=0, imm8=8 → offset=32)
    run_test_instr(&mut cpu, &mut bus, 0xE9510708, true);
    assert_eq!(cpu.r0, 0xDEAD_BEEF);
    assert_eq!(cpu.r7, 0xCAFE_BABE);
}

#[test]
fn test_ldr_t4_post_index_pc_function_return() {
    // Regression: `ldr.w pc, [sp], #4` = F85D FB04 (T4 post-index, U=1,
    // W=1) is the clang function-return idiom. Previously decoded to
    // Unknown32 and silently skipped, so the return branched nowhere and
    // execution fell through to a wrong address. Verify it loads PC from
    // [sp] and post-increments sp by 4.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.sp = 0x6000;
    bus.write_u32(0x6000, 0x0000_1235).unwrap(); // return addr (thumb bit set)
    run_test_instr(&mut cpu, &mut bus, 0xF85DFB04, true);
    assert_eq!(
        cpu.pc, 0x0000_1234,
        "PC must come from [sp] (thumb bit cleared)"
    );
    assert_eq!(cpu.sp, 0x6004, "post-index writeback: sp += 4");
}

#[test]
fn test_ldr_t4_pre_index_writeback() {
    // `ldr.w r3, [r1, #8]!` = F851 3F08 (T4 pre-index, U=1, W=1).
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r1 = 0x5000;
    bus.write_u32(0x5008, 0xABCD_1234).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0xF8513F08, true);
    assert_eq!(cpu.r3, 0xABCD_1234, "loaded from r1+8");
    assert_eq!(cpu.r1, 0x5008, "pre-index writeback: r1 = r1+8");
}

#[test]
fn test_str_t4_pre_decrement_writeback() {
    // `str.w r2, [r1, #-4]!` = F841 2D04 (T4 pre-index, U=0, W=1).
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r1 = 0x5008;
    cpu.r2 = 0xDEAD_BEEF;
    run_test_instr(&mut cpu, &mut bus, 0xF8412D04, true);
    assert_eq!(bus.read_u32(0x5004).unwrap(), 0xDEAD_BEEF, "stored at r1-4");
    assert_eq!(cpu.r1, 0x5004, "pre-index writeback: r1 = r1-4");
}

#[test]
fn test_thumb2_stmia_ldmdb_wide_addressing() {
    // Regression: the 0xE8xx/0xE9xx LDM/STM group was decoded as STM=>DB,
    // LDM=>IA unconditionally, so STMIA.W (the compiler's struct-copy idiom)
    // stored *below* the base instead of at it. Verify both addressing modes.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r2 = 0x5000;
    cpu.r0 = 0xAAAA_AAAA;
    cpu.r1 = 0xBBBB_BBBB;

    // STMIA.W r2, {r0, r1}  (no writeback) = 0xE882 0003 — stores at the base.
    run_test_instr(&mut cpu, &mut bus, 0xE882_0003, true);
    assert_eq!(bus.read_u32(0x5000).unwrap(), 0xAAAA_AAAA);
    assert_eq!(bus.read_u32(0x5004).unwrap(), 0xBBBB_BBBB);
    assert_eq!(cpu.r2, 0x5000, "no writeback leaves Rn unchanged");

    // STMIA.W r2!, {r0, r1} (writeback) = 0xE8A2 0003 — advances Rn by 8.
    cpu.r2 = 0x6000;
    run_test_instr(&mut cpu, &mut bus, 0xE8A2_0003, true);
    assert_eq!(bus.read_u32(0x6000).unwrap(), 0xAAAA_AAAA);
    assert_eq!(cpu.r2, 0x6008, "writeback advances Rn");

    // LDMDB.W r2, {r3, r4} = 0xE912 0018 — loads from below the base.
    cpu.r2 = 0x5008;
    run_test_instr(&mut cpu, &mut bus, 0xE912_0018, true);
    assert_eq!(cpu.r3, 0xAAAA_AAAA);
    assert_eq!(cpu.r4, 0xBBBB_BBBB);
    assert_eq!(cpu.r2, 0x5008, "no writeback leaves Rn unchanged");
}

#[test]
fn test_thumb2_pld_is_nop_not_pc_load() {
    // Regression: PLD/PLI/PLDW (preload memory hints) are encoded as
    // byte/halfword "loads" with Rt==15. The 0xF800 LDR/STR handler wrote the
    // loaded value into Rt=15 (PC), so `pld [r0]` — newlib's PLD-optimized
    // strlen/memchr idiom — loaded a byte from [r0] into PC and the CPU jumped
    // to a garbage (flash-alias) address, looping forever. Hints must be NOPs;
    // only a WORD load (op1&7==5) with Rt==15 is a real LDR.W PC branch.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x4000;
    cpu.r0 = 0x5000;
    // A value that would become a bogus PC if the hint were mishandled.
    bus.write_u32(0x5000, 0x0000_0048).unwrap();

    // PLD [r0, #0] = 0xF890 0xF000 (byte-load form, Rt=15).
    run_test_instr(&mut cpu, &mut bus, 0xF890_F000, true);
    assert_eq!(
        cpu.pc, 0x4004,
        "PLD must be a NOP (PC+=4), not a load into PC"
    );

    // PLDW/halfword preload hint [r0] = 0xF8B0 0xF000 (halfword form, Rt=15).
    cpu.pc = 0x4000;
    run_test_instr(&mut cpu, &mut bus, 0xF8B0_F000, true);
    assert_eq!(cpu.pc, 0x4004, "halfword preload hint must be a NOP");

    // The byte was never consumed as a PC — confirm no spurious branch left
    // PC in the flash-alias region.
    assert!(
        cpu.pc >= 0x4000,
        "PLD/PLDW must not have branched into low memory"
    );
}

#[test]
fn test_thumb2_barrier_is_nop() {
    // DMB SY = F3BF 8F5F. Executor must advance PC by 4 and not fault.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    let pc_before = cpu.pc;
    run_test_instr(&mut cpu, &mut bus, 0xF3BF_8F5F, true);
    assert_eq!(cpu.pc, pc_before + 4, "DMB advances PC by 4");
}

#[test]
fn test_thumb2_msr_mrs_primask() {
    // MSR PRIMASK, r0 = F380 8810 ; MRS r1, PRIMASK = F3EF 8110.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.r0 = 1; // request PRIMASK = 1 (interrupts disabled)
    run_test_instr(&mut cpu, &mut bus, 0xF380_8810, true);
    assert!(cpu.primask, "MSR PRIMASK set primask from r0");

    run_test_instr(&mut cpu, &mut bus, 0xF3EF_8110, true);
    assert_eq!(cpu.r1, 1, "MRS reads primask back into r1");

    // Clearing: MSR PRIMASK, r0 with r0 = 0.
    cpu.r0 = 0;
    run_test_instr(&mut cpu, &mut bus, 0xF380_8810, true);
    assert!(!cpu.primask);
}

#[test]
fn test_thumb2_wide_multiplies() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // SMULL rd_lo=r0, rd_hi=r1, rn=r2, rm=r3.
    // Encoding: 1111 1011 1000 rn4 | rd_lo4 rd_hi4 0000 rm4
    //         = F B 8 2 | 0 1 0 3 = FB82_0103
    cpu.r2 = u32::MAX; // -1
    cpu.r3 = 2;
    run_test_instr(&mut cpu, &mut bus, 0xFB82_0103, true);
    // -1 * 2 = -2 → 64-bit 0xFFFF_FFFF_FFFF_FFFE
    assert_eq!(cpu.r0, 0xFFFF_FFFE, "SMULL low half");
    assert_eq!(cpu.r1, 0xFFFF_FFFF, "SMULL high half (sign-extended)");

    // UMULL same operands: u32::MAX * 2 = 0x1_FFFF_FFFE.
    // Encoding: 1111 1011 1010 rn4 | rd_lo4 rd_hi4 0000 rm4 = FBA2_0103
    cpu.r2 = u32::MAX;
    cpu.r3 = 2;
    run_test_instr(&mut cpu, &mut bus, 0xFBA2_0103, true);
    assert_eq!(cpu.r0, 0xFFFF_FFFE, "UMULL low half");
    assert_eq!(cpu.r1, 0x0000_0001, "UMULL high half");
}

/// SMLABB/BT/TB/TT and SMULBB — the DSP halfword multiplies.
///
/// ⚠️ THIS IS A BLINK TEST WEARING A DECODER TEST'S CLOTHES. `smlabb r3,
/// r3, r4, r2` is what GCC emits at -Os for the port-base arithmetic in
/// Arduino's `digitalWrite` on EFR32MG26 — `0x4003C000 + 0x30 * (pin >> 4)`
/// — and while it was undecoded it was a silent no-op, so `digitalWrite`
/// wrote to a garbage address. The BRD2709A Arduino column read 6 pass /
/// 2 fail, and the two failures were blink and SPI: the two sketches that
/// drive a pin.
///
/// The negative cases matter as much as the positive one. Taking the halves
/// as UNSIGNED agrees with the hardware on every small positive operand —
/// which is every pin number — and disagrees on every negative one.
///
/// ⚠️ Every encoding below is `arm-none-eabi-as -mcpu=cortex-m33` output,
/// not hand-derived. Two of them were hand-derived first and both put Rm at
/// r0: the product came out zero and the assertion still read like a
/// sign-extension bug rather than a typo in the test.
#[test]
fn test_thumb2_halfword_multiplies() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // The exact instruction from a compiled digitalWrite:
    //   smlabb r3, r3, r4, r2   =  FB13 2304
    // r3 = SInt(r3[15:0]) * SInt(r4[15:0]) + r2
    cpu.r3 = 0x30; // 48 bytes per GPIO port
    cpu.r4 = 2; // port index for a PC pin
    cpu.r2 = 0x4003_C000; // GPIO block base
    run_test_instr(&mut cpu, &mut bus, 0xFB13_2304, true);
    assert_eq!(
        cpu.r3, 0x4003_C060,
        "SMLABB: PORTC base = 0x4003C000 + 48*2"
    );

    // ⚠️ SIGNED, and the halves are sign-extended BEFORE the multiply.
    // -2 * 3 = -6, not 65534 * 3.
    cpu.r3 = 0x0000_FFFE; // bottom half = -2
    cpu.r4 = 0x0000_0003;
    cpu.r2 = 0;
    run_test_instr(&mut cpu, &mut bus, 0xFB13_2304, true);
    assert_eq!(cpu.r3 as i32, -6, "SMLABB sign-extends both halves");

    // The TOP-half selectors are separate bits and must not be swapped.
    //   smlatb r0, r1, r2, r3  = FB11 3022  (N=1 -> Rn top, M=0 -> Rm bottom)
    cpu.r1 = 0x0005_0000; // top half = 5, bottom = 0
    cpu.r2 = 0x0000_0007; // bottom half = 7
    cpu.r3 = 1;
    run_test_instr(&mut cpu, &mut bus, 0xFB11_3022, true);
    assert_eq!(cpu.r0, 36, "SMLATB: 5*7 + 1, Rn top and Rm bottom");

    //   smlabt r0, r1, r2, r3  = FB11 3012  (N=0 -> Rn bottom, M=1 -> Rm top)
    cpu.r1 = 0x0000_0005;
    cpu.r2 = 0x0007_0000;
    cpu.r3 = 1;
    run_test_instr(&mut cpu, &mut bus, 0xFB11_3012, true);
    assert_eq!(cpu.r0, 36, "SMLABT: Rn bottom and Rm top");

    // Ra == 0b1111 is SMULBB — the product alone, with NO addend. Reading
    // r15 as an accumulator instead would add the PC.
    //   smulbb r0, r1, r2  = FB11 F002
    cpu.r1 = 6;
    cpu.r2 = 7;
    run_test_instr(&mut cpu, &mut bus, 0xFB11_F002, true);
    assert_eq!(cpu.r0, 42, "SMULBB does not accumulate");
}

#[test]
fn test_thumb2_mla_mls() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // MLA r0 = r3 + (r1 * r2)
    // Encoding: 1111 1011 0000 rn4 | ra4 rd4 0000 rm4
    //         = F B 0 1 | 3 0 0 2 = FB01_3002
    cpu.r1 = 2;
    cpu.r2 = 3;
    cpu.r3 = 100;
    run_test_instr(&mut cpu, &mut bus, 0xFB01_3002, true);
    assert_eq!(cpu.r0, 106, "MLA: 100 + 2*3 = 106");

    // MLS r0 = r3 - (r1 * r2) — op selector 0x1 in h2[7:4].
    // Encoding: FB01_3012
    cpu.r1 = 2;
    cpu.r2 = 3;
    cpu.r3 = 100;
    run_test_instr(&mut cpu, &mut bus, 0xFB01_3012, true);
    assert_eq!(cpu.r0, 94, "MLS: 100 - 2*3 = 94");
}

#[test]
fn test_thumb2_vfp_smoke_3_14_times_2() {
    // Exact reproduction of what the NUCLEO-L476RG smoke firmware does:
    //   ldr r3, =0x4048F5C3        ; 3.14f
    //   str r3, [sp, #12]
    //   movw r3, #0x0000           ; 2.0f low half
    //   movt r3, #0x4000           ; 2.0f high half
    //   str r3, [sp, #16]
    //   vldr s15, [sp, #12]        ; load 3.14
    //   vldr s14, [sp, #16]        ; load 2.0
    //   vmul.f32 s15, s15, s14
    //   vstr s15, [sp, #20]
    //   ldr r4, [sp, #20]          ; r4 = IEEE bits of 6.28
    // Hardware-verified result: 3.14f * 2.0f = 6.28f = 0x40C8F5C3.
    let (mut cpu, mut bus, _fp) = fp_core();
    // Set up memory so the VLDR/VSTR have somewhere to land.
    cpu.sp = 0x2000_0100;
    bus.write_u32(0x2000_010C, 0x4048_F5C3).unwrap(); // 3.14f
    bus.write_u32(0x2000_0110, 0x4000_0000).unwrap(); // 2.0f

    // VLDR S15, [SP, #12] = EDDD 7A03
    run_test_instr(&mut cpu, &mut bus, 0xEDDD_7A03, true);
    assert_eq!(cpu.fpu_s[15], 0x4048_F5C3);

    // VLDR S14, [SP, #16] = ED9D 7A04
    run_test_instr(&mut cpu, &mut bus, 0xED9D_7A04, true);
    assert_eq!(cpu.fpu_s[14], 0x4000_0000);

    // VMUL.F32 S15, S15, S14 = EE67 7A87
    run_test_instr(&mut cpu, &mut bus, 0xEE67_7A87, true);
    assert_eq!(
        cpu.fpu_s[15], 0x40C8_F5C3,
        "3.14f * 2.0f IEEE-754 bits — must match real Cortex-M4F output"
    );

    // VSTR S15, [SP, #20] = EDCD 7A05
    run_test_instr(&mut cpu, &mut bus, 0xEDCD_7A05, true);
    assert_eq!(bus.read_u32(0x2000_0114).unwrap(), 0x40C8_F5C3);
}

fn vfp_arith_encoding(h1_op: u16, sd: u8, sn: u8, sm: u8, op_b: u32) -> u32 {
    // Build the 32-bit Thumb encoding for VMUL/VADD/VSUB/VDIV.F32.
    // Sd:D = (Vd<<1):D, similarly for Sn and Sm. op_b selects ADD vs
    // SUB at bit[6] of h2.
    let vd = (sd >> 1) & 0xF;
    let d = (sd & 1) as u32;
    let vn = (sn >> 1) & 0xF;
    let n = (sn & 1) as u32;
    let vm = (sm >> 1) & 0xF;
    let m = (sm & 1) as u32;
    let h1 = h1_op | ((d as u16) << 6) | (vn as u16);
    let h2 = ((vd as u16) << 12)
        | 0x0A00
        | ((n as u16) << 7)
        | ((op_b as u16) << 6)
        | ((m as u16) << 5)
        | (vm as u16);
    ((h1 as u32) << 16) | (h2 as u32)
}

#[test]
fn test_thumb2_vfp_add_sub_div() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.fpu_s[0] = (6.0_f32).to_bits();
    cpu.fpu_s[1] = (2.0_f32).to_bits();

    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE30, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (8.0_f32).to_bits(), "VADD: 6 + 2 = 8");

    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE30, 2, 0, 1, 1),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (4.0_f32).to_bits(), "VSUB: 6 - 2 = 4");

    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE80, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (3.0_f32).to_bits(), "VDIV: 6 / 2 = 3");

    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE20, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (12.0_f32).to_bits(), "VMUL: 6 * 2 = 12");
}

fn vfp_fma_encoding(h1_base: u16, sd: u8, sn: u8, sm: u8, opc3: u32) -> u32 {
    // Build the 32-bit Thumb encoding for VFMA/VFMS/VFNMA/VFNMS.F32.
    // h1_base is 0xEEA0 (VFMA/VFMS group) or 0xEE90 (VFNMA/VFNMS group)
    // with D and Vn cleared; opc3 selects the h2[6] bit.
    let vd = (sd >> 1) & 0xF;
    let d = (sd & 1) as u32;
    let vn = (sn >> 1) & 0xF;
    let n = (sn & 1) as u32;
    let vm = (sm >> 1) & 0xF;
    let m = (sm & 1) as u32;
    let h1 = h1_base | ((d as u16) << 6) | (vn as u16);
    let h2 = ((vd as u16) << 12)
        | 0x0A00
        | ((n as u16) << 7)
        | ((opc3 as u16) << 6)
        | ((m as u16) << 5)
        | (vm as u16);
    ((h1 as u32) << 16) | (h2 as u32)
}

#[test]
fn test_thumb2_vfma_decodes_the_real_h563_opcode() {
    // The exact bytes logged from stm32h563 firmware: 0xeee7 0x7a06.
    // Register-number assembly is Sx = (Vx << 1) | bit, where the D/N/M
    // bits live in different halfwords than the Vd/Vn/Vm fields — with
    // D=1 (h1 bit6), Vn=7 (h1[3:0]), Vd=7 (h2[15:12]), N=0 (h2 bit7),
    // M=0 (h2 bit5), Vm=6 (h2[3:0]) this decodes to
    // VFMA.F32 S15, S14, S12 (not S7,S7,S6 — Vd/Vn/Vm are only half of
    // each register number).
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.fpu_s[14] = (2.0_f32).to_bits();
    cpu.fpu_s[12] = (3.0_f32).to_bits();
    cpu.fpu_s[15] = (2.0_f32).to_bits();
    run_test_instr(&mut cpu, &mut bus, 0xEEE7_7A06, true);
    // S15 = fused(S14 * S12) + S15 = fused(2*3) + 2 = 8
    assert_eq!(cpu.fpu_s[15], (8.0_f32).to_bits());
}

#[test]
fn test_thumb2_vfma_is_truly_fused_not_double_rounded() {
    // Choose operands where round(a*b) then +c differs from the fused
    // single-rounding result. This proves mul_add (fused) is used
    // rather than `a * b + c` (which would round the product first).
    let a: f32 = 1.134_364_2;
    let b: f32 = 1.847_433_7;
    let c: f32 = -2.095_662_8;
    let unfused = (a * b) + c;
    let fused = a.mul_add(b, c);
    assert_ne!(
        unfused.to_bits(),
        fused.to_bits(),
        "test operands must actually exercise the fused/unfused difference"
    );

    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.fpu_s[0] = a.to_bits();
    cpu.fpu_s[1] = b.to_bits();
    cpu.fpu_s[2] = c.to_bits();
    // VFMA.F32 S2, S0, S1
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_fma_encoding(0xEEA0, 2, 0, 1, 0),
        true,
    );
    assert_eq!(
        cpu.fpu_s[2],
        fused.to_bits(),
        "VFMA must use fused multiply-add (single rounding), not a*b+c"
    );
}

#[test]
fn test_thumb2_vfms_vfnma_vfnms_sign_handling() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.fpu_s[0] = (6.0_f32).to_bits(); // Sn
    cpu.fpu_s[1] = (2.0_f32).to_bits(); // Sm
    cpu.fpu_s[2] = (5.0_f32).to_bits(); // Sd (accumulator)

    // VFMS.F32 S2, S0, S1 = fused(-6*2) + 5 = -12 + 5 = -7
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_fma_encoding(0xEEA0, 2, 0, 1, 1),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (-7.0_f32).to_bits(), "VFMS: -(6*2)+5 = -7");

    cpu.fpu_s[0] = (6.0_f32).to_bits();
    cpu.fpu_s[1] = (2.0_f32).to_bits();
    cpu.fpu_s[2] = (5.0_f32).to_bits();
    // VFNMA.F32 S2, S0, S1 = fused(6*2) - 5 = 12 - 5 = 7
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_fma_encoding(0xEE90, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (7.0_f32).to_bits(), "VFNMA: (6*2)-5 = 7");

    cpu.fpu_s[0] = (6.0_f32).to_bits();
    cpu.fpu_s[1] = (2.0_f32).to_bits();
    cpu.fpu_s[2] = (5.0_f32).to_bits();
    // VFNMS.F32 S2, S0, S1 = fused(-6*2) - 5 = -12 - 5 = -17
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_fma_encoding(0xEE90, 2, 0, 1, 1),
        true,
    );
    assert_eq!(cpu.fpu_s[2], (-17.0_f32).to_bits(), "VFNMS: -(6*2)-5 = -17");
}

#[test]
fn test_thumb_sxth_sxtb_uxth_uxtb() {
    // Family encoding: 1011 0010 op2:2 mmm:3 ddd:3.
    //   op2 = 00 -> SXTH, 01 -> SXTB, 10 -> UXTH, 11 -> UXTB
    // Surfaced on NUCLEO-L476RG: GCC emits UXTH (0xB280) when
    // truncating a uint16_t expression to fit a u32 register;
    // sim was raising "Unknown instruction" for it.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // SXTH r0, r1 = 0xB208 (Rm=1, Rd=0).
    cpu.r1 = 0x0000_8000; // bit 15 set -> negative as i16
    run_test_instr(&mut cpu, &mut bus, 0xB208, false);
    assert_eq!(cpu.r0, 0xFFFF_8000, "SXTH sign-extends bit 15");

    // SXTB r0, r1 = 0xB248 (Rm=1, Rd=0).
    cpu.r1 = 0x0000_0080;
    run_test_instr(&mut cpu, &mut bus, 0xB248, false);
    assert_eq!(cpu.r0, 0xFFFF_FF80, "SXTB sign-extends bit 7");

    // UXTH r0, r1 = 0xB288.
    cpu.r1 = 0x1234_ABCD;
    run_test_instr(&mut cpu, &mut bus, 0xB288, false);
    assert_eq!(cpu.r0, 0x0000_ABCD, "UXTH zero-extends low 16");

    // UXTB r0, r1 = 0xB2C8.
    cpu.r1 = 0x1234_ABCD;
    run_test_instr(&mut cpu, &mut bus, 0xB2C8, false);
    assert_eq!(cpu.r0, 0x0000_00CD, "UXTB zero-extends low 8");
}

#[test]
fn test_thumb2_addw_subw_plain_immediate() {
    // ADDW r3, r3, #0x789 (T4 plain immediate). Encoding F203 7389:
    //   1111 0 010 0000 0011 | 0 111 0011 10001001
    // imm12 = 0:111:10001001 = 0x789 zero-extended (NOT ThumbExpand).
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.r3 = 0x12344EEF;
    run_test_instr(&mut cpu, &mut bus, 0xF203_7389, true);
    assert_eq!(cpu.r3, 0x12345678, "ADDW r3, r3, #0x789");

    // SUBW r3, r3, #0x10 (T4). Encoding pattern F2A3 0310:
    //   1111 0 010 1010 0011 | 0 000 0011 00010000
    cpu.r3 = 0x100;
    run_test_instr(&mut cpu, &mut bus, 0xF2A3_0310, true);
    assert_eq!(cpu.r3, 0xF0, "SUBW r3, r3, #0x10");
}

#[test]
fn test_thumb2_shift_register_lsr_lsl_asr() {
    // Regression: the Thumb-2 shift-by-register encoding (FA0x..FA7x)
    // was reading shift_type from h2[5:4] instead of h1[6:5], so
    // LSR/ASR/ROR were silently decoded as LSL. Surfaced on
    // NUCLEO-L476RG via __aeabi_u2h emit from `(v >> n) & 0xF` in a
    // stock GCC hex print loop.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();

    // LSR.W r2, r0, r3  (FA20 F203). r0 = 0x60FC303A, r3 = 28 -> r2 = 0x6.
    cpu.r0 = 0x60FC303A;
    cpu.r3 = 28;
    run_test_instr(&mut cpu, &mut bus, 0xFA20_F203, true);
    assert_eq!(cpu.r2, 0x6, "LSR.W by 28 of 0x60FC303A");

    // LSL.W r2, r0, r3  (FA00 F203). r0 = 0x6, r3 = 28 -> r2 = 0x60000000.
    cpu.r0 = 0x6;
    cpu.r3 = 28;
    run_test_instr(&mut cpu, &mut bus, 0xFA00_F203, true);
    assert_eq!(cpu.r2, 0x6000_0000, "LSL.W by 28 of 0x6");

    // ASR.W r2, r0, r3  (FA40 F203). r0 = 0xF0000000, r3 = 4 -> r2 = 0xFF000000.
    cpu.r0 = 0xF000_0000;
    cpu.r3 = 4;
    run_test_instr(&mut cpu, &mut bus, 0xFA40_F203, true);
    assert_eq!(cpu.r2, 0xFF00_0000, "ASR.W by 4 of 0xF0000000 sign-extends");
}

#[test]
fn test_shift_reg32_flags_table() {
    // LSRS/LSLS/ASRS/RORS.W R4, R5, R2 — S=1, rn=5, rd=4, rm=2.
    struct Case {
        name: &'static str,
        shift_type: u8,
        shift: u32,
        value: u32,
        expected: u32,
        /// `Some` asserts the shifter carry-out; `None` asserts C survives.
        carry: Option<bool>,
    }
    let cases = [
        Case {
            name: "lsl #0",
            shift_type: 0,
            shift: 0,
            value: 0x8000_0001,
            expected: 0x8000_0001,
            carry: None,
        },
        Case {
            name: "lsl #1",
            shift_type: 0,
            shift: 1,
            value: 0x8000_0001,
            expected: 0x0000_0002,
            carry: Some(true),
        },
        Case {
            name: "lsl #31",
            shift_type: 0,
            shift: 31,
            value: 0x8000_0001,
            expected: 0x8000_0000,
            carry: Some(false),
        },
        Case {
            name: "lsl #32",
            shift_type: 0,
            shift: 32,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(true),
        },
        Case {
            name: "lsl #33",
            shift_type: 0,
            shift: 33,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(false),
        },
        Case {
            name: "lsl #255",
            shift_type: 0,
            shift: 255,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(false),
        },
        Case {
            name: "lsr #0",
            shift_type: 1,
            shift: 0,
            value: 0x8000_0001,
            expected: 0x8000_0001,
            carry: None,
        },
        Case {
            name: "lsr #1",
            shift_type: 1,
            shift: 1,
            value: 0x8000_0001,
            expected: 0x4000_0000,
            carry: Some(true),
        },
        Case {
            name: "lsr #31",
            shift_type: 1,
            shift: 31,
            value: 0x8000_0001,
            expected: 0x0000_0001,
            carry: Some(false),
        },
        Case {
            name: "lsr #32",
            shift_type: 1,
            shift: 32,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(true),
        },
        Case {
            name: "lsr #33",
            shift_type: 1,
            shift: 33,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(false),
        },
        Case {
            name: "lsr #255",
            shift_type: 1,
            shift: 255,
            value: 0x8000_0001,
            expected: 0x0000_0000,
            carry: Some(false),
        },
        Case {
            name: "asr #0",
            shift_type: 2,
            shift: 0,
            value: 0x8000_0001,
            expected: 0x8000_0001,
            carry: None,
        },
        Case {
            name: "asr #1",
            shift_type: 2,
            shift: 1,
            value: 0x8000_0001,
            expected: 0xC000_0000,
            carry: Some(true),
        },
        Case {
            name: "asr #31",
            shift_type: 2,
            shift: 31,
            value: 0x8000_0001,
            expected: 0xFFFF_FFFF,
            carry: Some(false),
        },
        Case {
            name: "asr #32",
            shift_type: 2,
            shift: 32,
            value: 0x8000_0001,
            expected: 0xFFFF_FFFF,
            carry: Some(true),
        },
        Case {
            name: "asr #33",
            shift_type: 2,
            shift: 33,
            value: 0x8000_0001,
            expected: 0xFFFF_FFFF,
            carry: Some(true),
        },
        Case {
            name: "asr #255",
            shift_type: 2,
            shift: 255,
            value: 0x8000_0001,
            expected: 0xFFFF_FFFF,
            carry: Some(true),
        },
        Case {
            name: "ror #0",
            shift_type: 3,
            shift: 0,
            value: 0x8000_0001,
            expected: 0x8000_0001,
            carry: None,
        },
        Case {
            name: "ror #1",
            shift_type: 3,
            shift: 1,
            value: 0x8000_0001,
            expected: 0xC000_0000,
            carry: Some(true),
        },
        Case {
            name: "ror #31",
            shift_type: 3,
            shift: 31,
            value: 0x8000_0001,
            expected: 0x0000_0003,
            carry: Some(false),
        },
        Case {
            name: "ror #32",
            shift_type: 3,
            shift: 32,
            value: 0x8000_0001,
            expected: 0x8000_0001,
            carry: Some(true),
        },
        Case {
            name: "ror #33",
            shift_type: 3,
            shift: 33,
            value: 0x8000_0001,
            expected: 0xC000_0000,
            carry: Some(true),
        },
        Case {
            name: "ror #255",
            shift_type: 3,
            shift: 255,
            value: 0x8000_0001,
            expected: 0x0000_0003,
            carry: Some(false),
        },
    ];
    for case in cases {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r5 = case.value;
        cpu.r2 = case.shift;
        // Preset C opposite to the expected carry so a "leave carry_in"
        // implementation cannot pass; a preserved carry is preset and
        // must survive. V is never touched by a shift.
        match case.carry {
            Some(true) => cpu.xpsr &= !C_BIT,
            Some(false) | None => cpu.xpsr |= C_BIT,
        }
        cpu.xpsr |= V_BIT;
        let h1 = 0xFA00u32 | ((case.shift_type as u32) << 5) | 0x10 | 5;
        run_test_instr(&mut cpu, &mut bus, (h1 << 16) | 0xF402, true);
        assert_eq!(cpu.r4, case.expected, "{} result", case.name);
        assert_eq!(
            cpu.xpsr & C_BIT != 0,
            case.carry.unwrap_or(true),
            "{} carry",
            case.name
        );
        assert_eq!(
            cpu.xpsr & N_BIT != 0,
            case.expected & 0x8000_0000 != 0,
            "{} N",
            case.name
        );
        assert_eq!(cpu.xpsr & Z_BIT != 0, case.expected == 0, "{} Z", case.name);
        assert_ne!(cpu.xpsr & V_BIT, 0, "{} must not touch V", case.name);
        if case.shift != 0 {
            assert_eq!(cpu.r5, case.value, "{} must not change Rn", case.name);
        }
    }
}

#[test]
fn test_shift_reg32_s0_leaves_apsr_alone() {
    // LSL.W R4, R5, R2 (S=0) still shifts but preserves all flags.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r5 = 0x8000_0001;
    cpu.r2 = 1;
    let apsr = N_BIT | V_BIT;
    cpu.xpsr = (cpu.xpsr & !0xF000_0000) | apsr;
    run_test_instr(&mut cpu, &mut bus, 0xFA05F402, true);
    assert_eq!(cpu.r4, 0x0000_0002);
    assert_eq!(cpu.xpsr & 0xF000_0000, apsr);
}

#[test]
fn test_dataproc32_immediate_shift_sets_shifter_carry() {
    // MOVS.W R0, R1, <type> #<imm5> — op=0x2, S=1, rn=0xF.
    struct Case {
        name: &'static str,
        h2: u16,
        value: u32,
        expected: u32,
        /// `Some` asserts the shifter carry-out; `None` asserts C survives.
        carry: Option<bool>,
    }
    let cases = [
        Case {
            name: "lsl #1",
            h2: 0x0041,
            value: 0x8000_0001,
            expected: 0x0000_0002,
            carry: Some(true),
        },
        Case {
            name: "lsr #1",
            h2: 0x0051,
            value: 0x8000_0002,
            expected: 0x4000_0001,
            carry: Some(false),
        },
        Case {
            name: "asr #1",
            h2: 0x0061,
            value: 0xC000_0000,
            expected: 0xE000_0000,
            carry: Some(false),
        },
        Case {
            name: "ror #1",
            h2: 0x0071,
            value: 0x0000_0001,
            expected: 0x8000_0000,
            carry: Some(true),
        },
        Case {
            name: "lsl #0",
            h2: 0x0001,
            value: 0x1234_5678,
            expected: 0x1234_5678,
            carry: None,
        },
        Case {
            name: "lsr #32",
            h2: 0x0011,
            value: 0x8000_0000,
            expected: 0x0000_0000,
            carry: Some(true),
        },
        Case {
            name: "asr #32",
            h2: 0x0021,
            value: 0x8000_0000,
            expected: 0xFFFF_FFFF,
            carry: Some(true),
        },
    ];
    for case in cases {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r1 = case.value;
        // Preset C opposite to the expected carry so a "leave carry_in"
        // implementation cannot pass; a preserved carry is preset and
        // must survive the instruction.
        match case.carry {
            Some(true) => cpu.xpsr &= !C_BIT,
            Some(false) | None => cpu.xpsr |= C_BIT,
        }
        run_test_instr(&mut cpu, &mut bus, 0xEA5F_0000 | case.h2 as u32, true);
        assert_eq!(cpu.r0, case.expected, "{} result", case.name);
        assert_eq!(
            cpu.xpsr & C_BIT != 0,
            case.carry.unwrap_or(true),
            "{} carry",
            case.name
        );
        assert_eq!(
            cpu.xpsr & N_BIT != 0,
            case.expected & 0x8000_0000 != 0,
            "{} N",
            case.name
        );
        assert_eq!(cpu.xpsr & Z_BIT != 0, case.expected == 0, "{} Z", case.name);
    }
}

/// ARMv7-M A7.7.154: `MOVS.W Rd, Rm, RRX` (`EA5F 0031`, shift=ROR with
/// imm5=0) is rotate-right-with-extend: result = `(C<<31)|(Rm>>1)`,
/// carry-out = `Rm[0]`. The register-shift `ROR` with a zero amount is a
/// different encoding (no shift, carry preserved) and keeps its own test
/// in `test_shift_reg32_flags_table`.
#[test]
fn test_dataproc32_rrx_rotates_through_carry() {
    // C=0: bit31 is vacated and gets 0; carry-out is Rm[0]=1.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r1 = 0x8000_0001;
    cpu.xpsr &= !C_BIT;
    run_test_instr(&mut cpu, &mut bus, 0xEA5F_0031, true);
    assert_eq!(cpu.r0, 0x4000_0000, "C=0 rotates 0 into bit31");
    assert_ne!(cpu.xpsr & C_BIT, 0, "carry-out is Rm[0]=1");
    assert_eq!(cpu.xpsr & N_BIT, 0, "N follows result bit31");
    assert_eq!(cpu.xpsr & Z_BIT, 0, "Z follows result");

    // C=1: bit31 gets the old carry; carry-out is Rm[0]=0.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r1 = 0x0000_0002;
    cpu.xpsr |= C_BIT;
    run_test_instr(&mut cpu, &mut bus, 0xEA5F_0031, true);
    assert_eq!(cpu.r0, 0x8000_0001, "C=1 rotates 1 into bit31");
    assert_eq!(cpu.xpsr & C_BIT, 0, "carry-out is Rm[0]=0");
    assert_ne!(cpu.xpsr & N_BIT, 0, "N follows result bit31");
}

/// SHPR3-driven priority dispatch: PendSV at lowest priority (0xFF) must
/// not preempt an active higher-priority IRQ. This is the load-bearing
/// behaviour for FreeRTOS — SysTick (higher prio) pends PendSV which
/// only takes once SysTick returns. Once SysTick is no longer active,
/// PendSV is takeable from thread mode.
#[test]
fn shpr3_pendsv_does_not_preempt_active_higher_priority_irq() {
    let mut cpu = CortexM::new();
    // Wire SHPR3 with PendSV (byte 2) at 0xFF, SysTick (byte 3) at 0x00.
    let shpr1 = Arc::new(AtomicU32::new(0));
    let shpr2 = Arc::new(AtomicU32::new(0));
    let shpr3 = Arc::new(AtomicU32::new(0x00FF_0000));
    cpu.set_shared_shpr(shpr1, shpr2, shpr3);

    // PendSV at 0xFF, SysTick at 0x00.
    assert_eq!(cpu.exception_priority(14), 0xFF);
    assert_eq!(cpu.exception_priority(15), 0x00);

    // PendSV pending while SysTick is active — must NOT be takeable.
    cpu.active_exception = 15;
    cpu.pending_exceptions[0] = 1u64 << 14;
    assert_eq!(cpu.highest_priority_pending(), Some(14));
    let active_prio = cpu.exception_priority(cpu.active_exception);
    let pend_prio = cpu.exception_priority(14);
    assert!(
        pend_prio >= active_prio,
        "PendSV (0xFF) must not preempt active SysTick (0x00)"
    );

    // SysTick returns; from thread mode PendSV must be takeable.
    cpu.active_exception = 0;
    let active_prio = cpu.exception_priority(0);
    assert!(
        pend_prio < active_prio,
        "PendSV at 0xFF must be takeable from thread mode (256)"
    );
}

/// IRQs read priorities from the shared NVIC IPR. Two pending IRQs
/// with different priorities must dispatch by priority, not by IRQ
/// number.
// --- Thumb-1 register-offset load/store execution tests ---
// Opcodes derived from ARMv7-M A6.2.4: bits[15:9] = 0101 op[2:0],
// bits[8:6]=Rm, bits[5:3]=Rn, bits[2:0]=Rt.
// All four tests use Rt=R0, Rn=R1 (base), Rm=R2 (offset).

#[test]
fn test_exec_strh_reg_offset() {
    // STRH R0, [R1, R2] — op=001 — 0101 001 010 001 000 = 0x5288
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    // Base address in R1, zero offset in R2.
    cpu.r1 = 0x3000;
    cpu.r2 = 0x0000;
    // Value to store: 0xBEEF (bottom 16 bits).
    cpu.r0 = 0x0000BEEF;
    run_test_instr(&mut cpu, &mut bus, 0x5288, false);
    // The halfword at 0x3000 should be 0xBEEF.
    assert_eq!(bus.read_u16(0x3000).unwrap(), 0xBEEF);
}

#[test]
fn test_exec_wide_register_extend() {
    // Regression: the wide (T2) register-extend instructions were not
    // decoded (fell to Unknown32 and were skipped), leaving Rd stale.
    // clang emits e.g. `uxth.w r2, ip` = FA1F F28C when extending a high
    // register, which corrupted a UDS routine-id argument (read as 0).
    // UXTH.W R2, R12  = FA1F F28C — zero-extend low 16 bits.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r2 = 0xDEAD_BEEF; // stale value that must be overwritten
        cpu.r12 = 0x1234_FF00;
        run_test_instr(&mut cpu, &mut bus, 0xFA1FF28C, true);
        assert_eq!(cpu.r2, 0x0000_FF00, "UXTH.W must zero-extend low 16 bits");
    }
    // UXTB.W R0, R1   = FA5F F081 — zero-extend low 8 bits.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x0000_0085;
        run_test_instr(&mut cpu, &mut bus, 0xFA5FF081, true);
        assert_eq!(cpu.r0, 0x0000_0085, "UXTB.W must zero-extend low 8 bits");
    }
    // SXTB.W R0, R1   = FA4F F081 — sign-extend low 8 bits.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x0000_0085;
        run_test_instr(&mut cpu, &mut bus, 0xFA4FF081, true);
        assert_eq!(cpu.r0, 0xFFFF_FF85, "SXTB.W must sign-extend low 8 bits");
    }
    // UXTH.W R0, R1, ROR #8 = FA1F F091 — rotate then zero-extend.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x0085_0000;
        run_test_instr(&mut cpu, &mut bus, 0xFA1FF091, true);
        // ROR #8 of 0x00850000 = 0x00008500; & 0xFFFF = 0x8500.
        assert_eq!(cpu.r0, 0x0000_8500, "UXTH.W ROR #8 must rotate then extend");
    }
    // UXTAH R0, R1, R2 = FA11 F082 — R0 = R1 + uxth(R2) (extend-and-add).
    // This is the `4 + path_len` form (uxtah r6,r3,r0) that the plain-extend
    // decode missed, leaving the result register stale.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r0 = 0xDEAD_BEEF; // stale value that must be overwritten
        cpu.r1 = 0x0000_0004;
        cpu.r2 = 0x1234_0002;
        run_test_instr(&mut cpu, &mut bus, 0xFA11F082, true);
        assert_eq!(cpu.r0, 0x0000_0006, "UXTAH must add Rn to the extended Rm");
    }
}

#[test]
fn test_exec_wide_load_byte_halfword_extension() {
    // Regression: the wide (32-bit Thumb-2) load encodings select
    // signed vs unsigned via h1 bit 8 (0x0100), not op1 bit 3.
    // Previously LDRB.W T2 (0xF89x) and LDRH.W T2 (0xF8Bx) wrongly
    // sign-extended, corrupting any byte/halfword with the top bit set
    // (e.g. a UDS SID 0x85 read back as 0xFFFFFF85).
    // Each sub-test uses a fresh cpu/bus: instruction memory at a fixed
    // address is treated as ROM by MockBus and will not accept a rewrite,
    // so rerunning at the same pc would refetch the first instruction.
    // LDRB.W R0, [R1, #0]  = F891 0000 — must ZERO-extend.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x3000;
        bus.write_u8(0x3000, 0x85).unwrap();
        run_test_instr(&mut cpu, &mut bus, 0xF8910000, true);
        assert_eq!(cpu.r0, 0x0000_0085, "LDRB.W must zero-extend 0x85");
    }
    // LDRSB.W R0, [R1, #0] = F991 0000 — must SIGN-extend.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x3000;
        bus.write_u8(0x3000, 0x85).unwrap();
        run_test_instr(&mut cpu, &mut bus, 0xF9910000, true);
        assert_eq!(cpu.r0, 0xFFFF_FF85, "LDRSB.W must sign-extend 0x85");
    }
    // LDRH.W R0, [R1, #0]  = F8B1 0000 — must ZERO-extend.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x3000;
        bus.write_u16(0x3000, 0x8042).unwrap();
        run_test_instr(&mut cpu, &mut bus, 0xF8B10000, true);
        assert_eq!(cpu.r0, 0x0000_8042, "LDRH.W must zero-extend 0x8042");
    }
    // LDRSH.W R0, [R1, #0] = F9B1 0000 — must SIGN-extend.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x3000;
        bus.write_u16(0x3000, 0x8042).unwrap();
        run_test_instr(&mut cpu, &mut bus, 0xF9B10000, true);
        assert_eq!(cpu.r0, 0xFFFF_8042, "LDRSH.W must sign-extend 0x8042");
    }
}

#[test]
fn test_exec_ldrsb_reg_offset_positive() {
    // LDRSB R0, [R1, R2] — op=011 — 0101 011 010 001 000 = 0x5688
    // Positive byte (MSB clear): no sign extension needed.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r1 = 0x3000;
    cpu.r2 = 0x0004;
    bus.write_u8(0x3004, 0x7F).unwrap(); // +127
    run_test_instr(&mut cpu, &mut bus, 0x5688, false);
    assert_eq!(cpu.r0, 0x0000007F);
}

#[test]
fn test_exec_ldrsb_reg_offset_negative() {
    // LDRSB R0, [R1, R2] — sign-extends a byte with MSB set.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r1 = 0x3000;
    cpu.r2 = 0x0000;
    bus.write_u8(0x3000, 0xFF).unwrap(); // -1 as i8
    run_test_instr(&mut cpu, &mut bus, 0x5688, false);
    // Sign-extended to 32 bits: 0xFFFFFFFF.
    assert_eq!(cpu.r0, 0xFFFFFFFF);
}

#[test]
fn test_exec_ldrh_reg_offset() {
    // LDRH R0, [R1, R2] — op=101 — 0101 101 010 001 000 = 0x5A88
    // Zero-extends the 16-bit halfword.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r1 = 0x4000;
    cpu.r2 = 0x0002;
    bus.write_u16(0x4002, 0xDEAD).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0x5A88, false);
    assert_eq!(cpu.r0, 0x0000DEAD);
}

#[test]
fn test_exec_ldmia_base_in_list_no_writeback() {
    // LDMIA R2, {R0, R1, R2} = 0xCA07 (base R2 is IN the list → no `!` →
    // no writeback; the LOADED value wins). Regression for the KW41Z-LCD
    // blank display bug: the compiler's struct-copy / stacked-arg reload
    // idiom `ldmia rN, {..., rN}` had its final register clobbered by an
    // unconditional base writeback, silently dropping a loaded argument.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r2 = 0x4000;
    bus.write_u32(0x4000, 0x1111_1111).unwrap(); // -> r0
    bus.write_u32(0x4004, 0x2222_2222).unwrap(); // -> r1
    bus.write_u32(0x4008, 0x0000_0014).unwrap(); // -> r2 (the loaded value)
    run_test_instr(&mut cpu, &mut bus, 0xCA07, false);
    assert_eq!(cpu.r0, 0x1111_1111);
    assert_eq!(cpu.r1, 0x2222_2222);
    // Must be the value loaded from [base+8], NOT base+12 (0x400C).
    assert_eq!(cpu.r2, 0x0000_0014, "base-in-list LDM must not write back");
}

#[test]
fn test_exec_ldmia_base_not_in_list_writes_back() {
    // LDMIA R3!, {R0, R1} = 0xCB03 (base R3 NOT in list → writeback).
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r3 = 0x4000;
    bus.write_u32(0x4000, 0xAAAA_AAAA).unwrap();
    bus.write_u32(0x4004, 0xBBBB_BBBB).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0xCB03, false);
    assert_eq!(cpu.r0, 0xAAAA_AAAA);
    assert_eq!(cpu.r1, 0xBBBB_BBBB);
    assert_eq!(
        cpu.r3, 0x4008,
        "base-not-in-list LDM must write back base+8"
    );
}

#[test]
fn test_exec_ldrsh_reg_offset_negative() {
    // LDRSH R0, [R1, R2] — op=111 — 0101 111 010 001 000 = 0x5E88
    // Sign-extends a halfword with MSB set.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r1 = 0x4000;
    cpu.r2 = 0x0000;
    bus.write_u16(0x4000, 0x8001).unwrap(); // negative i16
    run_test_instr(&mut cpu, &mut bus, 0x5E88, false);
    // Sign-extended: 0xFFFF8001.
    assert_eq!(cpu.r0, 0xFFFF8001);
}

#[test]
fn test_exec_rev_t1_16bit() {
    // REV T1: `rev r3, r3` = 0xBA1B — byte-reverse a 32-bit word.
    // 0x11223344 → 0x44332211.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r3 = 0x1122_3344;
        run_test_instr(&mut cpu, &mut bus, 0xBA1B, false);
        assert_eq!(cpu.r3, 0x4433_2211, "REV T1 must byte-swap the whole word");
    }
    // REV16 T1: `rev16 r5, r5` = 0xBA6D — swap bytes within each halfword.
    // 0x11223344 → bytes in low half swapped + bytes in high half swapped
    // = 0x22114433.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r5 = 0x1122_3344;
        run_test_instr(&mut cpu, &mut bus, 0xBA6D, false);
        assert_eq!(
            cpu.r5, 0x2211_4433,
            "REV16 T1 must swap bytes within each halfword"
        );
    }
    // REVSH T1: `revsh r0, r1` = 0xBAC8 — swap low two bytes, sign-extend.
    // Input r1=0x00008001: low halfword bytes swapped → 0x0180, sign-extended
    // as i16 = 0x0180 (positive, MSB not set) → 0x00000180.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x0000_8001;
        run_test_instr(&mut cpu, &mut bus, 0xBAC8, false);
        assert_eq!(cpu.r0, 0x0000_0180, "REVSH T1 positive case");
    }
    // REVSH sign case: input r1=0x00000180 — low halfword bytes swapped
    // → 0x8001, sign-extended as i16 → 0xFFFF8001.
    {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x2000;
        cpu.r1 = 0x0000_0180;
        run_test_instr(&mut cpu, &mut bus, 0xBAC8, false);
        assert_eq!(cpu.r0, 0xFFFF_8001, "REVSH T1 sign-extend case");
    }
}

#[test]
fn nvic_ipr_priority_drives_irq_dispatch_order() {
    let mut cpu = CortexM::new();
    let nvic = Arc::new(crate::peripherals::nvic::NvicState::default());
    // IRQ0 priority = 0xC0, IRQ1 priority = 0x40. IRQ1 has higher
    // priority despite being a larger IRQ number.
    nvic.ipr[0].store(0x0000_40C0, Ordering::Relaxed);
    cpu.set_shared_nvic_state(nvic);

    assert_eq!(cpu.exception_priority(16), 0xC0); // IRQ0 → exc 16
    assert_eq!(cpu.exception_priority(17), 0x40); // IRQ1 → exc 17

    cpu.pending_exceptions[0] = (1u64 << 16) | (1u64 << 17);
    assert_eq!(
        cpu.highest_priority_pending(),
        Some(17),
        "IRQ1 (prio 0x40) outranks IRQ0 (prio 0xC0)"
    );
}

#[test]
fn nrf54l_irq_264_dispatches_through_high_exception_bitmap_word() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    let nvic = Arc::new(crate::peripherals::nvic::NvicState::default());
    cpu.set_shared_nvic_state(Arc::clone(&nvic));
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;

    // nRF54L WDT30 is IRQ 264, exception 280. It occupies word 8 in the
    // NVIC banks and word 4 in the CPU's 64-bit pending-exception bitmap.
    take_exception(&mut cpu, &mut bus, 280, 0x3000);

    assert_eq!(cpu.active_exception, 280);
    assert_eq!(cpu.pc, 0x3000);
    assert_ne!(nvic.iabr[8].load(Ordering::Relaxed) & (1 << 8), 0);
}

// --- Banked MSP/PSP + CONTROL.SPSEL + EXC_RETURN (ARMv7-M) ---

/// Pend `exc`, point its vector at `handler`, and take the exception by
/// stepping once. Assumes priority lets it through (thread mode / IRQ).
fn take_exception(cpu: &mut CortexM, bus: &mut MockBus, exc: u32, handler: u32) {
    bus.write_u32((exc * 4) as u64, handler).unwrap();
    cpu.set_exception_pending(exc);
    cpu.step_internal(bus, &[], &bus.config.clone()).unwrap();
}

#[test]
fn msr_psp_sets_psp_without_disturbing_msp() {
    // Thread mode, MSP active. MSR PSP, r0 must bank PSP and leave the
    // live MSP stack pointer untouched. MRS r1, PSP reads it back.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.sp = 0x8000; // MSP active
    cpu.r0 = 0x6000;
    // MSR PSP, r0 = F380 8809
    run_test_instr(&mut cpu, &mut bus, 0xF380_8809, true);
    assert_eq!(cpu.psp, 0x6000, "MSR PSP banks the value");
    assert_eq!(cpu.sp, 0x8000, "MSP (active sp) untouched");
    // MSP is the live bank here, so `sp` is authoritative for it.
    assert_eq!(cpu.read_msp(), 0x8000, "MSP read unchanged");

    // MRS r1, PSP = F3EF 8109
    run_test_instr(&mut cpu, &mut bus, 0xF3EF_8109, true);
    assert_eq!(cpu.r1, 0x6000, "MRS PSP reads back banked value");
}

#[test]
fn control_spsel_routes_thread_stack_to_psp() {
    // Set CONTROL.SPSEL=1 in thread mode → active stack becomes PSP, and
    // a PUSH must land on PSP, not MSP.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000; // MSP active
    cpu.psp = 0x6000;
    cpu.r0 = 0xDEAD_BEEF;

    // MSR CONTROL, r0 with r0=2 (SPSEL=1) = F380 8814
    cpu.r0 = 0x2;
    run_test_instr(&mut cpu, &mut bus, 0xF380_8814, true);
    assert_eq!(cpu.control & 0x2, 0x2, "CONTROL.SPSEL set");
    assert_eq!(cpu.msp, 0x8000, "leaving MSP banks its value");
    assert_eq!(cpu.sp, 0x6000, "active sp switched to PSP");

    // PUSH {r0} = B401 must decrement and write PSP.
    cpu.r0 = 0xDEAD_BEEF;
    run_test_instr(&mut cpu, &mut bus, 0x0000_B401, false);
    assert_eq!(cpu.sp, 0x5FFC, "PUSH used PSP");
    assert_eq!(bus.read_u32(0x5FFC).unwrap(), 0xDEAD_BEEF);

    // MRS r2, CONTROL = F3EF 8214
    run_test_instr(&mut cpu, &mut bus, 0xF3EF_8214, true);
    assert_eq!(cpu.r2 & 0x2, 0x2, "MRS CONTROL reflects SPSEL");
}

#[test]
fn exception_entry_from_thread_psp_sets_exc_return_fd() {
    // Thread/PSP fault → LR=0xFFFFFFFD, frame stacked on PSP, handler on MSP.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.control = 0x2; // SPSEL=1, thread/PSP
    cpu.sp = 0x6000; // PSP active
    cpu.msp = 0x8000; // banked MSP
    cpu.r0 = 0x1111_1111;

    take_exception(&mut cpu, &mut bus, 16, 0x2000);

    assert_eq!(cpu.lr, 0xFFFF_FFFD, "EXC_RETURN = Thread/PSP");
    assert_eq!(cpu.active_exception, 16, "now in handler");
    assert_eq!(cpu.sp, 0x8000, "handler runs on MSP");
    assert_eq!(cpu.psp, 0x5FE0, "frame stacked on PSP (0x6000-32)");
    assert_eq!(cpu.pc, 0x2000, "branched to handler");
    assert_eq!(
        bus.read_u32(0x5FE0).unwrap(),
        0x1111_1111,
        "r0 on PSP frame"
    );
}

#[test]
fn exception_stack_alignment_padding_round_trips_for_psp() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    let scb_state = Arc::new(ScbFaultState::default());
    cpu.set_shared_faults(scb_state.clone());
    cpu.pc = 0x1000;
    cpu.xpsr = 0x0100_0000;
    cpu.control = 0x2; // Thread/PSP
    cpu.sp = 0x6004; // Bit 2 set: exception entry must align down to 8 bytes.
    cpu.msp = 0x8000;

    take_exception(&mut cpu, &mut bus, 16, 0x2000);

    assert_eq!(cpu.psp, 0x5FE0, "frame is padded to an 8-byte boundary");
    assert_eq!(
        bus.read_u32(0x5FE0 + 28).unwrap(),
        0x0100_0200,
        "stacked xPSR marks the alignment word"
    );
    assert_eq!(
        bus.read_u32(0x6000).unwrap(),
        0,
        "padding word is deterministic"
    );

    cpu.exception_return(cpu.lr, &mut bus).unwrap();
    assert_eq!(cpu.psp, 0x6004, "return consumes the alignment word");
    assert_eq!(cpu.sp, 0x6004, "Thread mode resumes on the original PSP");
    assert_eq!(
        cpu.xpsr, 0x0100_0000,
        "stack metadata is not restored to xPSR"
    );

    // CCR.STKALIGN is writable. When software clears it, entry preserves the
    // four-byte alignment and does not add the metadata/padding word.
    scb_state.ccr_stkalign.store(false, Ordering::Relaxed);
    cpu.pc = 0x1000;
    cpu.sp = 0x6004;
    cpu.control = 0x2;
    cpu.active_exception = 0;
    cpu.xpsr = 0x0100_0000;
    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_eq!(cpu.psp, 0x5FE4);
    assert_eq!(bus.read_u32(0x5FE4 + 28).unwrap(), 0x0100_0000);
    cpu.exception_return(cpu.lr, &mut bus).unwrap();
    assert_eq!(cpu.psp, 0x6004);
    assert_eq!(cpu.xpsr, 0x0100_0000);
}

#[test]
fn exception_entry_from_thread_msp_sets_exc_return_f9() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.control = 0x0; // SPSEL=0, thread/MSP
    cpu.sp = 0x8000; // MSP active

    take_exception(&mut cpu, &mut bus, 16, 0x2000);

    assert_eq!(cpu.lr, 0xFFFF_FFF9, "EXC_RETURN = Thread/MSP");
    assert_eq!(cpu.sp, 0x7FE0, "handler on MSP (0x8000-32)");
    assert_eq!(cpu.msp, 0x7FE0, "MSP bank updated");
}

#[test]
fn nested_exception_entry_sets_exc_return_f1() {
    // Already in a handler → nested exception returns to Handler mode (F1),
    // and stacks on MSP.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.active_exception = 11; // SVCall in progress (prio 0)
    cpu.sp = 0x8000; // handler MSP
    cpu.psp = 0x6000; // banked thread PSP, must NOT be touched

    // HardFault (exc 3, prio -1) preempts.
    take_exception(&mut cpu, &mut bus, 3, 0x3000);

    assert_eq!(cpu.lr, 0xFFFF_FFF1, "EXC_RETURN = return to Handler");
    assert_eq!(cpu.active_exception, 3);
    assert_eq!(cpu.sp, 0x7FE0, "nested frame on MSP");
    assert_eq!(cpu.msp, 0x7FE0, "MSP bank advanced");
    assert_eq!(cpu.psp, 0x6000, "PSP bank untouched by nested entry");
}

/// ICSR.RETTOBASE is 1 only while a single exception is active (ARMv7-M ARM
/// B3.2.4). ChibiOS reads it on interrupt exit to decide on a thread switch.
#[test]
fn rettobase_follows_nested_entry_and_return() {
    use crate::peripherals::scb::Scb;
    use crate::Peripheral;
    const RETTOBASE: u32 = 1 << 11;
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    let scb = Scb::with_vectactive(cpu.vtor.clone(), cpu.vectactive.clone());
    let icsr = || scb.read_u32(0x04).unwrap() & (RETTOBASE | 0x1FF);
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.xpsr = 0x0100_0000;
    bus.write_u16(0x2000, 0x4770).unwrap(); // bx lr
    bus.write_u16(0x3000, 0x4770).unwrap();
    assert_eq!(icsr(), 0, "Thread mode");

    take_exception(&mut cpu, &mut bus, 11, 0x2000);
    assert_eq!(icsr(), RETTOBASE | 11, "one active exception");
    take_exception(&mut cpu, &mut bus, 3, 0x3000);
    assert_eq!(icsr(), 3, "HardFault preempts SVCall");

    let cfg = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(icsr(), RETTOBASE | 11, "back in SVCall");
    cpu.lr = 0xFFFF_FFF9;
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(icsr(), 0, "back in Thread mode");
}

#[test]
fn exception_round_trip_from_psp_restores_state() {
    // Enter from thread/PSP, BX LR back, PSP + registers restored exactly.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.control = 0x2; // thread/PSP
    cpu.sp = 0x6000; // PSP active
    cpu.msp = 0x8000;
    cpu.r0 = 0xA0;
    cpu.r1 = 0xA1;
    cpu.r2 = 0xA2;
    cpu.r3 = 0xA3;
    cpu.r12 = 0xAC;
    cpu.lr = 0x1000_0001;
    cpu.xpsr = 0x0100_0000;

    // Handler at 0x2000 is a single BX LR (0x4770).
    bus.write_u16(0x2000, 0x4770).unwrap();
    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_eq!(cpu.active_exception, 16);
    assert_eq!(cpu.sp, 0x8000, "in handler on MSP");

    // Execute BX LR (EXC_RETURN).
    let cfg = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();

    assert_eq!(cpu.active_exception, 0, "back to thread mode");
    assert_eq!(cpu.sp, 0x6000, "PSP restored");
    assert_eq!(cpu.control & 0x2, 0x2, "still thread/PSP");
    assert_eq!(cpu.pc, 0x1000, "PC restored from frame");
    assert_eq!(cpu.r0, 0xA0);
    assert_eq!(cpu.r1, 0xA1);
    assert_eq!(cpu.r2, 0xA2);
    assert_eq!(cpu.r3, 0xA3);
    assert_eq!(cpu.r12, 0xAC);
    assert_eq!(cpu.lr, 0x1000_0001, "LR restored from frame");
}

#[test]
fn exception_return_to_msp_restores_msp() {
    // EXC_RETURN 0xFFFFFFF9 returns to thread/MSP.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.control = 0x0; // thread/MSP
    cpu.sp = 0x8000;
    bus.write_u16(0x2000, 0x4770).unwrap(); // BX LR
    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_eq!(cpu.lr, 0xFFFF_FFF9);

    let cfg = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.active_exception, 0);
    assert_eq!(cpu.sp, 0x8000, "MSP restored");
    assert_eq!(cpu.control & 0x2, 0, "SPSEL stays MSP");
}

#[test]
fn wfi_decodes_and_retires_like_nop() {
    // 0xBF30 must decode to the dedicated WFI variant (not the hint-space
    // Nop) and, with no wake event pending, arm the sleep flag while still
    // advancing PC like any 16-bit hint.
    assert_eq!(decode_thumb_16(0xBF30), Instruction::Wfi);
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    run_test_instr(&mut cpu, &mut bus, 0xBF30, false); // WFI
    assert_eq!(cpu.pc, 0x1002, "WFI advances PC like a NOP");
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_some(),
        "WFI with no pending event arms idle sleep"
    );
}

#[test]
fn wfi_is_nop_when_wake_already_pending() {
    // If a wake-up event is already pending when WFI retires, WFI completes
    // as a plain NOP and never arms sleep. PRIMASK is set only so the
    // pending IRQ isn't taken before the WFI retires — this isolates the
    // WFI arm's wake-pending branch.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.primask = true;
    cpu.set_exception_pending(16); // IRQ0 pending (priority 0xFF < 256)
    run_test_instr(&mut cpu, &mut bus, 0xBF30, false); // WFI
    assert_eq!(cpu.pc, 0x1002, "WFI retires like a NOP");
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_none(),
        "an already-pending wake event means WFI does not arm sleep"
    );
}

#[test]
fn wfi_wakes_and_takes_exception_when_primask_clear() {
    // WFI with nothing pending sleeps; a subsequently-pended exception is a
    // wake event (budget clears), and with PRIMASK clear the next step
    // vectors into the handler.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    bus.write_u16(0x1000, 0xBF30).unwrap(); // WFI
    let cfg = bus.config.clone();

    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, 0x1002, "WFI retires like a NOP");
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_some(),
        "core is sleeping"
    );

    // SysTick (exception 15) pends while the core sleeps.
    bus.write_u32(15 * 4, 0x5000 | 1).unwrap(); // VTOR=0 → vector[15]
    cpu.set_exception_pending(15);
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_none(),
        "a pended exception wakes the core"
    );

    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(
        cpu.active_exception, 15,
        "PRIMASK clear → the exception is taken"
    );
    assert_eq!(cpu.pc, 0x5000, "vectored into the SysTick handler");
}

#[test]
fn wfi_primask_set_wakes_without_taking() {
    // The canonical `__disable_irq(); wfi();` idle pattern: PRIMASK is set,
    // so a pended exception must WAKE the core (budget clears) but must NOT
    // be taken — the core falls through to the instruction after WFI and the
    // exception stays pending.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.primask = true; // __disable_irq()
    bus.write_u16(0x1000, 0xBF30).unwrap(); // WFI
    bus.write_u16(0x1002, 0xBF00).unwrap(); // NOP (the fall-through target)
    let cfg = bus.config.clone();

    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(cpu.pc, 0x1002);
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_some(),
        "core sleeps even with PRIMASK set"
    );

    bus.write_u32(15 * 4, 0x5000 | 1).unwrap();
    cpu.set_exception_pending(15);
    assert!(
        cpu.idle_fast_forward_budget(&bus).is_none(),
        "wake-on-pend fires despite PRIMASK"
    );

    cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    assert_eq!(
        cpu.active_exception, 0,
        "PRIMASK blocks entry: the exception is NOT taken"
    );
    assert_eq!(cpu.pc, 0x1004, "core falls through past the WFI");
    assert!(
        cpu.pending_exceptions[0] & (1 << 15) != 0,
        "the masked exception stays pending"
    );
}

/// Build the minimal `WFI; b .-2` idle loop on a real `SystemBus` and run it
/// with the legacy walk disabled so idle fast-forward is legal.
fn wfi_idle_machine(ff: bool) -> Machine<CortexM> {
    let mut bus = SystemBus::new();
    bus.write_u16(0x0, 0xBF30).unwrap(); // WFI
    bus.write_u16(0x2, 0xE7FD).unwrap(); // B -> 0x0
    let mut cpu = CortexM::new();
    cpu.pc = 0x0;
    cpu.sp = 0x8000;
    let mut machine = Machine::new(cpu, bus);
    machine.config.idle_fast_forward_enabled = ff;
    machine.bus.legacy_walk_disabled = true;
    machine
}

#[test]
fn wfi_fast_forward_is_off_by_default() {
    use crate::DebugControl;
    let mut machine = wfi_idle_machine(false);
    machine.run(Some(10)).unwrap();
    assert_eq!(machine.total_cycles, 10);
    assert_eq!(
        machine.step_profile().cpu_instructions,
        10,
        "without fast-forward every idle cycle retires an instruction"
    );
}

#[test]
fn wfi_fast_forward_skips_cpu_work_when_enabled() {
    // Requires the idle fast-forward machinery (event-scheduler feature),
    // which the `--workspace` and `--features event-scheduler` CI lanes
    // build. Determinism: total_cycles is identical to the off case; only
    // the retired-instruction count drops.
    use crate::DebugControl;
    let mut off = wfi_idle_machine(false);
    off.run(Some(10)).unwrap();

    let mut on = wfi_idle_machine(true);
    on.run(Some(10)).unwrap();

    assert_eq!(
        on.total_cycles, off.total_cycles,
        "idle fast-forward must not change total_cycles"
    );
    assert_eq!(on.total_cycles, 10);
    if cfg!(feature = "event-scheduler") {
        assert!(
            on.step_profile().cpu_instructions < off.step_profile().cpu_instructions,
            "fast-forwarded cycles should not retire CPU instructions"
        );
    }
}

#[test]
fn boxed_cortexm_batch_preserves_idle_fast_forward_escape() {
    // The `Box<dyn Cpu>` forwarding must still leave the batch loop at WFI so
    // the machine can fast-forward (the WASM runtime holds a boxed CPU).
    use crate::DebugControl;
    let mut bus = SystemBus::new();
    bus.write_u16(0x0, 0xBF30).unwrap(); // WFI
    bus.write_u16(0x2, 0xE7FD).unwrap(); // B -> 0x0
    let mut cpu = CortexM::new();
    cpu.pc = 0x0;
    cpu.sp = 0x8000;
    let mut machine = Machine::new(Box::new(cpu) as Box<dyn Cpu>, bus);
    machine.config.idle_fast_forward_enabled = true;
    machine.bus.legacy_walk_disabled = true;
    machine.run(Some(10)).unwrap();
    assert_eq!(machine.total_cycles, 10);
    if cfg!(feature = "event-scheduler") {
        assert!(
            machine.step_profile().cpu_instructions < 10,
            "boxed CPU path should still leave the batch loop at WFI"
        );
    }
}

/// Exception entry with a stack pointer near zero must WRAP the frame, not
/// panic.
///
/// `frame_ptr = sp.wrapping_sub(32)` already wraps — it always has. The
/// eight stacking stores then computed `frame_ptr + 4 .. + 28` with plain
/// `+`, so a frame pointer that has wrapped past 0 overflowed `u32` on the
/// fifth store. Under `[profile.release] overflow-checks = true` that is a
/// PANIC inside the simulator on perfectly legal guest input: any firmware
/// whose SP has run down past the bottom of its stack (0x10 here) and then
/// takes an exception. Real hardware wraps the address and faults on the
/// access, or writes wherever the wrapped address lands; it does not stop
/// the machine.
#[test]
fn armv7m_exception_entry_wraps_the_stack_frame_instead_of_overflowing() {
    let mut bus = MockBus::new();
    let mut cpu = CortexM::new();
    cpu.pc = 0x1000;
    // A stack pointer 0x10 above zero: the 32-byte frame does not fit
    // below it, so `frame_ptr` wraps to 0xFFFF_FFF0.
    cpu.sp = 0x10;
    cpu.r0 = 0xA0A0_A0A0;
    cpu.r12 = 0xCCCC_CCCC;
    // PendSV (exception 14): priority 0 from SHPR3, no NVIC ISPR to consult.
    // Through the setter: ICSR.PENDSVSET also raises the live PENDSV flag,
    // and arbitration drops a pending bit that the flag does not back.
    crate::Cpu::set_exception_pending(&mut cpu, 14);
    // Vector table entry for PendSV.
    bus.write_u32(0x38, 0x2001).unwrap();

    let config = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &config).unwrap();

    assert_eq!(
        cpu.msp, 0xFFFF_FFF0,
        "frame pointer must wrap, not saturate"
    );
    // R0 lands below the wrap, R12 lands above it: 0xFFFF_FFF0 + 16 == 0.
    assert_eq!(bus.read_u32(0xFFFF_FFF0).unwrap(), 0xA0A0_A0A0);
    assert_eq!(bus.read_u32(0x0000_0000).unwrap(), 0xCCCC_CCCC);
    assert_eq!(cpu.pc, 0x2000, "PendSV handler must be entered");
}

/// The matching unstacking path: exception return from a frame whose
/// pointer is near the top of the address space.
///
/// `frame_ptr + 4 .. + 32` had the same plain `+`. The stack pointer being
/// restored is whatever the guest put in MSP/PSP, so this is reachable
/// from a single `MSR MSP, Rn` — or from the wrapped frame the entry path
/// above leaves behind.
#[test]
fn armv7m_exception_return_wraps_the_stack_frame_instead_of_overflowing() {
    let mut bus = MockBus::new();
    let mut cpu = CortexM::new();
    cpu.active_exception = 14;
    cpu.sp = 0xFFFF_FFF0;
    bus.write_u32(0xFFFF_FFF0, 0x1111_1111).unwrap(); // r0
    bus.write_u32(0x0000_0000, 0x2222_2222).unwrap(); // r12, after the wrap
    bus.write_u32(0x0000_0008, 0x0000_3001).unwrap(); // stacked PC

    // 0xFFFF_FFF9 = return to Thread mode on MSP.
    cpu.exception_return(0xFFFF_FFF9, &mut bus).unwrap();

    assert_eq!(cpu.r0, 0x1111_1111);
    assert_eq!(cpu.r12, 0x2222_2222);
    assert_eq!(cpu.pc, 0x0000_3000);
    assert_eq!(cpu.msp, 0x0000_0010, "SP must advance by 32 with a wrap");
}

/// A branch executed from the top of the low half of the address space.
///
/// The target was computed as `(self.pc as i32 + 4 + offset) as u32`. At
/// PC 0x7FFF_FFFC the `+ 4` alone overflows `i32`, so the instruction
/// panicked before the offset was even applied. 0x6000_0000-0x9FFF_FFFF is
/// ordinary executable external RAM in the ARMv7-M memory map, so this is
/// legal guest code, and the ARM result is the wrapped 32-bit address.
#[test]
fn armv7m_branch_wraps_at_the_signed_pc_boundary() {
    for (name, encoding, pc, expected) in [
        // B #0 at the i32 boundary: 0x7FFF_FFFC + 4 + 0.
        ("b", 0xE000u16, 0x7FFF_FFFCu32, 0x8000_0000u32),
        // BEQ #0 with Z set, same boundary.
        ("beq", 0xD000u16, 0x7FFF_FFFCu32, 0x8000_0000u32),
    ] {
        let mut bus = MockBus::new();
        let mut cpu = CortexM::new();
        cpu.pc = pc;
        cpu.xpsr |= 1 << 30; // Z = 1, so the conditional branch is taken.
        bus.write_u16(pc as u64, encoding).unwrap();
        let config = bus.config.clone();
        cpu.step_internal(&mut bus, &[], &config).unwrap();
        assert_eq!(cpu.pc, expected, "{name} must wrap to {expected:#010x}");
    }
}

#[test]
fn test_vfp_fpscr_fz_flushes_denormal_inputs_and_results() {
    // 2^-64 and 2^-85 are both normal; their product is exactly 2^-149,
    // the smallest positive denormal (0x0000_0001).
    let two_pow_m64 = 0x1F80_0000u32;
    let two_pow_m85 = 0x1500_0000u32;
    // Actual denormal operands: 2^-149 and 2^-148.
    let denorm_min = 0x0000_0001u32;
    let denorm_two = 0x0000_0002u32;

    // FZ off: denormal inputs survive and the denormal result is exact.
    assert_eq!(
        vfp_binop(VfpBinOp::Mul, two_pow_m64, two_pow_m85, 0),
        0x0000_0001,
        "2^-64 * 2^-85 = 2^-149 (denormal) with FZ off"
    );
    // FZ on: denormal result flushed to +0.
    assert_eq!(
        vfp_binop(VfpBinOp::Mul, two_pow_m64, two_pow_m85, FPSCR_FZ),
        0x0000_0000,
        "denormal result flushes to zero under FZ"
    );
    // FZ off: denormal inputs add exactly.
    assert_eq!(
        vfp_binop(VfpBinOp::Add, denorm_min, denorm_two, 0),
        0x0000_0003,
        "2^-149 + 2^-148 with FZ off"
    );
    // FZ on: denormal *inputs* flush before the op, so the sum is +0
    // rather than 0x0000_0003.
    assert_eq!(
        vfp_binop(VfpBinOp::Add, denorm_min, denorm_two, FPSCR_FZ),
        0x0000_0000,
        "denormal inputs flush before the add under FZ"
    );
    // The flush keeps the operand's sign.
    assert_eq!(
        vfp_binop(
            VfpBinOp::Add,
            denorm_min | 0x8000_0000,
            denorm_two | 0x8000_0000,
            FPSCR_FZ
        ),
        0x8000_0000,
        "flushed denormals keep their sign"
    );
    // Normal operands/results are untouched by FZ.
    assert_eq!(
        vfp_binop(
            VfpBinOp::Add,
            (1.5f32).to_bits(),
            (2.25f32).to_bits(),
            FPSCR_FZ
        ),
        (3.75f32).to_bits()
    );
}

#[test]
fn test_vfp_fpscr_dn_and_nan_payload_canonicalization() {
    let qnan_aa = 0x7FC0_AAAAu32;
    let qnan_bb = 0x7FC0_BBBBu32;
    let snan = 0x7F80_0001u32;
    let one = (1.0f32).to_bits();

    // Default: the first NaN operand wins, quieted, payload preserved.
    assert_eq!(
        vfp_binop(VfpBinOp::Add, qnan_aa, qnan_bb, 0),
        qnan_aa,
        "first NaN operand propagates"
    );
    assert_eq!(
        vfp_binop(VfpBinOp::Add, qnan_bb, qnan_aa, 0),
        qnan_bb,
        "operand order decides, not the payload value"
    );
    assert_eq!(
        vfp_binop(VfpBinOp::Mul, snan, one, 0),
        0x7FC0_0001,
        "a signaling NaN is quieted, payload preserved"
    );
    assert_eq!(
        vfp_binop(VfpBinOp::Sub, one, snan, 0),
        0x7FC0_0001,
        "the second operand propagates when the first is not NaN"
    );

    // DN: every NaN result becomes the ARM default NaN.
    assert_eq!(
        vfp_binop(VfpBinOp::Add, qnan_aa, qnan_bb, FPSCR_DN),
        VFP_DEFAULT_NAN
    );
    assert_eq!(
        vfp_binop(VfpBinOp::Mul, snan, one, FPSCR_DN),
        VFP_DEFAULT_NAN
    );

    // Invalid operation with no NaN input: default quiet NaN (sign
    // clear). Host FPUs may synthesize 0xFFC0_0000 here; the model must
    // not leak that.
    assert_eq!(
        vfp_binop(
            VfpBinOp::Mul,
            (0.0f32).to_bits(),
            f32::INFINITY.to_bits(),
            0
        ),
        VFP_DEFAULT_NAN,
        "0 * inf is an invalid op with no NaN operand"
    );
    assert_eq!(
        vfp_binop(
            VfpBinOp::Sub,
            f32::INFINITY.to_bits(),
            f32::INFINITY.to_bits(),
            0
        ),
        VFP_DEFAULT_NAN,
        "inf - inf is an invalid op with no NaN operand"
    );
}

#[test]
fn test_vfp_fma_honors_fz_and_dn() {
    // Normal operands whose fused product is the smallest denormal.
    let two_pow_m64 = 0x1F80_0000u32;
    let two_pow_m85 = 0x1500_0000u32;
    let one = (1.0f32).to_bits();

    // Fused (2^-64 * 2^-85) + 0 = 2^-149 with FZ off.
    assert_eq!(
        vfp_fma(two_pow_m64, two_pow_m85, 0, false, false, 0),
        0x0000_0001
    );
    // FZ on: the denormal product flushes to zero before the addend.
    assert_eq!(
        vfp_fma(two_pow_m64, two_pow_m85, 0, false, false, FPSCR_FZ),
        0x0000_0000
    );
    // DN on: NaN operand result is the default NaN.
    assert_eq!(
        vfp_fma(0x7FC0_1234, one, one, false, false, FPSCR_DN),
        VFP_DEFAULT_NAN
    );
}

#[test]
fn test_thumb2_vfp_fpscr_modes_apply_to_instructions() {
    // VADD.F32 S2, S0, S1 with FPSCR.FZ/DN written straight into the
    // core state. Pins the interpreter wiring, not just the helper.
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.fpu_s[0] = 0x0000_0001; // 2^-149 (denormal)
    cpu.fpu_s[1] = 0x0000_0002; // 2^-148 (denormal)
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE30, 2, 0, 1, 0),
        true,
    );
    assert_eq!(
        cpu.fpu_s[2], 0x0000_0003,
        "VADD without FZ: exact denormal sum"
    );

    cpu.fpu_s[2] = 0;
    cpu.fpscr = FPSCR_FZ;
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE30, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], 0, "VADD with FZ: denormal inputs flush");

    cpu.fpu_s[0] = 0x7FC0_AAAA;
    cpu.fpu_s[1] = (1.0f32).to_bits();
    cpu.fpscr = FPSCR_DN;
    run_test_instr(
        &mut cpu,
        &mut bus,
        vfp_arith_encoding(0xEE30, 2, 0, 1, 0),
        true,
    );
    assert_eq!(cpu.fpu_s[2], VFP_DEFAULT_NAN, "VADD with DN: default NaN");
}

// Encodings independently generated with GNU arm-none-eabi-as -mcpu=cortex-m4
// from the source listed in docs/architecture/cortex-m-dsp-recovery.md.
#[test]
fn dsp_recovery_word_dual_and_topword_known_results() {
    // Rn = high 3, low -2; Rm = high -5, low 7; Ra = 11.
    // The full-word signed Rn is 262142 and Rm is -327673.
    for (encoding, expected) in [
        (0xFB31_F002, 27i32), // SMULWB: floor(262142 * 7 / 65536)
        (0xFB31_F012, -20),   // SMULWT: floor(262142 * -5 / 65536)
        (0xFB31_3002, 38),    // SMLAWB
        (0xFB31_3012, -9),    // SMLAWT
        (0xFB21_F002, -29),   // SMUAD: -14 + -15
        (0xFB21_F012, 31),    // SMUADX: 10 + 21
        (0xFB41_F002, 1),     // SMUSD: -14 - -15
        (0xFB41_F012, -11),   // SMUSDX: 10 - 21
        (0xFB21_3002, -18),   // SMLAD
        (0xFB21_3012, 42),    // SMLADX
        (0xFB41_3002, 12),    // SMLSD
        (0xFB41_3012, 0),     // SMLSDX
        (0xFB51_F002, -20),   // SMMUL
        (0xFB51_F012, -20),   // SMMULR
        (0xFB51_3002, -9),    // SMMLA
        (0xFB51_3012, -9),    // SMMLAR
        (0xFB61_3002, 30),    // SMMLS: floor(11 - negative noninteger product)
        (0xFB61_3012, 31),    // SMMLSR
    ] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.r0 = 0xDEAD_BEEF;
        cpu.r1 = 0x0003_FFFE;
        cpu.r2 = 0xFFFB_0007;
        cpu.r3 = 11;
        let flags = cpu.xpsr | 0xF80F_0000; // NZCVQ + GE must survive.
        cpu.xpsr = flags;
        run_test_instr(&mut cpu, &mut bus, encoding, true);
        assert_eq!(cpu.r0 as i32, expected, "opcode {encoding:08x}");
        assert_eq!(cpu.pc, 4);
        assert_eq!(cpu.xpsr, flags, "opcode {encoding:08x} changed flags");
    }
}

#[test]
fn dsp_recovery_long_multiply_halves_and_exchange() {
    for (encoding, product) in [
        (0xFBC1_0382, -14i64), // SMLALBB
        (0xFBC1_0392, 10),     // SMLALBT
        (0xFBC1_03A2, 21),     // SMLALTB
        (0xFBC1_03B2, -15),    // SMLALTT
        (0xFBC1_03C2, -29),    // SMLALD
        (0xFBC1_03D2, 31),     // SMLALDX
        (0xFBD1_03C2, 1),      // SMLSLD
        (0xFBD1_03D2, -11),    // SMLSLDX
    ] {
        for accumulator in [0u64, 0xFFFF_FFF0, u64::MAX, 0x7FFF_FFFF_FFFF_FFFF] {
            let mut cpu = CortexM::new();
            let mut bus = MockBus::new();
            cpu.r0 = accumulator as u32;
            cpu.r3 = (accumulator >> 32) as u32;
            cpu.r1 = 0x0003_FFFE;
            cpu.r2 = 0xFFFB_0007;
            let flags = cpu.xpsr | 0xF80F_0000;
            cpu.xpsr = flags;
            run_test_instr(&mut cpu, &mut bus, encoding, true);
            let actual = ((cpu.r3 as u64) << 32) | cpu.r0 as u64;
            assert_eq!(
                actual,
                accumulator.wrapping_add(product as u64),
                "{encoding:08x}"
            );
            assert_eq!(cpu.xpsr, flags);
        }
    }
}

#[test]
fn dsp_recovery_q_overflow_and_cancellation() {
    for (encoding, rn, rm, ra, expected, overflow) in [
        // Existing SMLABB must set sticky Q on signed accumulation overflow.
        (0xFB11_3002, 1, 1, 0x7FFF_FFFF, 0x8000_0000, true),
        // SMLAWB: truncation before accumulation, positive and negative overflow.
        (0xFB31_3002, 0x10000, 1, 0x7FFF_FFFF, 0x8000_0000, true),
        (0xFB31_3002, 0xFFFF0000, 1, 0x8000_0000, 0x7FFF_FFFF, true),
        // SMUAD can overflow without an accumulator.
        (0xFB21_F002, 0x80008000, 0x80008000, 0, 0x8000_0000, true),
        // SMLAD: intermediate 2^31 is cancelled by -1. Only FINAL result sets Q.
        (
            0xFB21_3002,
            0x80008000,
            0x80008000,
            0xFFFF_FFFF,
            0x7FFF_FFFF,
            false,
        ),
        (0xFB41_3002, 1, 1, 0x7FFF_FFFF, 0x8000_0000, true),
    ] {
        for initial_q in [false, true] {
            let mut cpu = CortexM::new();
            let mut bus = MockBus::new();
            cpu.r1 = rn;
            cpu.r2 = rm;
            cpu.r3 = ra;
            let base = cpu.xpsr | 0xA0050000;
            cpu.xpsr = base | ((initial_q as u32) << 27);
            run_test_instr(&mut cpu, &mut bus, encoding, true);
            assert_eq!(cpu.r0, expected, "{encoding:08x}");
            assert_eq!(
                cpu.xpsr,
                base | (((initial_q || overflow) as u32) << 27),
                "{encoding:08x}"
            );
        }
    }
}

#[test]
fn dsp_recovery_topword_rounding_signed_extremes_and_aliasing() {
    for (encoding, expected) in [(0xFB51_F002, -1i32), (0xFB51_F012, 0)] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.r1 = u32::MAX;
        cpu.r2 = 1;
        run_test_instr(&mut cpu, &mut bus, encoding, true);
        assert_eq!(cpu.r0 as i32, expected);
    }
    // Destination aliases Rn; all sources must be read before writing.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.r1 = i32::MIN as u32;
    cpu.r2 = i32::MIN as u32;
    cpu.r3 = i32::MAX as u32;
    run_test_instr(&mut cpu, &mut bus, 0xFB51_3102, true); // SMMLA r1,r1,r2,r3
    assert_eq!(cpu.r1, 0xBFFF_FFFF);
    assert_eq!(cpu.xpsr & (1 << 27), 0, "Top-word multiply does not set Q");
}

#[test]
fn dsp_recovery_reserved_encodings_remain_unknown() {
    use crate::decoder::{decode_thumb_32, ArmInstruction as Instruction};
    for (h1, h2) in [
        (0xFB31, 0xF022), // reserved op2 bit
        (0xFB21, 0xF042), // reserved op2 bits
        (0xFB61, 0xF002), // SMMLS has no non-accumulating form
        (0xFBC1, 0x03E2), // reserved long multiply op2
        (0xFB3D, 0xF002), // SP source
        (0xFB31, 0xFF02), // PC destination
        (0xFBC1, 0x0082), // equal destination pair
    ] {
        assert!(
            matches!(decode_thumb_32(h1, h2), Instruction::Unknown32(_, _)),
            "{h1:04x}{h2:04x}"
        );
    }
}

#[test]
fn dsp_recovery_unknown_multiplies_fault_without_register_or_pc_changes() {
    for (h1, h2) in [(0xFB61, 0xF002), (0xFB31, 0xF022)] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.r0 = 0xCAFE_BABE;
        let flags = cpu.xpsr;
        let result = cpu.exec_unknown32(&mut bus, h1, h2);
        assert!(matches!(result, Err(SimulationError::DecodeError(0))));
        assert_eq!(cpu.pc, 0);
        assert_eq!(cpu.r0, 0xCAFE_BABE);
        assert_eq!(cpu.xpsr, flags);
        assert!(cpu.pending_undef_instruction);
    }
}

#[test]
fn udf_faults_without_recording_a_decoder_gap() {
    // UDF T1 (`udf #0`) and T2 (`udf.w #0`) are defined instructions that
    // raise UNDEFINSTR. They must fault without a fidelity gap.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    crate::fidelity::reset();
    assert!(matches!(
        cpu.exec_unknown(0xDE00),
        Err(SimulationError::DecodeError(0))
    ));
    assert!(std::mem::take(&mut cpu.pending_undef_instruction));
    assert!(matches!(
        crate::decoder::decode_thumb_32(0xF7F0, 0xA000),
        crate::decoder::ArmInstruction::Unknown32(0xF7F0, 0xA000)
    ));
    assert!(matches!(
        cpu.exec_unknown32(&mut bus, 0xF7F0, 0xA000),
        Err(SimulationError::DecodeError(0))
    ));
    assert!(cpu.pending_undef_instruction);
    assert!(crate::fidelity::take().undecoded_instructions.is_empty());

    // Control: any other opcode routed here is still a decoder gap.
    cpu.pending_undef_instruction = false;
    assert!(cpu.exec_unknown(0xB100).is_err());
    assert!(cpu.pending_undef_instruction);
    assert!(crate::fidelity::take()
        .undecoded_instructions
        .contains_key(&0xB100));
}

#[test]
fn dsp_recovery_predication_and_long_destination_alias() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.r0 = 0x1234;
    cpu.r1 = 0x8000_8000;
    cpu.r2 = 0x8000_8000;
    cpu.it_state = 0x08; // IT EQ with Z clear: SMUAD must not run or set Q.
    run_test_instr(&mut cpu, &mut bus, 0xFB21_F002, true);
    assert_eq!(cpu.r0, 0x1234);
    assert_eq!(cpu.xpsr & (1 << 27), 0);
    assert_eq!(cpu.pc, 4);
    assert_eq!(cpu.it_state, 0);

    // SMLALBB r0,r3,r0,r2: aliased low accumulator/source, high carry.
    cpu.r0 = 0xFFFF_FFFF;
    cpu.r3 = 0;
    cpu.r2 = 0xFFFF; // -1 * -1 = 1, carry into high destination.
    run_test_instr(&mut cpu, &mut bus, 0xFBC0_0382, true);
    assert_eq!(cpu.r0, 0);
    assert_eq!(cpu.r3, 1);
}

/// The T16 RAM fast path must REFUSE a Thumb-32 prefix rather than cache it.
///
/// Ported from the fork's perf/cortex-m-rtx work; upstream keeps these tests in
/// this file rather than inline in cortex_m.rs, so the cherry-pick's inline
/// module was dropped and the assertion carried across by hand.
#[test]
fn t16_ram_fast_path_does_not_cache_an_unsupported_thumb32_prefix() {
    let mut cpu = CortexM::new();
    cpu.pc = 0x100;
    let mut bus = crate::bus::SystemBus::new();
    assert!(bus.flash.write_u16(0x100, 0xf000));
    assert!(bus.flash.write_u16(0x102, 0xf800));

    assert!(!cpu.try_step_t16_ram_fast(&mut bus, true));
    assert!(cpu.decode_cache[((cpu.pc >> 1) & 0x0fff) as usize].is_none());
    assert_eq!(bus.access_counts(), (0, 0, 0));
}

#[test]
fn str_fast_path_obeys_ram_policy() {
    let mut cpu = CortexM::new();
    let mut bus = crate::bus::SystemBus::new();
    assert!(
        !bus.ram.data.is_empty(),
        "SystemBus::new() must provide RAM for this test"
    );
    let ram_addr = bus.ram.base_addr as u32;
    bus.memory_policy.ram = CpuWritePolicy::Fault;
    // str r0, [r1]  (Thumb-16 0x6008)
    assert!(bus.flash.write_u16(0x100, 0x6008));
    cpu.r0 = 0xAB;
    cpu.r1 = ram_addr;
    cpu.pc = 0x100;

    // The single-instruction fast decoder is only reached from the batch
    // runner, so drive it directly: it must refuse rather than commit.
    assert!(
        !cpu.try_step_t16_ram_fast(&mut bus, true),
        "the fast decoder must defer a policy-blocked store"
    );
    assert_eq!(
        bus.ram.read_u32(u64::from(ram_addr)),
        Some(0),
        "the deferred fast path must not commit"
    );

    // The refusal defers to the slow interpreted path, which is gated: it
    // records the violation and raises a precise data fault without committing.
    let config = bus.config.clone();
    let err = cpu
        .step_internal(&mut bus, &[], &config)
        .expect_err("the gated slow path must raise a memory violation");
    assert!(matches!(
        err,
        SimulationError::MemoryViolation(a) if a == u64::from(ram_addr)
    ));
    assert_eq!(
        bus.memory_policy.violations_ram, 1,
        "the RAM policy gate must see the store (fast path must defer to the slow path)"
    );
    assert_eq!(
        bus.ram.read_u32(u64::from(ram_addr)),
        Some(0),
        "the store must not commit"
    );
}

/// Every T16 store shape in the per-op fast decoder must defer to the gated
/// slow path when the RAM policy blocks CPU stores. A committed store here
/// would bypass `memory_policy.violations_ram` entirely.
#[test]
fn t16_fast_decoder_defers_every_store_shape_under_ram_policy() {
    let mut bus = crate::bus::SystemBus::new();
    assert!(!bus.ram.data.is_empty());
    let ram_addr = bus.ram.base_addr as u32;
    // str r0,[r1]; strb r0,[r1]; strh r0,[r1]; str r0,[sp];
    // str r0,[r1,r0]; strb r0,[r1,r0]; strh r0,[r1,r0]
    // The register forms encode Rm = 0, and r0 = 0xAB, so their target is
    // ram_addr + 0xAB; the immediate forms target ram_addr.
    let cases: [(u16, u32); 7] = [
        (0x6008, 0),
        (0x7008, 0),
        (0x8008, 0),
        (0x9000, 0),
        (0x5008, 0xAB),
        (0x5408, 0xAB),
        (0x5208, 0xAB),
    ];
    for (op, target) in cases {
        let mut cpu = CortexM::new();
        bus.memory_policy.ram = CpuWritePolicy::Fault;
        cpu.r0 = 0xAB;
        cpu.r1 = ram_addr;
        cpu.sp = ram_addr;
        let pc = cpu.pc;
        let fast = cpu.execute_t16_fast_op(&mut bus, decode_thumb_16(op));
        assert!(!fast, "op {op:#06x} must defer, not commit");
        assert_eq!(cpu.pc, pc, "op {op:#06x} must not retire");
        assert_eq!(
            bus.ram.read_u32(u64::from(ram_addr.wrapping_add(target))),
            Some(0),
            "op {op:#06x} committed to RAM"
        );
        assert_eq!(
            bus.memory_policy.violations_ram, 0,
            "op {op:#06x}: the refusal itself must not record (the slow path does)"
        );
    }
}

/// `vldr s0, [pc, #0]` reads Align(PC+4, 4). The address of the instruction
/// itself is 4 bytes too low and lands on the opcode, not the literal.
#[test]
fn vldr_literal_uses_align_pc_plus_4() {
    let mut cpu = CortexM::new();
    enable_fpu(&mut cpu);
    let mut bus = crate::bus::SystemBus::new();
    // gas: ed9f 0a00  vldr s0, [pc, #0]
    assert!(bus.flash.write_u16(0x1000, 0xed9f));
    assert!(bus.flash.write_u16(0x1002, 0x0a00));
    assert!(bus.flash.write_u32(0x1004, 0x3f80_0000));
    cpu.pc = 0x1000;
    let config = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_eq!(cpu.fpu_s[0], 0x3f80_0000);
    assert_eq!(cpu.pc, 0x1004);
}

/// A guest store that rewrites an instruction must be what the next fetch of
/// that PC executes. The decode cache is keyed only by address, and a loader
/// that copies a second image over the same RAM then branches back there.
#[test]
fn decode_cache_observes_a_store_that_rewrites_the_instruction() {
    let mut cpu = CortexM::new();
    let mut bus = crate::bus::SystemBus::new();
    // ldr r0, [pc, #4] reads the word at 0x1008. The patched encoding
    // ldr r0, [pc, #8] reads the word at 0x100C.
    assert!(bus.flash.write_u16(0x1000, 0x4801));
    assert!(bus.flash.write_u16(0x1002, 0xbf00));
    assert!(bus.flash.write_u32(0x1008, 0x1111_1111));
    assert!(bus.flash.write_u32(0x100c, 0x2222_2222));
    assert!(bus.flash.write_u16(0x1100, 0x801a)); // strh r2, [r3, #0]
    let config = bus.config.clone();
    assert!(config.decode_cache_enabled);

    cpu.pc = 0x1000;
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_eq!(cpu.r0, 0x1111_1111);
    let idx = ((0x1000u32 >> 1) & 0x0fff) as usize;
    assert!(cpu.decode_cache[idx].is_some());

    cpu.r2 = 0x4802;
    cpu.r3 = 0x1000;
    cpu.pc = 0x1100;
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_eq!(bus.flash.read_u16(0x1000), Some(0x4802));

    cpu.pc = 0x1000;
    cpu.r0 = 0;
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_eq!(
        cpu.r0, 0x2222_2222,
        "decode cache executed the instruction from before the store"
    );
}

// ── Generic T16 block execution vs the reference interpreter ─────────────
//
// Ported from the fork's perf/cortex-m-rtx work. Upstream keeps Cortex-M tests
// in this file rather than inline in cortex_m.rs, so the cherry-picks' inline
// `mod tests` was dropped and these assertions were carried across by hand —
// a rewrite that keeps the prose and drops the assertion is the failure mode
// this note exists to prevent.

#[test]
fn coalesced_t16_self_branch_matches_repeated_interpretation() {
    const PC: u32 = 0x100;
    const BRANCH_TO_SELF: u16 = 0xe7fe;
    fn fixture() -> (CortexM, crate::bus::SystemBus) {
        let mut cpu = CortexM::new();
        cpu.pc = PC;
        cpu.r0 = 0x1234_5678;
        cpu.decode_cache[((PC >> 1) & 0x0fff) as usize] = Some(DecodeCacheEntry {
            tag: PC,
            instruction: decode_thumb_16(BRANCH_TO_SELF),
            opcode: u32::from(BRANCH_TO_SELF),
            pc_increment: 2,
            cycles: 1,
        });
        let mut bus = crate::bus::SystemBus::new();
        assert!(bus.flash.write_u16(u64::from(PC), BRANCH_TO_SELF));
        (cpu, bus)
    }
    let (mut fast, _) = fixture();
    let (mut reference, mut reference_bus) = fixture();

    assert_eq!(fast.run_t16_self_branch(1_000), 1_000);
    for _ in 0..1_000 {
        let config = reference_bus.config.clone();
        reference
            .step_internal(&mut reference_bus, &[], &config)
            .unwrap();
    }
    assert_eq!(fast.pc, reference.pc);
    assert_eq!(fast.xpsr, reference.xpsr);
    assert_eq!(fast.r0, reference.r0);

    fast.decode_cache[((PC >> 1) & 0x0fff) as usize]
        .as_mut()
        .unwrap()
        .opcode = 0xe000;
    assert_eq!(fast.run_t16_self_branch(1_000), 0);
    assert_eq!(fast.run_t16_self_branch(0), 0);
}

#[test]
fn coalesced_t16_store_spin_matches_compiler_loop_from_every_phase_and_budget() {
    const BASE: u64 = 0x100;
    // str r0,[sp]; mov r1,sp; adds r0,r0,#1; b BASE
    const PROGRAM: [u16; 4] = [0x9000, 0x4669, 0x1c40, 0xe7fb];

    fn fixture() -> (CortexM, crate::bus::SystemBus) {
        let mut cpu = CortexM::new();
        cpu.pc = BASE as u32;
        cpu.sp = 0x2000_0100;
        cpu.r0 = 1;
        let mut bus = crate::bus::SystemBus::new();
        for (i, op) in PROGRAM.iter().enumerate() {
            let pc = BASE as u32 + (i as u32 * 2);
            assert!(bus.flash.write_u16(u64::from(pc), *op));
            cpu.decode_cache[((pc >> 1) & 0x0fff) as usize] = Some(DecodeCacheEntry {
                tag: pc,
                instruction: decode_thumb_16(*op),
                opcode: u32::from(*op),
                pc_increment: 2,
                cycles: 1,
            });
        }
        (cpu, bus)
    }

    for prefix in 0..4 {
        for budget in 8..20 {
            let (mut fast, mut fast_bus) = fixture();
            let (mut reference, mut reference_bus) = fixture();
            for _ in 0..prefix {
                let fast_config = fast_bus.config.clone();
                fast.step_internal(&mut fast_bus, &[], &fast_config)
                    .unwrap();
                let reference_config = reference_bus.config.clone();
                reference
                    .step_internal(&mut reference_bus, &[], &reference_config)
                    .unwrap();
            }

            assert_eq!(
                fast.run_t16_store_spin(&mut fast_bus, budget),
                budget,
                "prefix {prefix}, budget {budget}"
            );
            for _ in 0..budget {
                let config = reference_bus.config.clone();
                reference
                    .step_internal(&mut reference_bus, &[], &config)
                    .unwrap();
            }

            let label = format!("prefix {prefix}, budget {budget}");
            assert_eq!(fast.pc, reference.pc, "{label}");
            assert_eq!(
                (fast.r0, fast.r1, fast.sp),
                (reference.r0, reference.r1, reference.sp),
                "{label}"
            );
            assert_eq!(fast.xpsr, reference.xpsr, "{label}");
            assert_eq!(
                fast_bus.ram.read_u32(0x2000_0100),
                reference_bus.ram.read_u32(0x2000_0100),
                "{label}"
            );
            assert_eq!(
                fast_bus.access_counts(),
                reference_bus.access_counts(),
                "{label}"
            );
        }
    }

    let (mut outside, mut outside_bus) = fixture();
    outside.sp = 0x1000;
    assert_eq!(outside.run_t16_store_spin(&mut outside_bus, 40), 0);
    assert_eq!(outside.pc, BASE as u32);
    assert_eq!(outside_bus.access_counts(), (0, 0, 0));

    let (mut alias, mut alias_bus) = fixture();
    // MOV r0,sp would replace the counter between its store and add. The
    // closed-form recurrence deliberately refuses that aliasing shape.
    alias.decode_cache[(((BASE + 2) >> 1) & 0x0fff) as usize]
        .as_mut()
        .unwrap()
        .opcode = 0x4668;
    assert_eq!(alias.run_t16_store_spin(&mut alias_bus, 40), 0);
    assert_eq!(alias_bus.access_counts(), (0, 0, 0));
}

/// The coalesced store-spin fold writes RAM through its closed-form
/// recurrence, not through the bus, so it must refuse entirely when the CPU
/// write policy makes the store illegal. The caller then falls back to
/// per-instruction stepping, where the gated slow path records the fault.
#[test]
fn store_spin_refuses_under_ram_policy() {
    const BASE: u64 = 0x100;
    // str r0,[sp]; mov r1,sp; adds r0,r0,#1; b BASE
    const PROGRAM: [u16; 4] = [0x9000, 0x4669, 0x1c40, 0xe7fb];

    fn fixture() -> (CortexM, crate::bus::SystemBus) {
        let mut cpu = CortexM::new();
        cpu.pc = BASE as u32;
        cpu.sp = 0x2000_0100;
        cpu.r0 = 1;
        let mut bus = crate::bus::SystemBus::new();
        for (i, op) in PROGRAM.iter().enumerate() {
            let pc = BASE as u32 + (i as u32 * 2);
            assert!(bus.flash.write_u16(u64::from(pc), *op));
            cpu.decode_cache[((pc >> 1) & 0x0fff) as usize] = Some(DecodeCacheEntry {
                tag: pc,
                instruction: decode_thumb_16(*op),
                opcode: u32::from(*op),
                pc_increment: 2,
                cycles: 1,
            });
        }
        (cpu, bus)
    }

    let (mut cpu, mut bus) = fixture();
    bus.memory_policy.ram = CpuWritePolicy::Fault;
    assert_eq!(
        cpu.run_t16_store_spin(&mut bus, 40),
        0,
        "the fold must refuse rather than commit a policy-blocked store"
    );
    assert_eq!(
        bus.ram.read_u32(0x2000_0100),
        Some(0),
        "the refused fold must not write RAM"
    );
    assert_eq!(bus.access_counts(), (0, 0, 0));

    // The fallback per-instruction step goes through the gated slow path and
    // must record the violation without committing the store.
    let config = bus.config.clone();
    let err = cpu
        .step_internal(&mut bus, &[], &config)
        .expect_err("the gated slow path must raise a memory violation");
    assert!(matches!(err, SimulationError::MemoryViolation(0x2000_0100)));
    assert_eq!(bus.memory_policy.violations_ram, 1);
    assert_eq!(bus.ram.read_u32(0x2000_0100), Some(0));
}

/// The coalesced ADDS/STR/LDR/B fold commits its word store through a
/// closed-form recurrence, not through the bus, so it must refuse entirely
/// under a non-Allow RAM policy, exactly like the store-spin fold.
#[test]
fn ram_fast_coalescer_refuses_under_ram_policy() {
    const BASE: u64 = 0x100;
    const RAM: u64 = 0x2000_0000;
    // adds r0,#1; str r0,[r1]; ldr r2,[r1]; b BASE
    const PROGRAM: [u16; 4] = [0x3001, 0x6008, 0x680a, 0xe7fb];

    fn fixture() -> (CortexM, crate::bus::SystemBus) {
        let mut cpu = CortexM::new();
        cpu.pc = BASE as u32;
        cpu.r0 = 0;
        cpu.r1 = RAM as u32;
        let mut bus = crate::bus::SystemBus::new();
        for (i, op) in PROGRAM.iter().enumerate() {
            let pc = BASE as u32 + (i as u32 * 2);
            assert!(bus.flash.write_u16(u64::from(pc), *op));
            cpu.decode_cache[((pc >> 1) & 0x0fff) as usize] = Some(DecodeCacheEntry {
                tag: pc,
                instruction: decode_thumb_16(*op),
                opcode: u32::from(*op),
                pc_increment: 2,
                cycles: 1,
            });
        }
        (cpu, bus)
    }

    // Default policy: the fold coalesces the whole budget into one store.
    let (mut cpu, mut bus) = fixture();
    assert_eq!(cpu.run_t16_ram_fast(&mut bus, 40, true), 40);
    assert_eq!(bus.ram.read_u32(RAM), Some(10));

    let (mut cpu, mut bus) = fixture();
    bus.memory_policy.ram = CpuWritePolicy::Fault;
    assert_eq!(
        cpu.run_t16_ram_fast(&mut bus, 40, true),
        0,
        "the fold must refuse rather than commit a policy-blocked store"
    );
    assert_eq!(
        bus.ram.read_u32(RAM),
        Some(0),
        "the refused fold must not write RAM"
    );
    assert_eq!(bus.access_counts(), (0, 0, 0));
}

#[test]
fn generic_t16_block_matches_a_finite_byte_copy_loop() {
    const BASE: u64 = 0x100;
    const SOURCE: u64 = 0x2000_0100;
    const DESTINATION: u64 = 0x2000_0200;
    // ldrb r3,[r1]; adds r1,#1; strb r3,[r0]; adds r0,#1;
    // cmp r1,r2; bne BASE
    const PROGRAM: [u16; 6] = [0x780b, 0x3101, 0x7003, 0x3001, 0x4291, 0xd1f9];
    const BYTES: [u8; 4] = [0x12, 0x34, 0x56, 0x78];

    fn fixture() -> (CortexM, crate::bus::SystemBus) {
        let mut cpu = CortexM::new();
        cpu.pc = BASE as u32;
        cpu.r0 = DESTINATION as u32;
        cpu.r1 = SOURCE as u32;
        cpu.r2 = SOURCE as u32 + BYTES.len() as u32;
        let mut bus = crate::bus::SystemBus::new();
        for (i, byte) in BYTES.iter().enumerate() {
            assert!(bus.ram.write_u8(SOURCE + i as u64, *byte));
        }
        for (i, op) in PROGRAM.iter().enumerate() {
            let pc = BASE as u32 + (i as u32 * 2);
            assert!(bus.flash.write_u16(u64::from(pc), *op));
            cpu.decode_cache[((pc >> 1) & 0x0fff) as usize] = Some(DecodeCacheEntry {
                tag: pc,
                instruction: decode_thumb_16(*op),
                opcode: u32::from(*op),
                pc_increment: 2,
                cycles: 1,
            });
        }
        (cpu, bus)
    }

    let (mut fast, mut fast_bus) = fixture();
    let (mut reference, mut reference_bus) = fixture();
    let expected_instructions = PROGRAM.len() as u32 * BYTES.len() as u32;
    assert_eq!(
        fast.run_t16_fast_block(&mut fast_bus, 100),
        expected_instructions
    );
    for _ in 0..expected_instructions {
        let config = reference_bus.config.clone();
        reference
            .step_internal(&mut reference_bus, &[], &config)
            .unwrap();
    }

    assert_eq!(fast.pc, reference.pc);
    assert_eq!(
        (fast.r0, fast.r1, fast.r2, fast.r3),
        (reference.r0, reference.r1, reference.r2, reference.r3)
    );
    assert_eq!(fast.xpsr, reference.xpsr);
    for i in 0..BYTES.len() {
        assert_eq!(
            fast_bus.ram.read_u8(DESTINATION + i as u64),
            reference_bus.ram.read_u8(DESTINATION + i as u64)
        );
    }
    assert_eq!(fast_bus.access_counts(), reference_bus.access_counts());
}

// ── The RAM fast path must not out-live the bytes it decoded ──────────────
//
// Upstream reached this conclusion for the RISC-V spin recovery (23cce610,
// "invalidate restored code", with spin_reset_/spin_snapshot_restore_/
// spin_guest_store_ tests). These are the Cortex-M counterparts: a hot-loop
// fast path that caches a decoded BLOCK is wrong the moment the underlying
// code can change beneath it.

fn a_cached_nop() -> DecodeCacheEntry {
    DecodeCacheEntry {
        tag: 0x2000_0000,
        instruction: crate::decoder::arm::decode_thumb_16(0xbf00),
        opcode: 0xbf00,
        pc_increment: 2,
        cycles: 1,
    }
}

/// A restore can put DIFFERENT code at an address already decoded, so
/// `apply_snapshot` must drop both the per-instruction decode cache and the
/// whole-block cache. `reset()` always did; the restore path did not.
#[test]
fn apply_snapshot_drops_decoded_code() {
    let mut cpu = CortexM::new();
    let snapshot = cpu.snapshot();
    cpu.decode_cache[0x10] = Some(a_cached_nop());

    cpu.apply_snapshot(&snapshot);

    assert!(
        cpu.decode_cache[0x10].is_none(),
        "restored memory may hold different code at this address"
    );
    assert!(
        cpu.t16_fast_block.is_none(),
        "block cache must not survive a restore"
    );
}

/// `reset()` clears them too — the property being pinned is "every path that
/// can replace code drops the decode", not "apply_snapshot does".
#[test]
fn reset_drops_decoded_code() {
    let mut cpu = CortexM::new();
    let mut bus = crate::bus::SystemBus::new();
    cpu.decode_cache[0x20] = Some(a_cached_nop());

    cpu.reset(&mut bus).expect("reset");

    assert!(cpu.decode_cache[0x20].is_none());
    assert!(cpu.t16_fast_block.is_none());
}

/// An exception taken in the middle of an IT block must resume the block
/// with the same THEN/ELSE pattern (ITSTATE is stacked in xPSR and restored
/// on exception return, ARMv7-M B1.5.6/B1.5.8).
///
/// Measured on the NXP MCUXpresso `FLEXSPI_TransferBlocking` in the FB200
/// stock firmware: a SysTick landing after `ittee ne` made the IP read size
/// come out 0 and the driver spin forever on an empty RX FIFO.
#[test]
fn it_block_survives_an_exception_between_its_instructions() {
    let mut bus = MockBus::new();
    let mut cpu = CortexM::new();
    // SysTick vector (exception 15) -> handler at 0x2000 that returns from
    // INSIDE its own IT block, like the FB200 SysTick handler's
    // `it cc; ldmiacc.w sp!, {r4-r8, pc}`: movs r3,#0; cmp r3,#1; it cc; bxcc lr.
    bus.write_u32(0x3C, 0x2001).unwrap();
    bus.write_u16(0x2000, 0x2300).unwrap();
    bus.write_u16(0x2002, 0x2B01).unwrap();
    bus.write_u16(0x2004, 0xBF38).unwrap();
    bus.write_u16(0x2006, 0x4770).unwrap();
    cpu.sp = 0x8000;
    cpu.msp = 0x8000;
    cpu.pc = 0x1000;
    cpu.write_reg(2, 2);
    cpu.write_reg(0, 0);
    cpu.write_reg(5, 0x3000);
    bus.write_u16(0x300C, 0x0001).unwrap(); // dataSize = 1
    run_test_instr(&mut cpu, &mut bus, 0x2A02, false); // cmp r2, #2  -> Z=1
    run_test_instr(&mut cpu, &mut bus, 0xBF19, false); // ittee ne
    assert_eq!(cpu.it_state, 0x19);
    // Code of the block.
    bus.write_u16(0x1004, 0x2A03).unwrap(); // cmpne r2, #3   (skipped)
    bus.write_u16(0x1006, 0x2A01).unwrap(); // cmpne r2, #1   (skipped)
    bus.write_u16(0x1008, 0x89A8).unwrap(); // ldrheq r0, [r5, #12]
    bus.write_u16(0x100A, 0xB280).unwrap(); // uxtheq r0, r0
                                            // Take SysTick now, before the first instruction of the block.
    cpu.set_exception_pending(15);
    let cfg = bus.config.clone();
    // Entry + handler `bx lr` (exception return).
    for _ in 0..8 {
        cpu.step_internal(&mut bus, &[], &cfg).unwrap();
        if cpu.pc == 0x1004 && cpu.active_exception == 0 {
            break;
        }
    }
    assert_eq!(cpu.pc, 0x1004, "returned into the block");
    assert_eq!(cpu.it_state, 0x19, "ITSTATE restored");
    for _ in 0..4 {
        cpu.step_internal(&mut bus, &[], &cfg).unwrap();
    }
    assert_eq!(cpu.read_reg(0), 1, "ldrheq ran: the ELSE slots saw Z=1");
    assert_eq!(cpu.pc, 0x100C);
}

/// `vmov d0, r0, r1` packs two core registers into a D register and touches
/// no memory. STM32duino 3's `Print::print(float)` runs it right after
/// `__aeabi_f2d`; it used to execute as `vstmdb r1, {16 words}` and BusFault
/// at `r1 - 0x40` (0x403F_7FC0 for 31.5).
#[test]
fn vmov_two_core_registers_moves_and_stores_nothing() {
    let mut cpu = CortexM::new();
    enable_fpu(&mut cpu);
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    let v = 31.3f64.to_bits(); // both halves non-zero
    cpu.r0 = v as u32;
    cpu.r1 = (v >> 32) as u32;
    run_test_instr(&mut cpu, &mut bus, 0xEC410B10, true); // vmov d0, r0, r1
    assert_eq!(cpu.pc, 0x2004);
    assert_eq!(cpu.fpu_s[0], v as u32);
    assert_eq!(cpu.fpu_s[1], (v >> 32) as u32);
    // Only the two instruction halfwords are in memory: nothing was stored.
    assert_eq!(bus.mem.len(), 4, "vmov wrote memory: {:x?}", bus.mem.keys());
    run_test_instr(&mut cpu, &mut bus, 0xEC532B10, true); // vmov r2, r3, d0
    assert_eq!(((cpu.r3 as u64) << 32) | cpu.r2 as u64, v);

    // Single-precision pair form: vmov s4, s5, r0, r1 / vmov r2, r3, s4, s5.
    cpu.r0 = 0x1111_2222;
    cpu.r1 = 0x3333_4444;
    run_test_instr(&mut cpu, &mut bus, 0xEC410A12, true);
    assert_eq!((cpu.fpu_s[4], cpu.fpu_s[5]), (0x1111_2222, 0x3333_4444));
    run_test_instr(&mut cpu, &mut bus, 0xEC532A12, true);
    assert_eq!((cpu.r2, cpu.r3), (0x1111_2222, 0x3333_4444));
}

#[cfg(feature = "jit")]
#[test]
fn jit_gate_refuses_non_default_ram_policy() {
    let cpu = CortexM::new();
    let mut bus = crate::bus::SystemBus::new();
    assert!(cpu.jit_gate_allows(&bus, &[]));
    bus.memory_policy.ram = CpuWritePolicy::Warn;
    assert!(!cpu.jit_gate_allows(&bus, &[]));
    bus.memory_policy.ram = CpuWritePolicy::Fault;
    assert!(!cpu.jit_gate_allows(&bus, &[]));
}

#[cfg(feature = "jit")]
#[test]
fn jit_gate_refuses_an_armed_debug_watch() {
    let cpu = CortexM::new();
    let mut bus = crate::bus::SystemBus::new();
    assert!(cpu.jit_gate_allows(&bus, &[]));
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    assert!(
        !cpu.jit_gate_allows(&bus, &[]),
        "a compiled block writes raw RAM and must not bypass a watch"
    );
}

#[test]
fn test_exec_wide_strh_strb_imm() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    cpu.r12 = 0x3000;
    cpu.r3 = 0x0000_1234;
    run_test_instr(&mut cpu, &mut bus, 0xF8AC_306A, true); // strh.w r3,[r12,#106]
    assert_eq!(bus.read_u16(0x3000 + 106).unwrap(), 0x1234);
    cpu.r2 = 0x3000;
    cpu.r3 = 0x0000_00AB;
    run_test_instr(&mut cpu, &mut bus, 0xF882_3020, true); // strb.w r3,[r2,#32]
    assert_eq!(bus.read_u8(0x3000 + 32).unwrap(), 0xAB);
}

#[test]
fn test_exec_wide_ldrh_ldrb_imm() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x2000;
    bus.write_u16(0x3050, 0xBEEF).unwrap();
    cpu.r2 = 0x3000;
    run_test_instr(&mut cpu, &mut bus, 0xF8B2_3050, true); // ldrh.w r3,[r2,#80]
    assert_eq!(cpu.r3, 0xBEEF);
    bus.write_u8(0x3070, 0x5A).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0xF892_3070, true); // ldrb.w r3,[r2,#112]
    assert_eq!(cpu.r3, 0x5A);
}

/// Load Thumb halfwords at `base` and point the PC at them.
fn load_thumb(cpu: &mut CortexM, bus: &mut MockBus, base: u32, code: &[u16]) {
    for (i, hw) in code.iter().enumerate() {
        bus.write_u16(base as u64 + 2 * i as u64, *hw).unwrap();
    }
    cpu.pc = base;
}

fn step(cpu: &mut CortexM, bus: &mut MockBus) {
    cpu.step_internal(bus, &[], &bus.config.clone()).unwrap();
}

/// Armv8.1-M low-overhead loop, as GCC 13 emits it for `-mcpu=cortex-m85`
/// (Zephyr's `z_arm_interrupt_init`). Encodings from GNU as
/// `-march=armv8.1-m.main`:
///
/// ```text
///   0: 2000       movs r0, #0
///   2: 2105       movs r1, #5
///   4: f041 e001  dls  lr, r1
///   8: 3001       adds r0, #1
///   a: f00f c803  le   lr, 8
///   e: ...
/// ```
///
/// Before LOB was decoded, DLS/LE fell into the legacy branch/hint fallback
/// and were skipped, so the body ran once (r0 == 1).
#[test]
fn armv81m_dls_le_loop_runs_the_body_lr_times() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    load_thumb(
        &mut cpu,
        &mut bus,
        0x1000,
        &[
            0x2000, 0x2105, 0xF041, 0xE001, 0x3001, 0xF00F, 0xC803, 0xBF00,
        ],
    );
    for _ in 0..3 {
        step(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.lr, 5, "DLS loads the loop count");
    assert_eq!(cpu.pc, 0x1008);
    // Five iterations of ADDS + LE.
    for _ in 0..10 {
        step(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.read_reg(0), 5, "body ran LR times");
    assert_eq!(cpu.pc, 0x100E, "fell through after the last LE");
    assert_eq!(cpu.lr, 1, "LE leaves LR at 1 on exit");
}

/// WLS skips the loop when the count is zero, else loads LR and falls in.
///   e: f042 c801  wls lr, r2, 14
///  12: 3007       adds r0, #7
///  14: bf00       nop
#[test]
fn armv81m_wls_skips_a_zero_trip_loop() {
    for (count, pc_after, lr) in [(0u32, 0x1014u32, 0xAAAAu32), (3, 0x1012, 3)] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        load_thumb(
            &mut cpu,
            &mut bus,
            0x100E,
            &[0xF042, 0xC801, 0x3007, 0xBF00],
        );
        cpu.write_reg(2, count);
        cpu.lr = 0xAAAA;
        step(&mut cpu, &mut bus);
        assert_eq!(cpu.pc, pc_after, "count {count}");
        assert_eq!(cpu.lr, lr, "count {count}");
    }
}

/// `LE <label>` (no LR, F=1) branches back unconditionally and leaves LR.
///  32: f02f c817  le 8
#[test]
fn armv81m_le_without_lr_always_branches() {
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    load_thumb(&mut cpu, &mut bus, 0x1032, &[0xF02F, 0xC817]);
    cpu.lr = 1;
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 0x1008);
    assert_eq!(cpu.lr, 1);
}

/// CSEL family (Armv8.1-M), GNU as encodings. Register 15 in Rn/Rm is the
/// zero register, which is how CSET/CSETM/CINC are encoded. Zephyr's
/// `z_cbvprintf_impl` uses `csinc r3, r3, r3, eq` (ea53 9303).
#[test]
fn armv81m_csel_family_selects_and_transforms() {
    use crate::decoder::arm::{decode_thumb_32, Instruction};
    // (h1, h2, Z flag, N/V for lt/ge/mi, expected rd value, rd)
    let cases: [(u16, u16, bool, bool, u32, u8); 11] = [
        (0xEA54, 0x8305, true, false, 40, 3), // csel  r3, r4, r5, eq (Z=1 -> r4)
        (0xEA54, 0x8305, false, false, 50, 3), // csel  r3, r4, r5, eq (Z=0 -> r5)
        (0xEA54, 0x9315, true, false, 51, 3), // csinc r3, r4, r5, ne (Z=1 -> r5+1)
        (0xEA54, 0xA3B5, false, false, !50u32, 3), // csinv r3, r4, r5, lt (N=V -> ~r5)
        (0xEA54, 0xB3A5, false, true, 50u32.wrapping_neg(), 3), // csneg r3, r4, r5, ge (N!=V -> -r5)
        (0xEA54, 0xB3A5, false, false, 40, 3),                  // csneg ge true -> r4
        (0xEA5F, 0x961F, true, false, 1, 6),                    // cset  r6, eq (Z=1 -> 1)
        (0xEA5F, 0x961F, false, false, 0, 6),                   // cset  r6, eq (Z=0 -> 0)
        (0xEA5F, 0xA60F, false, false, 0xFFFF_FFFF, 6),         // csetm r6, ne (Z=0 -> -1)
        (0xEA58, 0x9758, false, false, 80, 7), // cinc  r7, r8, mi = csinc pl (N=0: mi false -> r8)
        (0xEA58, 0x9758, false, true, 81, 7),  // cinc  r7, r8, mi (N=1: mi true -> r8+1)
    ];
    for (i, (h1, h2, z, nv, want, rd)) in cases.into_iter().enumerate() {
        assert!(
            matches!(decode_thumb_32(h1, h2), Instruction::Csel { .. }),
            "{h1:04x} {h2:04x}"
        );
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.write_reg(4, 40);
        cpu.write_reg(5, 50);
        cpu.write_reg(8, 80);
        // Z at bit 30; N (bit 31) set and V (bit 28) clear when `nv`.
        cpu.xpsr = 0x0100_0000 | (if z { 1 << 30 } else { 0 }) | (if nv { 1 << 31 } else { 0 });
        load_thumb(&mut cpu, &mut bus, 0x2000 + 0x10 * i as u32, &[h1, h2]);
        step(&mut cpu, &mut bus);
        assert_eq!(cpu.read_reg(rd), want, "case {i}: {h1:04x} {h2:04x}");
        assert_eq!(cpu.pc, 0x2004 + 0x10 * i as u32, "case {i}");
    }
}

/// ORRS.W (shifted register) shares H1 with CSEL and keeps decoding as a
/// data-processing op when H2[15] is 0.
#[test]
fn armv81m_csel_decode_leaves_orrs_w_alone() {
    use crate::decoder::arm::{decode_thumb_32, Instruction};
    // orrs.w r3, r3, r3, lsl #4 = ea53 1303
    assert!(!matches!(
        decode_thumb_32(0xEA53, 0x1303),
        Instruction::Csel { .. }
    ));
}

use crate::Peripheral as _;

fn fp_core() -> (
    CortexM,
    MockBus,
    Arc<crate::peripherals::cortex_m_fpu::FpContextState>,
) {
    let mut cpu = CortexM::new();
    let fp = enable_fpu(&mut cpu);
    (cpu, MockBus::new(), fp)
}

/// Give a bare core the FP extension with CP10/CP11 granted. Without it, any
/// VFP instruction raises a NOCP UsageFault, as on a core with no FPU.
fn enable_fpu(cpu: &mut CortexM) -> Arc<crate::peripherals::cortex_m_fpu::FpContextState> {
    let fp = Arc::new(crate::peripherals::cortex_m_fpu::FpContextState::default());
    cpu.set_shared_fp_context(fp.clone());
    cpu.set_shared_cpacr(Arc::new(std::sync::atomic::AtomicU32::new(
        crate::peripherals::scb::CPACR_CP10_CP11_MASK,
    )));
    fp
}

#[test]
fn fp_access_requires_cp10_and_cp11_and_respects_privilege() {
    let (mut cpu, _bus, _fp) = fp_core();
    let cpacr = cpu.cpacr.as_ref().unwrap().clone();

    cpacr.store(
        (0b01 << 20) | (0b01 << 22),
        std::sync::atomic::Ordering::Relaxed,
    );
    assert!(
        cpu.fp_access_allowed(),
        "privileged code may use privileged access"
    );
    cpu.control = 1;
    assert!(!cpu.fp_access_allowed(), "unprivileged code is denied");

    cpacr.store(
        crate::peripherals::scb::CPACR_CP10_CP11_MASK,
        std::sync::atomic::Ordering::Relaxed,
    );
    assert!(
        cpu.fp_access_allowed(),
        "full access permits unprivileged code"
    );
    cpacr.store(0b11 << 20, std::sync::atomic::Ordering::Relaxed);
    assert!(!cpu.fp_access_allowed(), "both CP10 and CP11 are required");

    // A core whose chip does not declare `cortex_m_fpu` has no CPACR state;
    // it keeps executing VFP (STM32L476 and other undeclared FPU parts).
    let plain = CortexM::new();
    assert!(
        plain.fp_access_allowed(),
        "a core without a declared FPU keeps executing VFP"
    );
}

#[test]
fn cpacr_denied_fp_instruction_raises_nocp_usagefault() {
    use std::sync::atomic::Ordering;

    let (mut cpu, mut bus, _fp) = fp_core();
    let cpacr = Arc::new(std::sync::atomic::AtomicU32::new(0));
    cpu.set_shared_cpacr(cpacr);
    let faults = Arc::new(crate::peripherals::scb::ScbFaultState::new(true));
    faults.shcsr.store(
        crate::peripherals::scb::SHCSR_USGFAULTENA,
        Ordering::Relaxed,
    );
    cpu.set_shared_faults(faults.clone());

    cpu.pc = 0x1000;
    cpu.sp = 0x4000;
    bus.write_u32(6 * 4, 0x5001).unwrap(); // UsageFault vector
    bus.write_u16(0x1000, 0xEEB0).unwrap(); // VMOV.F32 s0, s1
    bus.write_u16(0x1002, 0x0A60).unwrap();

    let config = bus.config.clone();
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_ne!(
        faults.cfsr.load(Ordering::Relaxed) & crate::peripherals::scb::CFSR_UFSR_NOCP,
        0,
        "CFSR must record NOCP when CP10/CP11 access is denied"
    );
    cpu.step_internal(&mut bus, &[], &config).unwrap();
    assert_eq!(cpu.active_exception, 6);
    assert_eq!(cpu.pc, 0x5000);
}

/// `ExecuteFPCheck`: with FPCCR.ASPEN (reset value) the first FP instruction
/// sets CONTROL.FPCA and starts FPSCR's mode bits from FPDSCR. A core without
/// a declared FP extension executes the instruction but never sets FPCA.
#[test]
fn fp_instruction_sets_control_fpca_with_aspen() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.pc = 0x1000;
    cpu.fpscr = 0x8000_0000; // N flag, kept
                             // MOV r0 is not an FP instruction: FPCA stays clear.
    run_test_instr(&mut cpu, &mut bus, 0x0000_2000, false); // movs r0, #0
    assert_eq!(cpu.control & 0x4, 0);
    // VMOV.F32 s0, s1 = EEB0 0A60.
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(cpu.control & 0x4, 0x4, "first FP instruction sets FPCA");
    assert_eq!(cpu.fpscr, 0x8000_0000, "FPDSCR (0) mode bits, flags kept");

    // MRS r2, CONTROL (F3EF 8214) shows FPCA; MSR CONTROL, r0 (F380 8814)
    // clears it.
    run_test_instr(&mut cpu, &mut bus, 0xF3EF_8214, true);
    assert_eq!(cpu.r2 & 0x4, 0x4);
    cpu.r0 = 0;
    run_test_instr(&mut cpu, &mut bus, 0xF380_8814, true);
    assert_eq!(cpu.control & 0x4, 0, "MSR CONTROL writes FPCA");

    // Without the FP extension block FPCA is never set nor visible.
    let mut plain = CortexM::new();
    let mut bus2 = MockBus::new();
    plain.pc = 0x1000;
    run_test_instr(&mut plain, &mut bus2, 0xEEB0_0A60, true);
    assert_eq!(plain.control & 0x4, 0);
    plain.r0 = 0x4;
    run_test_instr(&mut plain, &mut bus2, 0xF380_8814, true);
    assert_eq!(plain.control & 0x4, 0, "no FP extension: FPCA not writable");
    assert_eq!(plain.control_mask(), 0x3, "no FP extension exposes no FPCA");
}

/// ASPEN clear: FP instructions leave FPCA alone (software manages it).
#[test]
fn fp_instruction_without_aspen_leaves_fpca_clear() {
    let (mut cpu, mut bus, _fp) = fp_core();
    let mut dev = crate::peripherals::cortex_m_fpu::CortexMFpu::default();
    // Share the device's state with the core, then clear ASPEN through MMIO.
    cpu.set_shared_fp_context(dev.fp_context_state().unwrap());
    dev.write_u32(0x04, 0).unwrap();
    cpu.pc = 0x1000;
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(cpu.control & 0x4, 0);
}

/// The first FP instruction of a context takes FPSCR[26:22] from FPDSCR.
#[test]
fn new_fp_context_starts_from_fpdscr() {
    let (mut cpu, mut bus, _fp) = fp_core();
    let mut dev = crate::peripherals::cortex_m_fpu::CortexMFpu::default();
    cpu.set_shared_fp_context(dev.fp_context_state().unwrap());
    dev.write_u32(0x0C, 1 << 24).unwrap(); // FPDSCR.FZ
    cpu.pc = 0x1000;
    cpu.fpscr = 1 << 25; // DN, replaced
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(cpu.fpscr, 1 << 24);
    // FPCA now set: a second FP instruction does not reload it.
    cpu.fpscr = 1 << 25;
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(cpu.fpscr, 1 << 25);
}

/// With CONTROL.FPCA set, exception entry stacks the extended 0x68-byte frame
/// (S0-S15 at +0x20, FPSCR at +0x60), returns EXC_RETURN with bit 4 clear,
/// records FPCAR and clears FPCA; `bx lr` with that value unstacks S0-S15 and
/// FPSCR and sets FPCA again.
#[test]
fn fp_context_extended_frame_round_trip() {
    let (mut cpu, mut bus, fp) = fp_core();
    // Exercise eager stacking independently of the reset LSPEN setting.
    fp.set_fpccr(crate::peripherals::cortex_m_fpu::FPCCR_ASPEN);
    cpu.pc = 0x1000;
    cpu.sp = 0x8000; // Thread/MSP
    cpu.control = 0x4; // FPCA
    cpu.r0 = 0x1111_1111;
    for i in 0..32 {
        cpu.fpu_s[i] = 0x3F80_0000 + i as u32;
    }
    cpu.fpscr = 0x0100_0000;

    take_exception(&mut cpu, &mut bus, 16, 0x2000);

    assert_eq!(cpu.lr, 0xFFFF_FFE9, "Thread/MSP, extended frame");
    assert_eq!(cpu.sp, 0x8000 - 0x68);
    assert_eq!(cpu.control & 0x4, 0, "handler starts without FP context");
    assert_eq!(bus.read_u32(0x8000 - 0x68).unwrap(), 0x1111_1111, "r0");
    for i in 0..16u64 {
        assert_eq!(
            bus.read_u32(0x8000 - 0x68 + 0x20 + 4 * i).unwrap(),
            0x3F80_0000 + i as u32,
            "S{i} slot"
        );
    }
    assert_eq!(bus.read_u32(0x8000 - 0x68 + 0x60).unwrap(), 0x0100_0000);
    assert_eq!(fp.fpcar(), 0x8000 - 0x68 + 0x20);
    assert!(!fp.lspact());

    // The handler clobbers caller-saved S0-S15 and FPSCR.
    for i in 0..16 {
        cpu.fpu_s[i] = 0;
    }
    cpu.fpu_s[20] = 0xAAAA_AAAA; // callee-saved: not part of the frame
    cpu.fpscr = 0;

    // bx lr (4770) with LR = 0xFFFFFFE9.
    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false);
    assert_eq!(cpu.active_exception, 0, "returned to Thread mode");
    assert_eq!(cpu.pc, 0x1000);
    assert_eq!(cpu.sp, 0x8000, "SP advanced by 0x68");
    assert_eq!(cpu.r0, 0x1111_1111);
    for i in 0..16 {
        assert_eq!(cpu.fpu_s[i], 0x3F80_0000 + i as u32, "S{i} restored");
    }
    assert_eq!(cpu.fpu_s[20], 0xAAAA_AAAA);
    assert_eq!(cpu.fpscr, 0x0100_0000);
    assert_eq!(cpu.control & 0x4, 0x4, "FPCA = NOT EXC_RETURN[4]");
}

/// Lazy exception entry reserves the FP area and leaves it untouched. If the
/// handler does not execute an FP instruction, exception return keeps the
/// still-live FP registers and discards the reserved area.
#[test]
fn fp_lazy_frame_is_skipped_when_handler_does_not_use_fpu() {
    let (mut cpu, mut bus, fp) = fp_core();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.control = 0x4;
    for i in 0..32 {
        cpu.fpu_s[i] = 0x3F80_0000 + i as u32;
    }
    cpu.fpscr = 0x0100_0000;
    let frame = 0x8000 - 0x68;
    for i in 0..17u32 {
        bus.write_u32((frame + 0x20 + i * 4) as u64, 0xDEAD_0000 + i)
            .unwrap();
    }

    take_exception(&mut cpu, &mut bus, 16, 0x2000);

    assert_eq!(cpu.lr, 0xFFFF_FFE9);
    assert_eq!(cpu.sp, frame);
    assert_eq!(fp.fpcar(), frame + 0x20);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        1
    );
    for i in 0..17u32 {
        assert_eq!(
            bus.read_u32((frame + 0x20 + i * 4) as u64).unwrap(),
            0xDEAD_0000 + i,
            "reserved FP word {i} must not be written before the handler uses the FPU"
        );
    }

    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false); // bx lr

    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        0
    );
    assert_eq!(cpu.sp, 0x8000);
    assert_eq!(cpu.control & 0x4, 0x4);
    for i in 0..16 {
        assert_eq!(cpu.fpu_s[i], 0x3F80_0000 + i as u32, "S{i} remains live");
    }
    assert_eq!(cpu.fpscr, 0x0100_0000);
}

/// The first handler FP instruction completes the pending save before it can
/// change an FP register; exception return then restores from that stack area.
#[test]
fn fp_lazy_frame_is_saved_before_handler_fp_instruction() {
    let (mut cpu, mut bus, fp) = fp_core();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.control = 0x4;
    for i in 0..32 {
        cpu.fpu_s[i] = 0x4000_0000 + i as u32;
    }
    cpu.fpscr = 0x2100_0000;
    let frame = 0x8000 - 0x68;

    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_ne!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        0
    );

    // VMOV.F32 s0, s1 triggers lazy preservation before executing.
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        0
    );
    for i in 0..16u64 {
        assert_eq!(
            bus.read_u32((frame + 0x20 + 4 * i as u32) as u64).unwrap(),
            0x4000_0000 + i as u32,
            "lazy save S{i}"
        );
    }
    assert_eq!(bus.read_u32((frame + 0x60) as u64).unwrap(), 0x2100_0000);

    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false); // bx lr
    assert_eq!(cpu.sp, 0x8000);
    assert_eq!(cpu.control & 0x4, 0x4);
    for i in 0..16 {
        assert_eq!(cpu.fpu_s[i], 0x4000_0000 + i as u32, "S{i} restored");
    }
    assert_eq!(cpu.fpscr, 0x2100_0000);
}

/// A nested basic exception must leave the outer exception's lazy FP save
/// pending. The first FP instruction in the outer handler then saves the
/// interrupted Thread context into the original FPCAR before changing it.
#[test]
fn fp_lazy_save_survives_nested_exception_until_outer_handler_uses_fpu() {
    let (mut cpu, mut bus, fp) = fp_core();
    let nvic = Arc::new(crate::peripherals::nvic::NvicState::default());
    // IRQ0 (exception 16) runs at 0x80; IRQ1 (exception 17) can preempt at 0x20.
    nvic.ipr[0].store(0x0000_2080, Ordering::Relaxed);
    cpu.set_shared_nvic_state(nvic);
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    cpu.control = 0x4;
    for i in 0..16 {
        cpu.fpu_s[i] = 0x4100_0000 + i as u32;
    }
    cpu.fpscr = 0x2100_0000;
    let outer_frame = 0x8000 - 0x68;
    for i in 0..17u32 {
        bus.write_u32((outer_frame + 0x20 + i * 4) as u64, 0xDEAD_0000 + i)
            .unwrap();
    }

    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_eq!(cpu.active_exception, 16);
    assert_eq!(cpu.lr, 0xFFFF_FFE9);
    assert_eq!(cpu.sp, outer_frame);
    assert_eq!(fp.fpcar(), outer_frame + 0x20);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        1
    );

    // The nested IRQ has a basic frame because the outer handler has not
    // used the FPU; it must not replace the outer frame's FPCAR or LSPACT.
    cpu.pc = 0x2000;
    let nested_frame = outer_frame - 32;
    take_exception(&mut cpu, &mut bus, 17, 0x3000);
    assert_eq!(cpu.active_exception, 17);
    assert_eq!(cpu.lr, 0xFFFF_FFF1);
    assert_eq!(cpu.sp, nested_frame);
    assert_eq!(
        bus.read_u32((nested_frame + 20) as u64).unwrap(),
        0xFFFF_FFE9
    );
    assert_eq!(
        bus.read_u32((nested_frame + 28) as u64).unwrap() & 0x1FF,
        16
    );
    assert_eq!(fp.fpcar(), outer_frame + 0x20);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        1
    );

    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false); // nested bx lr
    assert_eq!(cpu.active_exception, 16);
    assert_eq!(cpu.pc, 0x2000);
    assert_eq!(cpu.sp, outer_frame);
    assert_eq!(cpu.lr, 0xFFFF_FFE9);
    assert_eq!(fp.fpcar(), outer_frame + 0x20);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        1
    );

    // VMOV.F32 s0, s1 completes the original lazy save before changing S0.
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(
        fp.fpccr() & crate::peripherals::cortex_m_fpu::FPCCR_LSPACT,
        0
    );
    for i in 0..16u32 {
        assert_eq!(
            bus.read_u32((outer_frame + 0x20 + 4 * i) as u64).unwrap(),
            0x4100_0000 + i,
            "outer lazy save S{i}"
        );
    }
    assert_eq!(
        bus.read_u32((outer_frame + 0x60) as u64).unwrap(),
        0x2100_0000
    );

    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false); // outer bx lr
    assert_eq!(cpu.active_exception, 0);
    assert_eq!(cpu.sp, 0x8000);
    assert_eq!(cpu.control & 0x4, 0x4);
    for i in 0..16 {
        assert_eq!(cpu.fpu_s[i], 0x4100_0000 + i as u32, "Thread S{i} restored");
    }
    assert_eq!(cpu.fpscr, 0x2100_0000);
}

/// FPCA clear on an FP-extension core: basic frame, EXC_RETURN bit 4 set, and
/// returning with it leaves FPCA clear.
#[test]
fn fp_core_without_fp_context_stacks_basic_frame() {
    let (mut cpu, mut bus, _fp) = fp_core();
    cpu.pc = 0x1000;
    cpu.sp = 0x8000;
    take_exception(&mut cpu, &mut bus, 16, 0x2000);
    assert_eq!(cpu.lr, 0xFFFF_FFF9);
    assert_eq!(cpu.sp, 0x8000 - 32);
    // An FP instruction in the handler gives it an FP context...
    cpu.pc = 0x2000;
    run_test_instr(&mut cpu, &mut bus, 0xEEB0_0A60, true);
    assert_eq!(cpu.control & 0x4, 0x4);
    // ...which the return to a basic-frame context drops.
    run_test_instr(&mut cpu, &mut bus, 0x0000_4770, false);
    assert_eq!(cpu.sp, 0x8000);
    assert_eq!(cpu.control & 0x4, 0);
}

/// TT (Armv8-M) decodes out of STREX's space and reports the MPU region of
/// the address: MREGION[7:0] + MRVALID[16], R[18], RW[19].
#[test]
fn tt_reports_the_mpu_region() {
    use crate::peripherals::armv8m_mpu::Armv8mMpu;
    assert_eq!(
        crate::decoder::decode_thumb_32(0xE840, 0xF300),
        crate::decoder::arm::Instruction::Tt {
            rd: 3,
            rn: 0,
            t: false,
            a: false
        }
    );
    assert_eq!(
        crate::decoder::decode_thumb_32(0xE841, 0xF2C0),
        crate::decoder::arm::Instruction::Tt {
            rd: 2,
            rn: 1,
            t: true,
            a: true
        }
    );

    let mut mpu = Armv8mMpu::new(8);
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.set_shared_mpu_v8(mpu.armv8m_mpu_state().unwrap());
    cpu.pc = 0x1000;
    cpu.r0 = 0x2000_0100;

    // tt r3, r0 with the MPU off: no region, default map R/RW.
    run_test_instr(&mut cpu, &mut bus, 0xE840_F300, true);
    assert_eq!(cpu.r3, (1 << 18) | (1 << 19));

    // Region 5 = 0x2000_0000..0x2000_FFFF, AP = RW any; MPU on.
    mpu.write_u32(0x08, 5).unwrap(); // RNR
    mpu.write_u32(0x0C, 0x2000_0002).unwrap(); // RBAR
    mpu.write_u32(0x10, 0x2000_FFE1).unwrap(); // RLAR, EN
                                               // CTRL.ENABLE + PRIVDEFENA: the enforcing MPU must still let the
                                               // privileged test code at 0x1000 be fetched.
    mpu.write_u32(0x04, 5).unwrap();
    run_test_instr(&mut cpu, &mut bus, 0xE840_F300, true);
    assert_eq!(cpu.r3, 5 | (1 << 16) | (1 << 18) | (1 << 19));

    // Outside every region: MRVALID clear.
    cpu.r0 = 0x3000_0000;
    run_test_instr(&mut cpu, &mut bus, 0xE840_F300, true);
    assert_eq!(cpu.r3 & ((1 << 16) | 0xFF), 0);

    // No region file at all: TT never reports a region.
    let mut plain = CortexM::new();
    plain.pc = 0x1000;
    plain.r0 = 0x2000_0100;
    run_test_instr(&mut plain, &mut bus, 0xE840_F300, true);
    assert_eq!(plain.r3 & (1 << 16), 0);
}

#[test]
fn nvic_iabr_tracks_nested_external_exception_return() {
    use crate::peripherals::nvic::NvicState;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    let nvic = Arc::new(NvicState::default());
    cpu.set_shared_nvic_state(Arc::clone(&nvic));

    // IRQ 7 is active when higher-priority IRQ 8 preempts it.
    cpu.set_active_exception(23);
    cpu.set_active_exception(24);
    assert_eq!(nvic.iabr[0].load(Ordering::SeqCst), (1 << 7) | (1 << 8));

    // The nested frame is on MSP and carries the outer active exception in
    // stacked IPSR. Returning to it clears only IRQ 8's active bit.
    cpu.msp = 0x2000_0100;
    cpu.sp = cpu.msp;
    for (index, value) in [0, 0, 0, 0, 0, 0x2000_0000, 0x2000_1000, 0x0100_0000 | 23]
        .into_iter()
        .enumerate()
    {
        bus.write_u32(cpu.msp as u64 + (index * 4) as u64, value)
            .unwrap();
    }
    cpu.exception_return(0xFFFF_FFF1, &mut bus).unwrap();
    assert_eq!(cpu.active_exception, 23);
    assert_eq!(nvic.iabr[0].load(Ordering::SeqCst), 1 << 7);

    // Returning from the outer IRQ to Thread/PSP clears its bit as well.
    cpu.psp = 0x2000_0200;
    for (index, value) in [0, 0, 0, 0, 0, 0x2000_0000, 0x2000_2000, 0x0100_0000]
        .into_iter()
        .enumerate()
    {
        bus.write_u32(cpu.psp as u64 + (index * 4) as u64, value)
            .unwrap();
    }
    cpu.exception_return(0xFFFF_FFFD, &mut bus).unwrap();
    assert_eq!(cpu.active_exception, 0);
    assert_eq!(nvic.iabr[0].load(Ordering::SeqCst), 0);
}

#[test]
fn register_numbers_map_to_their_fields() {
    let mut cpu = CortexM::new();
    for n in 0..=16u8 {
        cpu.write_reg(n, 0x1000 + u32::from(n));
    }
    let fields = [
        cpu.r0, cpu.r1, cpu.r2, cpu.r3, cpu.r4, cpu.r5, cpu.r6, cpu.r7, cpu.r8, cpu.r9, cpu.r10,
        cpu.r11, cpu.r12, cpu.sp, cpu.lr, cpu.pc, cpu.xpsr,
    ];
    for (n, value) in fields.into_iter().enumerate() {
        assert_eq!(value, 0x1000 + n as u32, "r{n}");
        assert_eq!(cpu.read_reg(n as u8), value, "r{n}");
    }
    // Out-of-range numbers read as zero and write nothing.
    let before = (cpu.msp, cpu.psp, cpu.control);
    cpu.write_reg(17, 0xdead_beef);
    cpu.write_reg(255, 0xdead_beef);
    assert_eq!((cpu.msp, cpu.psp, cpu.control), before);
    assert_eq!(cpu.read_reg(17), 0);
    assert_eq!(cpu.read_reg(255), 0);
}

/// `ldr r0, [r1]; b <ldr>`: a two-instruction loop whose head is a poll-loop
/// anchor on every arrival once the detector has seen it twice.
fn anchor_loop(r1: u32) -> (CortexM, SystemBus, SimulationConfig) {
    let mut bus = SystemBus::empty();
    bus.flash = crate::memory::LinearMemory::new_erased(0x1000, 0x0);
    bus.ram = crate::memory::LinearMemory::new(0x1000, 0x2000_0000);
    bus.add_peripheral(
        "dev",
        0x4000_0000,
        0x1000,
        None,
        Box::new(crate::peripherals::stub::StubPeripheral::new(0)),
    );
    assert!(bus.flash.write_u16(0x100, 0x6808)); // ldr r0, [r1]
    assert!(bus.flash.write_u16(0x102, 0xe7fd)); // b 0x100
    let mut cpu = CortexM::new();
    cpu.pc = 0x100;
    cpu.sp = 0x2000_0400;
    cpu.r1 = r1;
    let config = SimulationConfig {
        idle_fast_forward_enabled: true,
        decode_cache_enabled: false,
        ..SimulationConfig::default()
    };
    (cpu, bus, config)
}

/// A batch ends at a poll-loop anchor so the machine can try to prove and
/// skip the loop. Once the core has seen an iteration of that loop touch a
/// device, the proof can only refuse: the batch runs on through the anchor.
/// A loop over plain memory keeps ending at its anchor.
#[test]
fn batch_runs_through_an_anchor_whose_last_iteration_touched_a_device() {
    let (mut cpu, mut bus, config) = anchor_loop(0x4000_0000);
    let first = cpu.step_batch(&mut bus, &[], &config, 200).unwrap();
    assert!(first < 200, "the first arrival still ends the batch");
    let second = cpu.step_batch(&mut bus, &[], &config, 200).unwrap();
    assert_eq!(second, 200, "a device-polling loop keeps its whole window");

    let (mut cpu, mut bus, config) = anchor_loop(0x2000_0000);
    let first = cpu.step_batch(&mut bus, &[], &config, 200).unwrap();
    assert!(first < 200);
    let second = cpu.step_batch(&mut bus, &[], &config, 200).unwrap();
    assert!(
        second < 200,
        "a loop over plain memory still ends at its anchor ({second})"
    );
}

// ---------------------------------------------------------------------------
// DSP extend / pack family: UXTB16, SXTB16, UXTAB16, SXTAB16, PKHBT, PKHTB, SEL.
//
// Expected values are computed from the Arm ARM pseudocode (ARMv7-M / Armv8-M
// A7.7 "UXTB16", "UXTAB16", "SXTB16", "SXTAB16", "PKH", "SEL") by an
// independent reference model, not by this implementation. The Arm ARM was not
// available on disk when these were written; the pseudocode is from memory.
//
// UXTB16 was previously decoded to Unknown32 and then swallowed by a "legacy
// branch/hint" fallback that advanced the PC without writing Rd.
// ---------------------------------------------------------------------------

/// `(mnemonic, opcode, Rm or Rn, Rn or Rm, expected Rd)`.
/// Extend rows: Rd=r0, Rn=r1 (accumulate forms), Rm=r2, so columns 3/4 are
/// (Rm, Rn). Rotations 0/8/16/24 are each covered for every instruction.
const EXTEND16_VECTORS: &[(&str, u32, u32, u32, u32)] = &[
    ("UXTB16", 0xFA3FF082, 0x12345678, 0x80030103, 0x00340078),
    ("UXTB16", 0xFA3FF082, 0x8081F2E3, 0x7FFF8001, 0x008100E3),
    ("UXTB16", 0xFA3FF082, 0xFF007F80, 0xFFFFFFFF, 0x00000080),
    ("UXTB16", 0xFA3FF082, 0xA5C31E96, 0x0001FFFF, 0x00C30096),
    ("UXTB16", 0xFA3FF092, 0x12345678, 0x80030103, 0x00120056),
    ("UXTB16", 0xFA3FF092, 0x8081F2E3, 0x7FFF8001, 0x008000F2),
    ("UXTB16", 0xFA3FF092, 0xFF007F80, 0xFFFFFFFF, 0x00FF007F),
    ("UXTB16", 0xFA3FF092, 0xA5C31E96, 0x0001FFFF, 0x00A5001E),
    ("UXTB16", 0xFA3FF0A2, 0x12345678, 0x80030103, 0x00780034),
    ("UXTB16", 0xFA3FF0A2, 0x8081F2E3, 0x7FFF8001, 0x00E30081),
    ("UXTB16", 0xFA3FF0A2, 0xFF007F80, 0xFFFFFFFF, 0x00800000),
    ("UXTB16", 0xFA3FF0A2, 0xA5C31E96, 0x0001FFFF, 0x009600C3),
    ("UXTB16", 0xFA3FF0B2, 0x12345678, 0x80030103, 0x00560012),
    ("UXTB16", 0xFA3FF0B2, 0x8081F2E3, 0x7FFF8001, 0x00F20080),
    ("UXTB16", 0xFA3FF0B2, 0xFF007F80, 0xFFFFFFFF, 0x007F00FF),
    ("UXTB16", 0xFA3FF0B2, 0xA5C31E96, 0x0001FFFF, 0x001E00A5),
    ("SXTB16", 0xFA2FF082, 0x12345678, 0x80030103, 0x00340078),
    ("SXTB16", 0xFA2FF082, 0x8081F2E3, 0x7FFF8001, 0xFF81FFE3),
    ("SXTB16", 0xFA2FF082, 0xFF007F80, 0xFFFFFFFF, 0x0000FF80),
    ("SXTB16", 0xFA2FF082, 0xA5C31E96, 0x0001FFFF, 0xFFC3FF96),
    ("SXTB16", 0xFA2FF092, 0x12345678, 0x80030103, 0x00120056),
    ("SXTB16", 0xFA2FF092, 0x8081F2E3, 0x7FFF8001, 0xFF80FFF2),
    ("SXTB16", 0xFA2FF092, 0xFF007F80, 0xFFFFFFFF, 0xFFFF007F),
    ("SXTB16", 0xFA2FF092, 0xA5C31E96, 0x0001FFFF, 0xFFA5001E),
    ("SXTB16", 0xFA2FF0A2, 0x12345678, 0x80030103, 0x00780034),
    ("SXTB16", 0xFA2FF0A2, 0x8081F2E3, 0x7FFF8001, 0xFFE3FF81),
    ("SXTB16", 0xFA2FF0A2, 0xFF007F80, 0xFFFFFFFF, 0xFF800000),
    ("SXTB16", 0xFA2FF0A2, 0xA5C31E96, 0x0001FFFF, 0xFF96FFC3),
    ("SXTB16", 0xFA2FF0B2, 0x12345678, 0x80030103, 0x00560012),
    ("SXTB16", 0xFA2FF0B2, 0x8081F2E3, 0x7FFF8001, 0xFFF2FF80),
    ("SXTB16", 0xFA2FF0B2, 0xFF007F80, 0xFFFFFFFF, 0x007FFFFF),
    ("SXTB16", 0xFA2FF0B2, 0xA5C31E96, 0x0001FFFF, 0x001EFFA5),
    ("UXTAB16", 0xFA31F082, 0x12345678, 0x80030103, 0x8037017B),
    ("UXTAB16", 0xFA31F082, 0x8081F2E3, 0x7FFF8001, 0x808080E4),
    ("UXTAB16", 0xFA31F082, 0xFF007F80, 0xFFFFFFFF, 0xFFFF007F),
    ("UXTAB16", 0xFA31F082, 0xA5C31E96, 0x0001FFFF, 0x00C40095),
    ("UXTAB16", 0xFA31F092, 0x12345678, 0x80030103, 0x80150159),
    ("UXTAB16", 0xFA31F092, 0x8081F2E3, 0x7FFF8001, 0x807F80F3),
    ("UXTAB16", 0xFA31F092, 0xFF007F80, 0xFFFFFFFF, 0x00FE007E),
    ("UXTAB16", 0xFA31F092, 0xA5C31E96, 0x0001FFFF, 0x00A6001D),
    ("UXTAB16", 0xFA31F0A2, 0x12345678, 0x80030103, 0x807B0137),
    ("UXTAB16", 0xFA31F0A2, 0x8081F2E3, 0x7FFF8001, 0x80E28082),
    ("UXTAB16", 0xFA31F0A2, 0xFF007F80, 0xFFFFFFFF, 0x007FFFFF),
    ("UXTAB16", 0xFA31F0A2, 0xA5C31E96, 0x0001FFFF, 0x009700C2),
    ("UXTAB16", 0xFA31F0B2, 0x12345678, 0x80030103, 0x80590115),
    ("UXTAB16", 0xFA31F0B2, 0x8081F2E3, 0x7FFF8001, 0x80F18081),
    ("UXTAB16", 0xFA31F0B2, 0xFF007F80, 0xFFFFFFFF, 0x007E00FE),
    ("UXTAB16", 0xFA31F0B2, 0xA5C31E96, 0x0001FFFF, 0x001F00A4),
    ("SXTAB16", 0xFA21F082, 0x12345678, 0x80030103, 0x8037017B),
    ("SXTAB16", 0xFA21F082, 0x8081F2E3, 0x7FFF8001, 0x7F807FE4),
    ("SXTAB16", 0xFA21F082, 0xFF007F80, 0xFFFFFFFF, 0xFFFFFF7F),
    ("SXTAB16", 0xFA21F082, 0xA5C31E96, 0x0001FFFF, 0xFFC4FF95),
    ("SXTAB16", 0xFA21F092, 0x12345678, 0x80030103, 0x80150159),
    ("SXTAB16", 0xFA21F092, 0x8081F2E3, 0x7FFF8001, 0x7F7F7FF3),
    ("SXTAB16", 0xFA21F092, 0xFF007F80, 0xFFFFFFFF, 0xFFFE007E),
    ("SXTAB16", 0xFA21F092, 0xA5C31E96, 0x0001FFFF, 0xFFA6001D),
    ("SXTAB16", 0xFA21F0A2, 0x12345678, 0x80030103, 0x807B0137),
    ("SXTAB16", 0xFA21F0A2, 0x8081F2E3, 0x7FFF8001, 0x7FE27F82),
    ("SXTAB16", 0xFA21F0A2, 0xFF007F80, 0xFFFFFFFF, 0xFF7FFFFF),
    ("SXTAB16", 0xFA21F0A2, 0xA5C31E96, 0x0001FFFF, 0xFF97FFC2),
    ("SXTAB16", 0xFA21F0B2, 0x12345678, 0x80030103, 0x80590115),
    ("SXTAB16", 0xFA21F0B2, 0x8081F2E3, 0x7FFF8001, 0x7FF17F81),
    ("SXTAB16", 0xFA21F0B2, 0xFF007F80, 0xFFFFFFFF, 0x007EFFFE),
    ("SXTAB16", 0xFA21F0B2, 0xA5C31E96, 0x0001FFFF, 0x001FFFA4),
];

#[test]
fn test_dsp_extend_byte16_family_all_rotations() {
    for &(name, op, rm, rn, expected) in EXTEND16_VECTORS {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r0 = 0x8003_0103; // stale value that must be overwritten
        cpu.r1 = rn;
        cpu.r2 = rm;
        run_test_instr(&mut cpu, &mut bus, op, true);
        assert_eq!(
            cpu.r0, expected,
            "{name} op={op:08X} rm={rm:08X} rn={rn:08X}"
        );
        assert_eq!(cpu.pc, 0x1004, "{name} is a 32-bit instruction");
    }
}

#[test]
fn test_uxtb16_observed_pod_firmware_case() {
    // The case the pod firmware hit: `uxtb16 r0, r0` with 0x12345678 must give
    // 0x00340078, not leave the earlier 0x80030103 in place.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r0 = 0x1234_5678;
    run_test_instr(&mut cpu, &mut bus, 0xFA3F_F080, true);
    assert_eq!(cpu.r0, 0x0034_0078);
}

/// `(mnemonic, opcode, Rn, Rm, expected Rd)` for PKHBT/PKHTB Rd=r0, Rn=r1,
/// Rm=r2 with shift amounts 0, 1, 8, 16 and 31. PKHTB with #0 encodes ASR #32.
const PKH_VECTORS: &[(&str, u32, u32, u32, u32)] = &[
    ("PKHBT", 0xEAC10002, 0x12345678, 0x9ABCDEF0, 0x9ABC5678),
    ("PKHTB", 0xEAC10022, 0x12345678, 0x9ABCDEF0, 0x1234FFFF),
    ("PKHBT", 0xEAC10042, 0x12345678, 0x9ABCDEF0, 0x35795678),
    ("PKHTB", 0xEAC10062, 0x12345678, 0x9ABCDEF0, 0x12346F78),
    ("PKHBT", 0xEAC12002, 0x12345678, 0x9ABCDEF0, 0xBCDE5678),
    ("PKHTB", 0xEAC12022, 0x12345678, 0x9ABCDEF0, 0x1234BCDE),
    ("PKHBT", 0xEAC14002, 0x12345678, 0x9ABCDEF0, 0xDEF05678),
    ("PKHTB", 0xEAC14022, 0x12345678, 0x9ABCDEF0, 0x12349ABC),
    ("PKHBT", 0xEAC170C2, 0x12345678, 0x9ABCDEF0, 0x00005678),
    ("PKHTB", 0xEAC170E2, 0x12345678, 0x9ABCDEF0, 0x1234FFFF),
    ("PKHBT", 0xEAC10002, 0xFFFF0001, 0x00008000, 0x00000001),
    ("PKHTB", 0xEAC10022, 0xFFFF0001, 0x00008000, 0xFFFF0000),
    ("PKHBT", 0xEAC10042, 0xFFFF0001, 0x00008000, 0x00010001),
    ("PKHTB", 0xEAC10062, 0xFFFF0001, 0x00008000, 0xFFFF4000),
    ("PKHBT", 0xEAC12002, 0xFFFF0001, 0x00008000, 0x00800001),
    ("PKHTB", 0xEAC12022, 0xFFFF0001, 0x00008000, 0xFFFF0080),
    ("PKHBT", 0xEAC14002, 0xFFFF0001, 0x00008000, 0x80000001),
    ("PKHTB", 0xEAC14022, 0xFFFF0001, 0x00008000, 0xFFFF0000),
    ("PKHBT", 0xEAC170C2, 0xFFFF0001, 0x00008000, 0x00000001),
    ("PKHTB", 0xEAC170E2, 0xFFFF0001, 0x00008000, 0xFFFF0000),
    ("PKHBT", 0xEAC10002, 0xAAAABBBB, 0x7FFF1234, 0x7FFFBBBB),
    ("PKHTB", 0xEAC10022, 0xAAAABBBB, 0x7FFF1234, 0xAAAA0000),
    ("PKHBT", 0xEAC10042, 0xAAAABBBB, 0x7FFF1234, 0xFFFEBBBB),
    ("PKHTB", 0xEAC10062, 0xAAAABBBB, 0x7FFF1234, 0xAAAA891A),
    ("PKHBT", 0xEAC12002, 0xAAAABBBB, 0x7FFF1234, 0xFF12BBBB),
    ("PKHTB", 0xEAC12022, 0xAAAABBBB, 0x7FFF1234, 0xAAAAFF12),
    ("PKHBT", 0xEAC14002, 0xAAAABBBB, 0x7FFF1234, 0x1234BBBB),
    ("PKHTB", 0xEAC14022, 0xAAAABBBB, 0x7FFF1234, 0xAAAA7FFF),
    ("PKHBT", 0xEAC170C2, 0xAAAABBBB, 0x7FFF1234, 0x0000BBBB),
    ("PKHTB", 0xEAC170E2, 0xAAAABBBB, 0x7FFF1234, 0xAAAA0000),
];

#[test]
fn test_pkhbt_pkhtb_apply_the_shift() {
    for &(name, op, rn, rm, expected) in PKH_VECTORS {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r0 = 0xDEAD_BEEF;
        cpu.r1 = rn;
        cpu.r2 = rm;
        run_test_instr(&mut cpu, &mut bus, op, true);
        assert_eq!(
            cpu.r0, expected,
            "{name} op={op:08X} rn={rn:08X} rm={rm:08X}"
        );
    }
}

#[test]
fn test_pkh_undefined_forms_fault() {
    // S=1 (EAD1) and tb:0 selecting LSR / ROR (h2[4]=1) are UNDEFINED.
    for op in [0xEAD1_0002u32, 0xEAC1_0012, 0xEAC1_0032] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        bus.write_u16(0x1000, (op >> 16) as u16).unwrap();
        bus.write_u16(0x1002, op as u16).unwrap();
        let cfg = bus.config.clone();
        assert!(
            cpu.step_internal(&mut bus, &[], &cfg).is_err(),
            "{op:08X} must be UNDEFINED"
        );
    }
}

#[test]
fn test_sel_per_byte_from_ge() {
    // SEL r0, r1, r2 = FAA1 F082. Byte i comes from Rn when GE[i] is set.
    for ge in 0u32..16 {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r1 = 0x4433_2211;
        cpu.r2 = 0xDDCC_BBAA;
        cpu.set_ge(ge);
        run_test_instr(&mut cpu, &mut bus, 0xFAA1_F082, true);
        let mut expected = 0u32;
        for i in 0..4 {
            let src = if (ge >> i) & 1 == 1 { cpu.r1 } else { cpu.r2 };
            expected |= src & (0xFF << (8 * i));
        }
        assert_eq!(cpu.r0, expected, "SEL with GE={ge:04b}");
    }
}

#[test]
fn test_unmodelled_dsp_register_encodings_fault_not_skip() {
    // Encodings in the FAxx register space that remain unimplemented must
    // raise an undefined-instruction error, never be stepped over leaving Rd
    // stale. The three below are reserved: parallel op1 = 011 / 111 and a
    // prefix of 0b011 in h2[6:4].
    for (name, op) in [
        ("op1=011", 0xFAB1_F002u32),
        ("op1=111", 0xFAF1_F002),
        ("op2=011", 0xFA81_F032),
    ] {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r0 = 0xDEAD_BEEF;
        bus.write_u16(0x1000, (op >> 16) as u16).unwrap();
        bus.write_u16(0x1002, op as u16).unwrap();
        let cfg = bus.config.clone();
        let r = cpu.step_internal(&mut bus, &[], &cfg);
        assert!(r.is_err(), "{name} ({op:08X}) must fault, got {r:?}");
    }
}

// ---------------------------------------------------------------------------
// DSP SIMD / saturating / multiply audit. Rd=r0, Rn=r1, Rm=r2, Ra=r3
// (long multiplies: RdLo=r0, RdHi=r4 with r4:r0 = AAAA5555:DEADBEEF initially).
// Columns: name, opcode, r1, r2, r3, expected r0, expected r4,
// expected GE (initial GE is 0b0101), expected Q (initially 0).
// Values are from an independent reference model of the Arm ARM pseudocode
// (written from memory; the manual was not available).
// ---------------------------------------------------------------------------
type DspVector = (&'static str, u32, u32, u32, u32, u32, u32, u32, u32);
const DSP_VECTORS: &[DspVector] = &[
    (
        "SADD8", 0xFA81F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x807F80FF, 0xAAAA5555, 10, 0,
    ),
    (
        "SADD8", 0xFA81F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFF00, 0xAAAA5555, 1, 0,
    ),
    (
        "SADD8", 0xFA81F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x108787CC, 0xAAAA5555, 8, 0,
    ),
    (
        "SADD8", 0xFA81F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFF00FFFF, 0xAAAA5555, 4, 0,
    ),
    (
        "QADD8", 0xFA81F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7F807FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD8", 0xFA81F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFF00, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD8", 0xFA81F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x108787CC, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD8", 0xFA81F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFF00FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD8", 0xFA81F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x40BF40FF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD8", 0xFA81F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFF00, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD8", 0xFA81F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x08C3C3E6, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD8", 0xFA81F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFF00FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UADD8", 0xFA81F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x807F80FF, 0xAAAA5555, 4, 0,
    ),
    (
        "UADD8", 0xFA81F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFF00, 0xAAAA5555, 1, 0,
    ),
    (
        "UADD8", 0xFA81F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x108787CC, 0xAAAA5555, 14, 0,
    ),
    (
        "UADD8", 0xFA81F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFF00FFFF, 0xAAAA5555, 4, 0,
    ),
    (
        "UQADD8", 0xFA81F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x80FF80FF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD8", 0xFA81F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD8", 0xFA81F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xFFFFFFCC, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD8", 0xFA81F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD8", 0xFA81F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x40BF407F, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD8", 0xFA81F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x7F7F7F80, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD8", 0xFA81F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x88C3C366, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD8", 0xFA81F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x7F807F7F, 0xAAAA5555, 5, 0,
    ),
    (
        "SADD16", 0xFA91F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x817F80FF, 0xAAAA5555, 15, 0,
    ),
    (
        "SADD16", 0xFA91F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFF0000, 0xAAAA5555, 3, 0,
    ),
    (
        "SADD16", 0xFA91F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x118787CC, 0xAAAA5555, 12, 0,
    ),
    (
        "SADD16", 0xFA91F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x0000FFFF, 0xAAAA5555, 12, 0,
    ),
    (
        "QADD16", 0xFA91F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7FFF7FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD16", 0xFA91F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD16", 0xFA91F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x118787CC, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD16", 0xFA91F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x0000FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD16", 0xFA91F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x40BF407F, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD16", 0xFA91F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD16", 0xFA91F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x08C3C3E6, 0xAAAA5555, 5, 0,
    ),
    (
        "SHADD16", 0xFA91F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x0000FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UADD16", 0xFA91F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x817F80FF, 0xAAAA5555, 0, 0,
    ),
    (
        "UADD16", 0xFA91F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFF0000, 0xAAAA5555, 3, 0,
    ),
    (
        "UADD16", 0xFA91F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x118787CC, 0xAAAA5555, 15, 0,
    ),
    (
        "UADD16", 0xFA91F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x0000FFFF, 0xAAAA5555, 12, 0,
    ),
    (
        "UQADD16", 0xFA91F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x817F80FF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD16", 0xFA91F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD16", 0xFA91F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQADD16", 0xFA91F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD16", 0xFA91F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x40BF407F, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD16", 0xFA91F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x7FFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD16", 0xFA91F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x88C3C3E6, 0xAAAA5555, 5, 0,
    ),
    (
        "UHADD16", 0xFA91F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x80007FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SASX", 0xFAA1F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFF01FF7F, 0xAAAA5555, 12, 0,
    ),
    (
        "SASX", 0xFAA1F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x80018000, 0xAAAA5555, 0, 0,
    ),
    (
        "SASX", 0xFAA1F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xCD43CE58, 0xAAAA5555, 0, 0,
    ),
    (
        "SASX", 0xFAA1F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFEFFFF, 0xAAAA5555, 0, 0,
    ),
    (
        "QASX", 0xFAA1F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7FFFFF7F, 0xAAAA5555, 5, 0,
    ),
    (
        "QASX", 0xFAA1F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x80018000, 0xAAAA5555, 5, 0,
    ),
    (
        "QASX", 0xFAA1F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xCD43CE58, 0xAAAA5555, 5, 0,
    ),
    (
        "QASX", 0xFAA1F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFEFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHASX", 0xFAA1F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7F80FFBF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHASX", 0xFAA1F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xC000C000, 0xAAAA5555, 5, 0,
    ),
    (
        "SHASX", 0xFAA1F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xE6A1E72C, 0xAAAA5555, 5, 0,
    ),
    (
        "SHASX", 0xFAA1F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UASX", 0xFAA1F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFF01FF7F, 0xAAAA5555, 0, 0,
    ),
    (
        "UASX", 0xFAA1F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x80018000, 0xAAAA5555, 3, 0,
    ),
    (
        "UASX", 0xFAA1F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xCD43CE58, 0xAAAA5555, 0, 0,
    ),
    (
        "UASX", 0xFAA1F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFEFFFF, 0xAAAA5555, 12, 0,
    ),
    (
        "UQASX", 0xFAA1F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFF010000, 0xAAAA5555, 5, 0,
    ),
    (
        "UQASX", 0xFAA1F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x80018000, 0xAAAA5555, 5, 0,
    ),
    (
        "UQASX", 0xFAA1F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xCD430000, 0xAAAA5555, 5, 0,
    ),
    (
        "UQASX", 0xFAA1F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 0,
    ),
    (
        "UHASX", 0xFAA1F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7F80FFBF, 0xAAAA5555, 5, 0,
    ),
    (
        "UHASX", 0xFAA1F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x40004000, 0xAAAA5555, 5, 0,
    ),
    (
        "UHASX", 0xFAA1F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x66A1E72C, 0xAAAA5555, 5, 0,
    ),
    (
        "UHASX", 0xFAA1F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SSUB8", 0xFAC1F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7E8182FD, 0xAAAA5555, 9, 0,
    ),
    (
        "SSUB8", 0xFAC1F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0101FFFE, 0xAAAA5555, 4, 0,
    ),
    (
        "SSUB8", 0xFAC1F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x14CF139C, 0xAAAA5555, 11, 0,
    ),
    (
        "SSUB8", 0xFAC1F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0101, 0xAAAA5555, 3, 0,
    ),
    (
        "QSUB8", 0xFAC1F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7E81827F, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB8", 0xFAC1F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x8001FFFE, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB8", 0xFAC1F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x14CF137F, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB8", 0xFAC1F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0101, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB8", 0xFAC1F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x3FC0C17E, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB8", 0xFAC1F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x8000FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB8", 0xFAC1F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x0AE7094E, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB8", 0xFAC1F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 0,
    ),
    (
        "USUB8", 0xFAC1F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7E8182FD, 0xAAAA5555, 8, 0,
    ),
    (
        "USUB8", 0xFAC1F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0101FFFE, 0xAAAA5555, 11, 0,
    ),
    (
        "USUB8", 0xFAC1F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x14CF139C, 0xAAAA5555, 2, 0,
    ),
    (
        "USUB8", 0xFAC1F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0101, 0xAAAA5555, 12, 0,
    ),
    (
        "UQSUB8", 0xFAC1F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7E000000, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB8", 0xFAC1F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0100FFFE, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB8", 0xFAC1F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x00001300, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB8", 0xFAC1F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0000, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB8", 0xFAC1F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x3FC0C1FE, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB8", 0xFAC1F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x00807F7F, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB8", 0xFAC1F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x8AE709CE, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB8", 0xFAC1F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x7F7F8080, 0xAAAA5555, 5, 0,
    ),
    (
        "SSUB16", 0xFAD1F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7D8181FD, 0xAAAA5555, 12, 0,
    ),
    (
        "SSUB16", 0xFAD1F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0001FFFE, 0xAAAA5555, 0, 0,
    ),
    (
        "SSUB16", 0xFAD1F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x13CF129C, 0xAAAA5555, 15, 0,
    ),
    (
        "SSUB16", 0xFAD1F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0001, 0xAAAA5555, 3, 0,
    ),
    (
        "QSUB16", 0xFAD1F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7D8181FD, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB16", 0xFAD1F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x8000FFFE, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB16", 0xFAD1F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x13CF129C, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB16", 0xFAD1F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0001, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB16", 0xFAD1F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x3EC0C0FE, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB16", 0xFAD1F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x8000FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB16", 0xFAD1F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x09E7094E, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSUB16", 0xFAD1F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 0,
    ),
    (
        "USUB16", 0xFAD1F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7D8181FD, 0xAAAA5555, 12, 0,
    ),
    (
        "USUB16", 0xFAD1F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0001FFFE, 0xAAAA5555, 15, 0,
    ),
    (
        "USUB16", 0xFAD1F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x13CF129C, 0xAAAA5555, 3, 0,
    ),
    (
        "USUB16", 0xFAD1F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0001, 0xAAAA5555, 12, 0,
    ),
    (
        "UQSUB16", 0xFAD1F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x7D810000, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB16", 0xFAD1F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x0001FFFE, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB16", 0xFAD1F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x0000129C, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSUB16", 0xFAD1F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0xFFFE0000, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB16", 0xFAD1F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x3EC0C0FE, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB16", 0xFAD1F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x00007FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB16", 0xFAD1F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x89E7094E, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSUB16", 0xFAD1F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x7FFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SSAX", 0xFAE1F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFFFF037D, 0xAAAA5555, 3, 0,
    ),
    (
        "SSAX", 0xFAE1F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x7FFF7FFE, 0xAAAA5555, 3, 0,
    ),
    (
        "SSAX", 0xFAE1F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x5813CC10, 0xAAAA5555, 12, 0,
    ),
    (
        "SSAX", 0xFAE1F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000001, 0xAAAA5555, 15, 0,
    ),
    (
        "QSAX", 0xFAE1F012, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFFFF037D, 0xAAAA5555, 5, 0,
    ),
    (
        "QSAX", 0xFAE1F012, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x80007FFE, 0xAAAA5555, 5, 0,
    ),
    (
        "QSAX", 0xFAE1F012, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x5813CC10, 0xAAAA5555, 5, 0,
    ),
    (
        "QSAX", 0xFAE1F012, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000001, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSAX", 0xFAE1F022, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFFFF01BE, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSAX", 0xFAE1F022, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0xBFFF3FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSAX", 0xFAE1F022, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x2C09E608, 0xAAAA5555, 5, 0,
    ),
    (
        "SHSAX", 0xFAE1F022, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000000, 0xAAAA5555, 5, 0,
    ),
    (
        "USAX", 0xFAE1F042, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFFFF037D, 0xAAAA5555, 0, 0,
    ),
    (
        "USAX", 0xFAE1F042, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x7FFF7FFE, 0xAAAA5555, 15, 0,
    ),
    (
        "USAX", 0xFAE1F042, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x5813CC10, 0xAAAA5555, 3, 0,
    ),
    (
        "USAX", 0xFAE1F042, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000001, 0xAAAA5555, 12, 0,
    ),
    (
        "UQSAX", 0xFAE1F052, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x0000037D, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSAX", 0xFAE1F052, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSAX", 0xFAE1F052, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x0000FFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UQSAX", 0xFAE1F052, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000001, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSAX", 0xFAE1F062, 0x7F80017E, 0x01FF7F81, 0x00000000, 0xFFFF01BE, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSAX", 0xFAE1F062, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x3FFFBFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSAX", 0xFAE1F062, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0xAC09E608, 0xAAAA5555, 5, 0,
    ),
    (
        "UHSAX", 0xFAE1F062, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x00000000, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD", 0xFA81F082, 0x7FFFFFF0, 0x00000020, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QADD", 0xFA81F082, 0x80000000, 0x00000001, 0x00000000, 0x80000001, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD", 0xFA81F082, 0x40000000, 0x40000000, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QADD", 0xFA81F082, 0x00000005, 0x00000007, 0x00000000, 0x0000000C, 0xAAAA5555, 5, 0,
    ),
    (
        "QADD", 0xFA81F082, 0xC0000000, 0x90000000, 0x00000000, 0x80000000, 0xAAAA5555, 5, 1,
    ),
    (
        "QDADD", 0xFA81F092, 0x7FFFFFF0, 0x00000020, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QDADD", 0xFA81F092, 0x80000000, 0x00000001, 0x00000000, 0x80000001, 0xAAAA5555, 5, 1,
    ),
    (
        "QDADD", 0xFA81F092, 0x40000000, 0x40000000, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QDADD", 0xFA81F092, 0x00000005, 0x00000007, 0x00000000, 0x00000011, 0xAAAA5555, 5, 0,
    ),
    (
        "QDADD", 0xFA81F092, 0xC0000000, 0x90000000, 0x00000000, 0x80000000, 0xAAAA5555, 5, 1,
    ),
    (
        "QSUB", 0xFA81F0A2, 0x7FFFFFF0, 0x00000020, 0x00000000, 0x80000030, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB", 0xFA81F0A2, 0x80000000, 0x00000001, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QSUB", 0xFA81F0A2, 0x40000000, 0x40000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB", 0xFA81F0A2, 0x00000005, 0x00000007, 0x00000000, 0x00000002, 0xAAAA5555, 5, 0,
    ),
    (
        "QSUB", 0xFA81F0A2, 0xC0000000, 0x90000000, 0x00000000, 0xD0000000, 0xAAAA5555, 5, 0,
    ),
    (
        "QDSUB", 0xFA81F0B2, 0x7FFFFFF0, 0x00000020, 0x00000000, 0x80000021, 0xAAAA5555, 5, 1,
    ),
    (
        "QDSUB", 0xFA81F0B2, 0x80000000, 0x00000001, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "QDSUB", 0xFA81F0B2, 0x40000000, 0x40000000, 0x00000000, 0xC0000001, 0xAAAA5555, 5, 1,
    ),
    (
        "QDSUB", 0xFA81F0B2, 0x00000005, 0x00000007, 0x00000000, 0xFFFFFFFD, 0xAAAA5555, 5, 0,
    ),
    (
        "QDSUB", 0xFA81F0B2, 0xC0000000, 0x90000000, 0x00000000, 0x10000000, 0xAAAA5555, 5, 0,
    ),
    (
        "USAD8", 0xFB71F002, 0x7F80017E, 0x01FF7F81, 0x00000000, 0x0000017E, 0xAAAA5555, 5, 0,
    ),
    (
        "USADA8", 0xFB713002, 0x7F80017E, 0x01FF7F81, 0x00000100, 0x0000027E, 0xAAAA5555, 5, 0,
    ),
    (
        "USAD8", 0xFB71F002, 0x8000FFFF, 0x7FFF0001, 0x00000000, 0x000002FD, 0xAAAA5555, 5, 0,
    ),
    (
        "USADA8", 0xFB713002, 0x8000FFFF, 0x7FFF0001, 0x00000100, 0x000003FD, 0xAAAA5555, 5, 0,
    ),
    (
        "USAD8", 0xFB71F002, 0x12ABCD34, 0xFEDCBA98, 0x00000000, 0x00000194, 0xAAAA5555, 5, 0,
    ),
    (
        "USADA8", 0xFB713002, 0x12ABCD34, 0xFEDCBA98, 0x00000100, 0x00000294, 0xAAAA5555, 5, 0,
    ),
    (
        "USAD8", 0xFB71F002, 0xFFFF0000, 0x0001FFFF, 0x00000000, 0x000003FB, 0xAAAA5555, 5, 0,
    ),
    (
        "USADA8", 0xFB713002, 0xFFFF0000, 0x0001FFFF, 0x00000100, 0x000004FB, 0xAAAA5555, 5, 0,
    ),
    (
        "SSAT", 0xF3010000, 0x00000123, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810000, 0x00000123, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011000,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811000,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C0,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C0,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210000, 0x00000123, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10000, 0x00000123, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010007, 0x00000123, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810007, 0x00000123, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011007,
        0x00000123,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811007,
        0x00000123,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C7,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000024,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_ASR3",
        0xF3A100C7,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000024,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT16", 0xF3210007, 0x00000123, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10007, 0x00000123, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF301000F, 0x00000123, 0x00000000, 0x00000000, 0x00000123, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT", 0xF381000F, 0x00000123, 0x00000000, 0x00000000, 0x00000123, 0xAAAA5555, 5, 0,
    ),
    (
        "SSAT_LSL4",
        0xF301100F,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00001230,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF381100F,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00001230,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT_ASR3",
        0xF32100CF,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000024,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_ASR3",
        0xF3A100CF,
        0x00000123,
        0x00000000,
        0x00000000,
        0x00000024,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT16", 0xF321000F, 0x00000123, 0x00000000, 0x00000000, 0x00000123, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT16", 0xF3A1000F, 0x00000123, 0x00000000, 0x00000000, 0x00000123, 0xAAAA5555, 5, 0,
    ),
    (
        "SSAT", 0xF3010000, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810000, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011000,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFFFFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811000,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C0,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFFFFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C0,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210000, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10000, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010007, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFF80, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810007, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011007,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFFF80,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811007,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C7,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFFFC0,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_ASR3",
        0xF3A100C7,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210007, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFF80, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10007, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF301000F, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFE00, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT", 0xF381000F, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF301100F,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFE000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF381100F,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100CF,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0xFFFFFFC0,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_ASR3",
        0xF3A100CF,
        0xFFFFFE00,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF321000F, 0xFFFFFE00, 0x00000000, 0x00000000, 0xFFFFFE00, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT16", 0xF3A1000F, 0xFFFFFE00, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010000, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810000, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011000,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0xFFFFFFFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811000,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C0,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C0,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210000, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x0000FFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10000, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010007, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810007, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011007,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0xFFFFFFF0,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF3811007,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C7,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C7,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210007, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x007FFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10007, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x007F0000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF301000F, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x00007FFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF381000F, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x00007FFF, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF301100F,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0xFFFFFFF0,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF381100F,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100CF,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100CF,
        0x7FFFFFFF,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF321000F, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x7FFFFFFF, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT16", 0xF3A1000F, 0x7FFFFFFF, 0x00000000, 0x00000000, 0x7FFF0000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010000, 0x80000000, 0x00000000, 0x00000000, 0xFFFFFFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810000, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011000,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF3811000,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT_ASR3",
        0xF32100C0,
        0x80000000,
        0x00000000,
        0x00000000,
        0xFFFFFFFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C0,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210000, 0x80000000, 0x00000000, 0x00000000, 0xFFFF0000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10000, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010007, 0x80000000, 0x00000000, 0x00000000, 0xFFFFFF80, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810007, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011007,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF3811007,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT_ASR3",
        0xF32100C7,
        0x80000000,
        0x00000000,
        0x00000000,
        0xFFFFFF80,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C7,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210007, 0x80000000, 0x00000000, 0x00000000, 0xFF800000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10007, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF301000F, 0x80000000, 0x00000000, 0x00000000, 0xFFFF8000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF381000F, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF301100F,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "USAT_LSL4",
        0xF381100F,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        0,
    ),
    (
        "SSAT_ASR3",
        0xF32100CF,
        0x80000000,
        0x00000000,
        0x00000000,
        0xFFFF8000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100CF,
        0x80000000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF321000F, 0x80000000, 0x00000000, 0x00000000, 0x80000000, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT16", 0xF3A1000F, 0x80000000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010000, 0x0010F000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810000, 0x0010F000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011000,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811000,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C0,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C0,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00000000,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210000, 0x0010F000, 0x00000000, 0x00000000, 0x0000FFFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10000, 0x0010F000, 0x00000000, 0x00000000, 0x00000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF3010007, 0x0010F000, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF3810007, 0x0010F000, 0x00000000, 0x00000000, 0x0000007F, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF3011007,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF3811007,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100C7,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100C7,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x0000007F,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF3210007, 0x0010F000, 0x00000000, 0x00000000, 0x0010FF80, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT16", 0xF3A10007, 0x0010F000, 0x00000000, 0x00000000, 0x00100000, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT", 0xF301000F, 0x0010F000, 0x00000000, 0x00000000, 0x00007FFF, 0xAAAA5555, 5, 1,
    ),
    (
        "USAT", 0xF381000F, 0x0010F000, 0x00000000, 0x00000000, 0x00007FFF, 0xAAAA5555, 5, 1,
    ),
    (
        "SSAT_LSL4",
        0xF301100F,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_LSL4",
        0xF381100F,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT_ASR3",
        0xF32100CF,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "USAT_ASR3",
        0xF3A100CF,
        0x0010F000,
        0x00000000,
        0x00000000,
        0x00007FFF,
        0xAAAA5555,
        5,
        1,
    ),
    (
        "SSAT16", 0xF321000F, 0x0010F000, 0x00000000, 0x00000000, 0x0010F000, 0xAAAA5555, 5, 0,
    ),
    (
        "USAT16", 0xF3A1000F, 0x0010F000, 0x00000000, 0x00000000, 0x00100000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMUAD", 0xFB21F002, 0x80008000, 0x80008000, 0x70000000, 0x80000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMLAD", 0xFB213002, 0x80008000, 0x80008000, 0x70000000, 0xF0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMUSD", 0xFB41F002, 0x80008000, 0x80008000, 0x70000000, 0x00000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSD", 0xFB413002, 0x80008000, 0x80008000, 0x70000000, 0x70000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALD", 0xFBC104C2, 0x80008000, 0x80008000, 0x70000000, 0x5EADBEEF, 0xAAAA5556, 5, 0,
    ),
    (
        "SMLSLD", 0xFBD104C2, 0x80008000, 0x80008000, 0x70000000, 0xDEADBEEF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUADX", 0xFB21F012, 0x80008000, 0x80008000, 0x70000000, 0x80000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMLADX", 0xFB213012, 0x80008000, 0x80008000, 0x70000000, 0xF0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMUSDX", 0xFB41F012, 0x80008000, 0x80008000, 0x70000000, 0x00000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSDX", 0xFB413012, 0x80008000, 0x80008000, 0x70000000, 0x70000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALDX", 0xFBC104D2, 0x80008000, 0x80008000, 0x70000000, 0x5EADBEEF, 0xAAAA5556, 5, 0,
    ),
    (
        "SMLSLDX", 0xFBD104D2, 0x80008000, 0x80008000, 0x70000000, 0xDEADBEEF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMUL", 0xFB51F002, 0x80008000, 0x80008000, 0x70000000, 0x3FFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLA", 0xFB513002, 0x80008000, 0x80008000, 0x70000000, 0xAFFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLS", 0xFB613002, 0x80008000, 0x80008000, 0x70000000, 0x30007FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMULR", 0xFB51F012, 0x80008000, 0x80008000, 0x70000000, 0x3FFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLAR", 0xFB513012, 0x80008000, 0x80008000, 0x70000000, 0xAFFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLSR", 0xFB613012, 0x80008000, 0x80008000, 0x70000000, 0x30008000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F002, 0x80008000, 0x80008000, 0x70000000, 0x40000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113002, 0x80008000, 0x80008000, 0x70000000, 0xB0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULxy", 0xFB11F012, 0x80008000, 0x80008000, 0x70000000, 0x40000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113012, 0x80008000, 0x80008000, 0x70000000, 0xB0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULxy", 0xFB11F022, 0x80008000, 0x80008000, 0x70000000, 0x40000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113022, 0x80008000, 0x80008000, 0x70000000, 0xB0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULxy", 0xFB11F032, 0x80008000, 0x80008000, 0x70000000, 0x40000000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113032, 0x80008000, 0x80008000, 0x70000000, 0xB0000000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULWy", 0xFB31F002, 0x80008000, 0x80008000, 0x70000000, 0x3FFFC000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313002, 0x80008000, 0x80008000, 0x70000000, 0xAFFFC000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULWy", 0xFB31F012, 0x80008000, 0x80008000, 0x70000000, 0x3FFFC000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313012, 0x80008000, 0x80008000, 0x70000000, 0xAFFFC000, 0xAAAA5555, 5, 1,
    ),
    (
        "SMUAD", 0xFB21F002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xFFFF8001, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAD", 0xFB213002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xFFFF7F01, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUSD", 0xFB41F002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x80017FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSD", 0xFB413002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x80017EFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALD", 0xFBC104C2, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xDEAD3EF0, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLD", 0xFBD104C2, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x5EAF3EEE, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUADX", 0xFB21F012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xFFFF8001, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLADX", 0xFB213012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xFFFF7F01, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUSDX", 0xFB41F012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x80017FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSDX", 0xFB413012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x80017EFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALDX", 0xFBC104D2, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xDEAD3EF0, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLDX", 0xFBD104D2, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x5EAF3EEE, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMUL", 0xFB51F002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF7FFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLA", 0xFB513002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF7EFF, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLS", 0xFB613002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0007F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMULR", 0xFB51F012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF8000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLAR", 0xFB513012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF7F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLSR", 0xFB613012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0007F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0008000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0007F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0008000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0xC0007F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F022, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF0001, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113022, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFEFF01, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F032, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF0001, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113032, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFEFF01, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF4000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313002, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF3F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF4000, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313012, 0x7FFF8000, 0x7FFF7FFF, 0xFFFFFF00, 0x3FFF3F00, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUAD", 0xFB21F002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEA4017, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAD", 0xFB213002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEA401C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUSD", 0xFB41F002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0013C6B7, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSD", 0xFB413002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0013C6BC, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALD", 0xFBC104C2, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xDE97FF06, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLD", 0xFBD104C2, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xDEC185A6, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUADX", 0xFB21F012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x006040C8, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLADX", 0xFB213012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x006040CD, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUSDX", 0xFB41F012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x005FD390, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSDX", 0xFB413012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x005FD395, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLALDX", 0xFBC104D2, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xDF0DFFB7, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLDX", 0xFBD104D2, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xDF0D927F, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMUL", 0xFB51F002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BEC, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLA", 0xFB513002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BF1, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLS", 0xFB613002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0014C418, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMULR", 0xFB51F012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BEC, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLAR", 0xFB513012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BF1, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLSR", 0xFB613012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0014C419, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFFF0367, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFFF036C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x00600A2C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x00600A31, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F022, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0000369C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113022, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x000036A1, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F032, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3CB0, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113032, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3CB5, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x0000369E, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313002, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0x000036A3, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BEC, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313012, 0x1234ABCD, 0xFEDC0003, 0x00000005, 0xFFEB3BF1, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUAD", 0xFB21F002, 0x0003FFFD, 0x00020004, 0x80000000, 0xFFFFFFFA, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAD", 0xFB213002, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFFA, 0xAAAA5555, 5, 1,
    ),
    (
        "SMUSD", 0xFB41F002, 0x0003FFFD, 0x00020004, 0x80000000, 0xFFFFFFEE, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSD", 0xFB413002, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFEE, 0xAAAA5555, 5, 1,
    ),
    (
        "SMLALD", 0xFBC104C2, 0x0003FFFD, 0x00020004, 0x80000000, 0xDEADBEE9, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLD", 0xFBD104C2, 0x0003FFFD, 0x00020004, 0x80000000, 0xDEADBEDD, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUADX", 0xFB21F012, 0x0003FFFD, 0x00020004, 0x80000000, 0x00000006, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLADX", 0xFB213012, 0x0003FFFD, 0x00020004, 0x80000000, 0x80000006, 0xAAAA5555, 5, 0,
    ),
    (
        "SMUSDX", 0xFB41F012, 0x0003FFFD, 0x00020004, 0x80000000, 0xFFFFFFEE, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSDX", 0xFB413012, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFEE, 0xAAAA5555, 5, 1,
    ),
    (
        "SMLALDX", 0xFBC104D2, 0x0003FFFD, 0x00020004, 0x80000000, 0xDEADBEF5, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLSLDX", 0xFBD104D2, 0x0003FFFD, 0x00020004, 0x80000000, 0xDEADBEDD, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMUL", 0xFB51F002, 0x0003FFFD, 0x00020004, 0x80000000, 0x00000008, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLA", 0xFB513002, 0x0003FFFD, 0x00020004, 0x80000000, 0x80000008, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLS", 0xFB613002, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFF7, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMULR", 0xFB51F012, 0x0003FFFD, 0x00020004, 0x80000000, 0x00000008, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLAR", 0xFB513012, 0x0003FFFD, 0x00020004, 0x80000000, 0x80000008, 0xAAAA5555, 5, 0,
    ),
    (
        "SMMLSR", 0xFB613012, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFF8, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F002, 0x0003FFFD, 0x00020004, 0x80000000, 0xFFFFFFF4, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113002, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFF4, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULxy", 0xFB11F012, 0x0003FFFD, 0x00020004, 0x80000000, 0xFFFFFFFA, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113012, 0x0003FFFD, 0x00020004, 0x80000000, 0x7FFFFFFA, 0xAAAA5555, 5, 1,
    ),
    (
        "SMULxy", 0xFB11F022, 0x0003FFFD, 0x00020004, 0x80000000, 0x0000000C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113022, 0x0003FFFD, 0x00020004, 0x80000000, 0x8000000C, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULxy", 0xFB11F032, 0x0003FFFD, 0x00020004, 0x80000000, 0x00000006, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAxy", 0xFB113032, 0x0003FFFD, 0x00020004, 0x80000000, 0x80000006, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F002, 0x0003FFFD, 0x00020004, 0x80000000, 0x0000000F, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313002, 0x0003FFFD, 0x00020004, 0x80000000, 0x8000000F, 0xAAAA5555, 5, 0,
    ),
    (
        "SMULWy", 0xFB31F012, 0x0003FFFD, 0x00020004, 0x80000000, 0x00000007, 0xAAAA5555, 5, 0,
    ),
    (
        "SMLAWy", 0xFB313012, 0x0003FFFD, 0x00020004, 0x80000000, 0x80000007, 0xAAAA5555, 5, 0,
    ),
];

#[test]
fn test_dsp_simd_saturating_multiply_vectors() {
    let mut failures = Vec::new();
    for &(name, op, r1, r2, r3, e0, e4, ge, q) in DSP_VECTORS {
        let mut cpu = CortexM::new();
        let mut bus = MockBus::new();
        cpu.pc = 0x1000;
        cpu.r0 = 0xDEAD_BEEF;
        cpu.r1 = r1;
        cpu.r2 = r2;
        cpu.r3 = r3;
        cpu.r4 = 0xAAAA_5555;
        cpu.set_ge(0b0101);
        cpu.xpsr &= !(1 << 27);
        bus.write_u16(0x1000, (op >> 16) as u16).unwrap();
        bus.write_u16(0x1002, op as u16).unwrap();
        let cfg = bus.config.clone();
        if let Err(e) = cpu.step_internal(&mut bus, &[], &cfg) {
            failures.push(format!(
                "{name} {op:08X} r1={r1:08X} r2={r2:08X}: error {e:?}"
            ));
            continue;
        }
        let got_q = (cpu.xpsr >> 27) & 1;
        if cpu.r0 != e0 || cpu.r4 != e4 || cpu.get_ge() != ge || got_q != q {
            failures.push(format!(
                "{name} {op:08X} r1={r1:08X} r2={r2:08X} r3={r3:08X}: \
                 got r0={:08X} r4={:08X} ge={:04b} q={got_q}, want r0={e0:08X} r4={e4:08X} ge={ge:04b} q={q}",
                cpu.r0,
                cpu.r4,
                cpu.get_ge()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn test_sel_after_parallel_add_uses_ge() {
    // UADD8 sets GE per byte; SEL then selects per byte (the strlen idiom),
    // here after a Q-less halving form that must NOT disturb GE.
    let mut cpu = CortexM::new();
    let mut bus = MockBus::new();
    cpu.pc = 0x1000;
    cpu.r1 = 0x0000_FF01;
    cpu.r2 = 0x0000_0100; // carry out in byte 1 only (0xFF + 0x01)
    run_test_instr(&mut cpu, &mut bus, 0xFA81_F042, true); // UADD8 r0, r1, r2
    assert_eq!(cpu.get_ge(), 0b0010);
    cpu.r3 = 0x1111_1111;
    cpu.r4 = 0x2222_2222;
    run_test_instr(&mut cpu, &mut bus, 0xFA81_F062, true); // UHADD8 r0, r1, r2
    assert_eq!(cpu.get_ge(), 0b0010, "UHADD8 must leave GE alone");
    run_test_instr(&mut cpu, &mut bus, 0xFAA3_F584, true); // SEL r5, r3, r4
    assert_eq!(cpu.r5, 0x2222_1122);
}

#[test]
fn idle_wfi_keeps_resume_instruction_until_masked_wake() {
    use crate::DebugControl;
    for fast in [false, true] {
        let mut m = wfi_idle_machine(fast);
        m.cpu.primask = true;
        m.bus.write_u16(2, 0x2007).unwrap(); // movs r0, #7
        m.run(Some(12)).unwrap();
        assert_eq!((m.cpu.pc, m.cpu.r0), (2, 0));
        m.cpu.set_exception_pending(15);
        m.step().unwrap();
        assert_eq!((m.cpu.pc, m.cpu.r0, m.total_cycles), (4, 7, 13));
    }
}

#[test]
fn mpu_alternating_data_spans_track_permissions_and_region_file() {
    use crate::peripherals::armv8m_mpu::{Armv8mMpu, PERM_READ, PERM_WRITE};
    let mut cpu = CortexM::new();
    let mut mpu = Armv8mMpu::new(8);
    mpu.write_u32(0x04, 5).unwrap(); // privileged background
    cpu.set_shared_mpu_v8(mpu.armv8m_mpu_state().unwrap());
    let ram = 0x2000_0000;
    assert!(cpu.mpu_allows(ram, PERM_WRITE, false));
    assert!(cpu.mpu_allows(0, PERM_READ, false));
    assert!(cpu.mpu_allows(ram, PERM_WRITE, false));
    // Same generation, different region file, no background.
    let mut strict = Armv8mMpu::new(8);
    strict.write_u32(0x04, 1).unwrap();
    cpu.set_shared_mpu_v8(strict.armv8m_mpu_state().unwrap());
    assert!(!cpu.mpu_allows(ram, PERM_WRITE, false));
    assert!(!cpu.mpu_allows(0, PERM_READ, false));
    strict.write_u32(0x0C, ram | 4).unwrap(); // privileged read only
    strict.write_u32(0x10, ram | 1).unwrap();
    assert!(cpu.mpu_allows(ram, PERM_READ, false));
    assert!(!cpu.mpu_allows(0, PERM_READ, false));
    assert!(!cpu.mpu_allows(ram, PERM_WRITE, false));
    cpu.control = 1;
    assert!(!cpu.mpu_allows(ram, PERM_READ, false));
}
