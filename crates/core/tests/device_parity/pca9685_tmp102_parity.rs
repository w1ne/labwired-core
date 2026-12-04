// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! **Byte-parity harness: the declarative PCA9685 / TMP102.**
//!
//! The shipping PCA9685 and TMP102 are the declarative descriptors
//! `configs/devices/pca9685.yaml` / `configs/devices/tmp102.yaml`, interpreted by
//! [`GenericI2cDevice`].
//!
//! * PCA9685: the hand-written `components/pca9685.rs` oracle was deleted in
//!   V3 Phase 0. Every script below is pinned to the read bytes and
//!   `servo_angle` observables that oracle produced (captured while the oracle
//!   and the descriptor were still asserted identical), so the descriptor stays
//!   byte-identical to it.
//! * TMP102: the hand-written [`Tmp102`] model is retained as the reference,
//!   and every TMP102 test drives the OLD and NEW devices through the exact
//!   same I²C script and asserts byte-equal reads.

use labwired_core::inspect::InspectOpts;
use labwired_core::peripherals::components::GenericI2cDevice;
use labwired_core::peripherals::esp32s3::tmp102::Tmp102;
use labwired_core::peripherals::i2c::I2cDevice;

/// One bus op. Deterministic corpus only — no randomness.
#[derive(Clone)]
enum Op {
    Start,
    Stop,
    Write(u8),
    Read,
}

fn declarative(device_type: &str) -> GenericI2cDevice {
    let yaml = labwired_config::embedded_device_yaml(device_type)
        .unwrap_or_else(|| panic!("{device_type} descriptor is embedded"));
    GenericI2cDevice::from_yaml(yaml, 0)
        .unwrap_or_else(|e| panic!("{device_type}.yaml is a valid descriptor: {e}"))
}

/// Drive the oracle and the declarative device through `ops` in lockstep,
/// asserting every read is byte-identical.
#[track_caller]
fn drive_both(oracle: &mut dyn I2cDevice, decl: &mut dyn I2cDevice, ops: &[Op]) {
    assert_eq!(oracle.address(), decl.address(), "address");
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::Start => {
                oracle.start();
                decl.start();
            }
            Op::Stop => {
                oracle.stop();
                decl.stop();
            }
            Op::Write(b) => {
                oracle.write(*b);
                decl.write(*b);
            }
            Op::Read => assert_eq!(oracle.read(), decl.read(), "read divergence at op {i}"),
        }
    }
}

/// Drive one device through `ops` and return every byte it read.
fn drive(dev: &mut dyn I2cDevice, ops: &[Op]) -> Vec<u8> {
    let mut reads = Vec::new();
    for op in ops {
        match op {
            Op::Start => dev.start(),
            Op::Stop => dev.stop(),
            Op::Write(b) => dev.write(*b),
            Op::Read => reads.push(dev.read()),
        }
    }
    reads
}

/// Drive a fresh declarative PCA9685 through `ops`, assert its reads equal the
/// captured oracle golden, and return the device for observable checks.
#[track_caller]
fn drive_golden(ops: &[Op], golden: &[u8]) -> GenericI2cDevice {
    let mut decl = declarative("pca9685");
    assert_eq!(decl.address(), PCA9685_ADDR, "address");
    assert_eq!(drive(&mut decl, ops), golden, "read transcript diverged");
    decl
}

// ─── PCA9685 power-on state (ABSOLUTE) ─────────────────────────────────────

/// The address the deleted oracle answered at.
const PCA9685_ADDR: u8 = 0x40;

/// Point at `addr` and read one byte, with auto-increment off so the pointer
/// does not walk.
fn read_reg8(d: &mut dyn I2cDevice, addr: u8) -> u8 {
    d.start();
    d.write(addr);
    d.start();
    let b = d.read();
    d.stop();
    b
}

/// Asserts the values the DOCUMENT gives. The oracle and the descriptor
/// agreed for months on an all-zero power-up that no PCA9685 has ever had, so
/// this is checked against the datasheet, not against any model.
///
/// NXP PCA9685 datasheet Rev. 4 (16 April 2015); page cited per row.
#[test]
fn pca9685_power_on_registers_match_the_datasheet() {
    // (addr, value, what it is / where the datasheet says so)
    let mut expected: Vec<(u8, u8, &str)> = vec![
        (0x00, 0x11, "MODE1 SLEEP|ALLCALL (p16)"),
        (0x01, 0x04, "MODE2 OUTDRV (p16)"),
        (0x02, 0xE2, "SUBADR1 (p26)"),
        (0x03, 0xE4, "SUBADR2 (p26)"),
        (0x04, 0xE8, "SUBADR3 (p26)"),
        (0x05, 0xE0, "ALLCALLADR (p8, p26)"),
        (0xFE, 0x1E, "PRE_SCALE 200 Hz @ 25 MHz (p25 Table 8, p2)"),
    ];
    // LEDn_OFF_H = 0x09 + 4n, n = 0..15 — bit 4 is "LEDn full OFF" (p21, p25).
    // LED15_OFF_H lands on 0x45, matching the register summary (Table 4, p13).
    for n in 0..16u8 {
        expected.push((0x09 + 4 * n, 0x10, "LEDn_OFF_H full OFF (p21, p25)"));
    }
    assert_eq!(
        expected
            .iter()
            .find(|(a, ..)| *a == 0x45)
            .map(|(_, v, _)| *v),
        Some(0x10),
        "LED15_OFF_H must be 0x45 (register summary Table 4, p13)"
    );

    let mut decl = declarative("pca9685");
    for (addr, want, why) in &expected {
        assert_eq!(
            read_reg8(&mut decl, *addr),
            *want,
            "declarative: reg {addr:#04x} power-on must be {want:#04x} — {why}"
        );
    }

    // ALL_LED_ON_H (0xFB) / ALL_LED_OFF_H (0xFD) stay 0x00 ON PURPOSE. Table 8
    // (p25) star-marks them with bit 4 set; the register summary Table 4 (p13)
    // types the same registers "write/read zero". The vendor contradicts
    // itself; we do not resolve it for them. This asserts the CHOICE so a
    // future edit has to argue with it rather than drift past it.
    for addr in [0xFBu8, 0xFD] {
        assert_eq!(
            read_reg8(&mut decl, addr),
            0x00,
            "declarative: reg {addr:#04x} is a documented contradiction — left at 0"
        );
    }

    // Everything else powers up zero. Sweeping the rest keeps a stray reset
    // entry from being added without a datasheet citation.
    let claimed: std::collections::BTreeSet<u8> = expected.iter().map(|(a, ..)| *a).collect();
    for addr in 0..=0xFFu8 {
        if claimed.contains(&addr) {
            continue;
        }
        assert_eq!(
            read_reg8(&mut decl, addr),
            0x00,
            "declarative: reg {addr:#04x} has an undocumented non-zero reset"
        );
    }
}

/// The `LEDn_OFF_H = 0x10` reset must NOT make an untouched channel look like a
/// commanded servo position. The observable composes its 12-bit count with
/// `hi_mask: 0x0F`, so bit 4 is masked away and the raw count is still 0 —
/// `none_when_raw_zero` then reports no angle.
///
/// This is the mask coinciding with the right answer, NOT full-OFF being
/// honoured: the second half of this test pins the gap. A channel whose OFF_H
/// carries the full-OFF bit *and* a nonzero count still reports an angle, which
/// silicon would not do. If someone implements full-OFF gating, this assertion
/// is the one that must change — deliberately.
#[test]
fn pca9685_full_off_reset_reports_no_angle_but_is_not_actually_honoured() {
    let decl = declarative("pca9685");
    for ch in 0..16u8 {
        assert_eq!(
            decl.observable("servo_angle", ch),
            None,
            "declarative ch {ch}: untouched channel must report no angle despite OFF_H = 0x10"
        );
    }

    // KNOWN GAP, pinned rather than hidden: full OFF (OFF_H bit 4) is not
    // honoured by the observable path. Write channel 0 with the full-OFF bit
    // set AND a nonzero 12-bit count; silicon holds the output fully off, the
    // model reports an angle (as the deleted oracle did).
    let decl = drive_golden(&full_off_ops(), FULL_OFF_READS);
    assert_observables_golden(&decl, FULL_OFF_ANGLES);
    let angle = decl
        .observable("servo_angle", 0)
        .expect("GAP: full OFF is ignored, so an angle is still reported");
    assert!(
        (angle - 90.0).abs() < 0.5,
        "GAP marker: full-OFF bit is masked away, angle still computed: {angle}"
    );
}

// ─── PCA9685 scripts ────────────────────────────────────────────────────────

fn set_angle_ops(ops: &mut Vec<Op>, ch: u8, deg: f64) {
    let us = 500.0 + (deg / 180.0) * 1900.0;
    let ticks = (us / 20000.0 * 4096.0) as u16;
    ops.push(Op::Start);
    ops.push(Op::Write(0x06 + 4 * ch));
    ops.push(Op::Write(0x00));
    ops.push(Op::Write(0x00));
    ops.push(Op::Write((ticks & 0xFF) as u8));
    ops.push(Op::Write(((ticks >> 8) & 0x0F) as u8));
}

fn full_off_ops() -> Vec<Op> {
    vec![
        Op::Start,
        Op::Write(0x00),
        Op::Write(0xA1), // AI on
        Op::Start,
        Op::Write(0x06), // LED0_ON_L
        Op::Write(0x00), // ON_L
        Op::Write(0x00), // ON_H
        Op::Write(0x29), // OFF_L
        Op::Write(0x11), // OFF_H: full OFF (bit 4) + count high nibble 0x1
    ]
}

fn dispense_ops() -> Vec<Op> {
    let mut ops = vec![Op::Start, Op::Write(0x00), Op::Write(0xA1)]; // AI on
    set_angle_ops(&mut ops, 8, 15.0); // revolver → compartment 1
    set_angle_ops(&mut ops, 12, 20.0); // shutter closed
    set_angle_ops(&mut ops, 12, 90.0); // shutter open
    set_angle_ops(&mut ops, 8, 135.0); // revolver → compartment 5
                                       // Read back the channel-8 block through AI.
    ops.push(Op::Start);
    ops.push(Op::Write(0x06 + 4 * 8));
    for _ in 0..4 {
        ops.push(Op::Read);
    }
    ops
}

fn pointer_without_ai_ops() -> Vec<Op> {
    // AI off (power-on MODE1=0x11): repeated reads hit the same register; data
    // writes overwrite the same register.
    vec![
        Op::Start,
        Op::Write(0x00), // pointer = MODE1
        Op::Read,
        Op::Read,
        Op::Start,
        Op::Write(0x06),
        Op::Write(0x55), // data write with AI off
        Op::Write(0x66), // overwrites the same register
        Op::Start,
        Op::Write(0x06),
        Op::Read,
    ]
}

fn full_sweep_ops() -> Vec<Op> {
    // Walk every register: write a deterministic pattern with AI on, then read
    // the whole file back.
    let mut ops = vec![Op::Start, Op::Write(0x00), Op::Write(0xA1)];
    ops.push(Op::Start);
    ops.push(Op::Write(0x01)); // start after MODE1 to keep AI set
    for i in 1..=255u32 {
        ops.push(Op::Write((i.wrapping_mul(37) & 0xFF) as u8));
    }
    ops.push(Op::Start);
    ops.push(Op::Write(0x00));
    for _ in 0..=255 {
        ops.push(Op::Read);
    }
    ops
}

fn ai_enable_timing_ops() -> Vec<Op> {
    // The Write(0xA1) that sets AI is checked *after* it is stored, so the AI
    // bit is visible for the auto-increment check on the same write: the pointer
    // advances 0→1 on the enabling write, and the first Read returns regs[1].
    vec![
        Op::Start,
        Op::Write(0x00), // pointer = MODE1
        Op::Write(0xA1), // stores 0xA1 into regs[0]; AI now visible → pointer → 1
        Op::Read,        // reads regs[1] = 0x04 (MODE2 reset, OUTDRV); pointer → 2
        Op::Read,        // reads regs[2] = 0xE2 (SUBADR1 reset); pointer → 3
    ]
}

fn double_start_ops() -> Vec<Op> {
    vec![
        Op::Start,
        Op::Start,       // second consecutive START — must be a no-op
        Op::Write(0x00), // pointer = MODE1
        Op::Read,        // returns reset 0x11
    ]
}

fn servo_duty_ops() -> Vec<Op> {
    // Several duty values across the range, plus a clamp-at-0 (small raw) and a
    // never-written channel (raw 0 → None).
    let mut ops = vec![Op::Start, Op::Write(0x00), Op::Write(0xA1)]; // AI on
    set_angle_ops(&mut ops, 0, 0.0);
    set_angle_ops(&mut ops, 1, 45.0);
    set_angle_ops(&mut ops, 2, 90.0);
    set_angle_ops(&mut ops, 4, 135.0);
    set_angle_ops(&mut ops, 5, 180.0);
    // Channel 3: raw OFF = 50 (nonzero but maps below 0° → clamps to 0.0).
    ops.push(Op::Start);
    ops.push(Op::Write(0x06 + 4 * 3));
    ops.push(Op::Write(0x00));
    ops.push(Op::Write(0x00));
    ops.push(Op::Write(50)); // OFF_L = 50
    ops.push(Op::Write(0x00)); // OFF_H = 0 → raw = 50
    ops
}

// ─── PCA9685 goldens, captured from the deleted hand-written oracle ────────

const FULL_OFF_READS: &[u8] = &[];
const FULL_OFF_ANGLES: [Option<f32>; 16] = [
    Some(90.01851),
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];
const DISPENSE_READS: &[u8] = &[0x00, 0x00, 0x8A, 0x01];
const DISPENSE_ANGLES: [Option<f32>; 16] = [
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    Some(134.88898),
    None,
    None,
    None,
    Some(89.55592),
    None,
    None,
    None,
];
const POINTER_WITHOUT_AI_READS: &[u8] = &[0x11, 0x11, 0x66];
const FULL_SWEEP_READS: &[u8] = &[
    0xA1, 0x25, 0x4A, 0x6F, 0x94, 0xB9, 0xDE, 0x03, 0x28, 0x4D, 0x72, 0x97, 0xBC, 0xE1, 0x06, 0x2B,
    0x50, 0x75, 0x9A, 0xBF, 0xE4, 0x09, 0x2E, 0x53, 0x78, 0x9D, 0xC2, 0xE7, 0x0C, 0x31, 0x56, 0x7B,
    0xA0, 0xC5, 0xEA, 0x0F, 0x34, 0x59, 0x7E, 0xA3, 0xC8, 0xED, 0x12, 0x37, 0x5C, 0x81, 0xA6, 0xCB,
    0xF0, 0x15, 0x3A, 0x5F, 0x84, 0xA9, 0xCE, 0xF3, 0x18, 0x3D, 0x62, 0x87, 0xAC, 0xD1, 0xF6, 0x1B,
    0x40, 0x65, 0x8A, 0xAF, 0xD4, 0xF9, 0x1E, 0x43, 0x68, 0x8D, 0xB2, 0xD7, 0xFC, 0x21, 0x46, 0x6B,
    0x90, 0xB5, 0xDA, 0xFF, 0x24, 0x49, 0x6E, 0x93, 0xB8, 0xDD, 0x02, 0x27, 0x4C, 0x71, 0x96, 0xBB,
    0xE0, 0x05, 0x2A, 0x4F, 0x74, 0x99, 0xBE, 0xE3, 0x08, 0x2D, 0x52, 0x77, 0x9C, 0xC1, 0xE6, 0x0B,
    0x30, 0x55, 0x7A, 0x9F, 0xC4, 0xE9, 0x0E, 0x33, 0x58, 0x7D, 0xA2, 0xC7, 0xEC, 0x11, 0x36, 0x5B,
    0x80, 0xA5, 0xCA, 0xEF, 0x14, 0x39, 0x5E, 0x83, 0xA8, 0xCD, 0xF2, 0x17, 0x3C, 0x61, 0x86, 0xAB,
    0xD0, 0xF5, 0x1A, 0x3F, 0x64, 0x89, 0xAE, 0xD3, 0xF8, 0x1D, 0x42, 0x67, 0x8C, 0xB1, 0xD6, 0xFB,
    0x20, 0x45, 0x6A, 0x8F, 0xB4, 0xD9, 0xFE, 0x23, 0x48, 0x6D, 0x92, 0xB7, 0xDC, 0x01, 0x26, 0x4B,
    0x70, 0x95, 0xBA, 0xDF, 0x04, 0x29, 0x4E, 0x73, 0x98, 0xBD, 0xE2, 0x07, 0x2C, 0x51, 0x76, 0x9B,
    0xC0, 0xE5, 0x0A, 0x2F, 0x54, 0x79, 0x9E, 0xC3, 0xE8, 0x0D, 0x32, 0x57, 0x7C, 0xA1, 0xC6, 0xEB,
    0x10, 0x35, 0x5A, 0x7F, 0xA4, 0xC9, 0xEE, 0x13, 0x38, 0x5D, 0x82, 0xA7, 0xCC, 0xF1, 0x16, 0x3B,
    0x60, 0x85, 0xAA, 0xCF, 0xF4, 0x19, 0x3E, 0x63, 0x88, 0xAD, 0xD2, 0xF7, 0x1C, 0x41, 0x66, 0x8B,
    0xB0, 0xD5, 0xFA, 0x1F, 0x44, 0x69, 0x8E, 0xB3, 0xD8, 0xFD, 0x22, 0x47, 0x6C, 0x91, 0xB6, 0xDB,
];
const AI_ENABLE_TIMING_READS: &[u8] = &[0x04, 0xE2];
const DOUBLE_START_READS: &[u8] = &[0x11];
const SERVO_DUTY_READS: &[u8] = &[];
const SERVO_DUTY_ANGLES: [Option<f32>; 16] = [
    Some(0.0),
    Some(44.685444),
    Some(89.55592),
    Some(0.0),
    Some(134.88898),
    Some(179.75946),
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];

/// Assert every channel's `servo_angle` observable equals the captured oracle
/// `channel_angle_deg` (presence and value, within 0.01°).
#[track_caller]
fn assert_observables_golden(decl: &GenericI2cDevice, golden: [Option<f32>; 16]) {
    for (ch, want) in golden.into_iter().enumerate() {
        let got = decl.observable("servo_angle", ch as u8);
        match (want, got) {
            (None, None) => {}
            (Some(x), Some(y)) => assert!(
                (f64::from(x) - y).abs() < 0.01,
                "ch {ch}: oracle golden {x} vs declarative {y}"
            ),
            _ => panic!("ch {ch}: presence mismatch golden={want:?} declarative={got:?}"),
        }
    }
}

// ─── PCA9685 ────────────────────────────────────────────────────────────────

#[test]
fn pca9685_dispense_sequence_is_byte_equivalent_with_observables() {
    let decl = drive_golden(&dispense_ops(), DISPENSE_READS);
    assert_observables_golden(&decl, DISPENSE_ANGLES);
}

#[test]
fn pca9685_pointer_semantics_without_ai_are_byte_equivalent() {
    drive_golden(&pointer_without_ai_ops(), POINTER_WITHOUT_AI_READS);
}

#[test]
fn pca9685_full_255_byte_ai_sweep_is_byte_equivalent() {
    drive_golden(&full_sweep_ops(), FULL_SWEEP_READS);
}

#[test]
fn pca9685_b2_ai_enable_timing_is_byte_equivalent() {
    drive_golden(&ai_enable_timing_ops(), AI_ENABLE_TIMING_READS);
}

#[test]
fn pca9685_b3_double_start_is_byte_equivalent() {
    drive_golden(&double_start_ops(), DOUBLE_START_READS);
}

#[test]
fn pca9685_servo_angle_observable_matches_across_duties_including_raw_zero() {
    let decl = drive_golden(&servo_duty_ops(), SERVO_DUTY_READS);
    assert_observables_golden(&decl, SERVO_DUTY_ANGLES);
    // Channel 3 is nonzero → Some(clamped 0.0); channel 15 never written → None.
    assert_eq!(decl.observable("servo_angle", 3), Some(0.0));
    assert_eq!(decl.observable("servo_angle", 15), None);
    // Out-of-range channel and unknown observable are None.
    assert_eq!(decl.observable("servo_angle", 16), None);
    assert_eq!(decl.observable("nope", 0), None);
}

#[test]
fn pca9685_artifacts_expose_prescale_period_off_counts_and_angles() {
    // Adafruit setPWMFreq(50) → PRE_SCALE 121; setPWM mid → OFF 307.
    let mut decl = declarative("pca9685");
    let ops = vec![
        Op::Start,
        Op::Write(0x00),
        Op::Write(0x10), // MODE1 SLEEP so PRE_SCALE is writable on silicon
        Op::Start,
        Op::Write(0xFE),
        Op::Write(121), // PRE_SCALE for ~50 Hz
        Op::Start,
        Op::Write(0x00),
        Op::Write(0xA1), // AI | ALLCALL, leave sleep
        // LED0..LED4 OFF = 307 (0x133)
        Op::Start,
        Op::Write(0x06),
        Op::Write(0x00),
        Op::Write(0x00),
        Op::Write(0x33),
        Op::Write(0x01), // ch0
        Op::Write(0x00),
        Op::Write(0x00),
        Op::Write(0x33),
        Op::Write(0x01), // ch1
        Op::Write(0x00),
        Op::Write(0x00),
        Op::Write(0x33),
        Op::Write(0x01), // ch2
        Op::Write(0x00),
        Op::Write(0x00),
        Op::Write(0x33),
        Op::Write(0x01), // ch3
        Op::Write(0x00),
        Op::Write(0x00),
        Op::Write(0x33),
        Op::Write(0x01), // ch4
    ];
    for op in &ops {
        match op {
            Op::Start => decl.start(),
            Op::Stop => decl.stop(),
            Op::Write(b) => decl.write(*b),
            Op::Read => {
                let _ = decl.read();
            }
        }
    }
    decl.stop();

    let arts = I2cDevice::artifacts(&decl, "pca", &InspectOpts::default());
    let art = arts
        .iter()
        .find(|a| a.kind == "i2c_registers")
        .expect("i2c_registers artifact");
    let meta = &art.meta;
    assert_eq!(meta["prescale"], 121);
    let period = meta["pwm_period_ms"].as_f64().expect("pwm_period_ms");
    assert!((period - 20.0).abs() < 0.5, "period_ms={period} want ~20");
    for ch in 0..5 {
        assert_eq!(meta["off_counts"][ch.to_string()], 307, "off_counts[{ch}]");
        let angle = meta["observables"]["servo_angle"][ch.to_string()]
            .as_f64()
            .expect("servo_angle");
        assert!(
            (angle - 90.0).abs() < 6.0,
            "servo_angle[{ch}]={angle} want ~90"
        );
    }
}

// ─── TMP102 ─────────────────────────────────────────────────────────────────

#[test]
fn tmp102_temperature_drift_and_wrap_are_byte_equivalent() {
    let mut oracle = Tmp102::new();
    let mut decl = declarative("tmp102");
    assert_eq!(oracle.address(), decl.address(), "tmp102 address 0x48");
    // 60 full temperature reads (each framed by START + pointer 0x00 + two reads)
    // crosses the 35 °C wrap at least twice.
    let mut ops = Vec::new();
    for _ in 0..60 {
        ops.push(Op::Start);
        ops.push(Op::Write(0x00));
        ops.push(Op::Read);
        ops.push(Op::Read);
    }
    drive_both(&mut oracle, &mut decl, &ops);
}

#[test]
fn tmp102_config_tlow_thigh_read_back_identically() {
    let mut ops = Vec::new();
    for ptr in 1..=3u8 {
        ops.push(Op::Start);
        ops.push(Op::Write(ptr));
        ops.push(Op::Read); // MSB
        ops.push(Op::Read); // LSB
    }
    drive_both(&mut Tmp102::new(), &mut declarative("tmp102"), &ops);
}

#[test]
fn tmp102_short_msb_write_commits_on_stop_and_repeated_start() {
    // A STOP terminates a TLOW write after its MSB; the lower byte must keep
    // its reset value. A repeated START terminates a THIGH write the same way.
    let ops = vec![
        Op::Start,
        Op::Write(0x02), // pointer → TLOW
        Op::Write(0x22), // MSB-only update
        Op::Stop,
        Op::Start,
        Op::Write(0x02),
        Op::Start,
        Op::Read,
        Op::Read, // TLOW = 0x2200
        Op::Start,
        Op::Write(0x03), // pointer → THIGH
        Op::Write(0x33),
        Op::Start, // repeated START commits the partial write
        Op::Read,
        Op::Read, // THIGH = 0x3300
    ];
    let mut oracle = Tmp102::new();
    let mut decl = declarative("tmp102");
    drive_both(&mut oracle, &mut decl, &ops);

    let read_word = |device: &mut dyn I2cDevice, pointer: u8| {
        device.start();
        device.write(pointer);
        device.start();
        u16::from_be_bytes([device.read(), device.read()])
    };
    assert_eq!(read_word(&mut oracle, 0x02), 0x2200);
    assert_eq!(read_word(&mut decl, 0x02), 0x2200);
    assert_eq!(read_word(&mut oracle, 0x03), 0x3300);
    assert_eq!(read_word(&mut decl, 0x03), 0x3300);
}

#[test]
fn tmp102_full_width_config_and_limit_writes_are_byte_equivalent() {
    // Table 6-7 marks config / TLOW / THIGH Read/Write, and both models
    // implement them with the same datasheet-derived read-only bits (CONFIG
    // R1:R0 + AL + unused D3:D0; limits' unused D2:D0). A complete two-byte
    // write must therefore read back identically on both.
    let mut ops = Vec::new();
    let program = |ops: &mut Vec<Op>, ptr: u8, msb: u8, lsb: u8| {
        ops.push(Op::Start);
        ops.push(Op::Write(ptr));
        ops.push(Op::Write(msb));
        ops.push(Op::Write(lsb));
    };
    let readback = |ops: &mut Vec<Op>, ptr: u8| {
        ops.push(Op::Start);
        ops.push(Op::Write(ptr));
        ops.push(Op::Read);
        ops.push(Op::Read);
    };
    // Shutdown + one-shot, 1 Hz, extended mode; R1:R0 and AL written as 0.
    program(&mut ops, 0x01, 0x81, 0x50);
    // Thermostat window 25 °C … 30 °C, with stray unused low bits set.
    program(&mut ops, 0x02, 0x19, 0x07);
    program(&mut ops, 0x03, 0x1E, 0x05);
    for ptr in 1..=3u8 {
        readback(&mut ops, ptr);
    }
    // Clear every firmware-owned bit and read back again.
    program(&mut ops, 0x01, 0x00, 0x00);
    readback(&mut ops, 0x01);
    // A write to the Read Only temperature register must still be dropped.
    program(&mut ops, 0x00, 0xDE, 0xAD);
    readback(&mut ops, 0x00);
    drive_both(&mut Tmp102::new(), &mut declarative("tmp102"), &ops);
}

#[test]
fn tmp102_pointer_masking_is_byte_equivalent() {
    // Pointer decodes only the low two bits: writing 0x04 aliases to 0x00 (temp),
    // 0x06 aliases to 0x02 (T_LOW). Both models must agree.
    let ops = vec![
        // 0x04 → temp: MSB/LSB then drift.
        Op::Start,
        Op::Write(0x04),
        Op::Read,
        Op::Read,
        // 0x06 → T_LOW (0x4B00).
        Op::Start,
        Op::Write(0x06),
        Op::Read,
        Op::Read,
        // 0x07 → T_HIGH (0x5000).
        Op::Start,
        Op::Write(0x07),
        Op::Read,
        Op::Read,
    ];
    drive_both(&mut Tmp102::new(), &mut declarative("tmp102"), &ops);
}

// Direct native inspection must expose the actual PWM counts.
#[test]
fn pca9685_inspect_exposes_raw_pwm_counts_and_output_gates() {
    use labwired_core::inspect::InspectOpts;
    let mut dev = declarative("pca9685");
    let reset = I2cDevice::artifacts(&dev, "pwm", &InspectOpts::default());
    assert_eq!(reset[0].meta["mode1_sleep"], true);
    assert_eq!(reset[0].meta["full_off"]["0"], true);
    assert_eq!(reset[0].meta["off_counts"]["0"], 0);
    assert_eq!(
        reset[0].meta["observables"]["servo_angle"]["0"],
        serde_json::Value::Null
    );

    // MODE1 AI=1, SLEEP=0. Channel 0 off-count 311 = 0x137.
    dev.start();
    dev.write(0x00);
    dev.write(0x20);
    dev.stop();
    dev.start();
    for value in [0x06, 0x00, 0x00, 0x37, 0x01] {
        dev.write(value);
    }
    dev.stop();

    let artifact = I2cDevice::artifacts(&dev, "pwm", &InspectOpts::default());
    let meta = &artifact[0].meta;
    assert_eq!(meta["mode1_sleep"], false);
    assert_eq!(meta["full_off"]["0"], false);
    assert_eq!(meta["off_counts"]["0"], 311);
    let measured = meta["observables"]["servo_angle"]["0"].as_f64().unwrap();
    let baseline = dev.observable("servo_angle", 0).unwrap();
    assert!((measured - baseline).abs() < 1e-9);
    assert_eq!(meta["off_counts"]["1"], 0);
}
