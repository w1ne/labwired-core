// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! **Byte-parity harness: declarative VEML7700 vs the deleted oracle's goldens.**
//!
//! The shipping VEML7700 is the declarative descriptor
//! `configs/devices/veml7700.yaml`, interpreted by [`GenericI2cDevice`]. The
//! hand-written `components/veml7700.rs` model was the byte-parity oracle until
//! V3 Phase 0 deleted it. Every transcript below was captured from that oracle
//! while the two were still asserted byte-identical, so the descriptor stays
//! byte-identical to it.
//!
//! ## Why divide, not multiply-by-reciprocal
//!
//! The oracle converted illuminance to a raw count by **dividing**:
//! `count = round(lux / resolution)`, where
//! `resolution = 0.0576 × (100 / IT) / gain`. The tempting way to express this
//! declaratively is a list of `scale_from` factors multiplied straight onto the
//! value (a counts-per-lux of `1 / resolution`). That is **not** byte-faithful:
//! on the "nice" firmware values (13.5, 27, 40.5 … lux) the WHITE channel's
//! ×1.15 pushes the true quotient onto an exact x.5 rounding tie, where
//! `round(lux / resolution)` and `round(lux × (1/resolution))` disagree by one
//! LSB (the reciprocal lands a hair below x.5 and rounds down). A dense uniform
//! random sweep never surfaces it — the ties are measure-zero — but real
//! firmware hits them constantly.
//!
//! So the declarative descriptor uses `resolution` mode (`divide_raw`) and
//! rebuilds the oracle's exact float op-tree. [`nice_value_tie_sweep`] is the
//! load-bearing case: it walks the very lux values where a reciprocal-multiply
//! regression would diverge, across every gain × integration-time combination,
//! on both ALS and WHITE, against the oracle's captured transcript.

use labwired_core::peripherals::components::GenericI2cDevice;
use labwired_core::peripherals::i2c::I2cDevice;
use labwired_core::sim_input::SimInputError;

/// The address the deleted oracle answered at by default.
const VEML7700_ADDR: u8 = 0x10;

// VEML7700 register pointers (datasheet).
const REG_ALS_CONF: u8 = 0x00;
const REG_ALS_WH: u8 = 0x01;
const REG_ALS_WL: u8 = 0x02;
const REG_PSM: u8 = 0x03;
const REG_ALS: u8 = 0x04;
const REG_WHITE: u8 = 0x05;
const REG_ALS_INT: u8 = 0x06;

/// The declarative device from the embedded descriptor (default address).
fn declarative() -> GenericI2cDevice {
    let yaml =
        labwired_config::embedded_device_yaml("veml7700").expect("veml7700 descriptor is embedded");
    GenericI2cDevice::from_yaml(yaml, 0).expect("veml7700.yaml is a valid descriptor")
}

/// FNV-1a 64 over a transcript: long goldens are pinned as a length + digest.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[track_caller]
fn assert_golden(transcript: &[u8], golden: (usize, u64), context: &str) {
    assert_eq!(
        (transcript.len(), fnv(transcript)),
        golden,
        "{context}: transcript diverged from the captured oracle golden"
    );
}

// ─── I²C script helpers (generic over &mut dyn I2cDevice) ───────────────────

/// Write a 16-bit little-endian word to `reg` (pointer, low byte, high byte),
/// framed by START … STOP exactly as a controller would.
fn write_reg(d: &mut dyn I2cDevice, reg: u8, word: u16) {
    d.start();
    d.write(reg);
    d.write((word & 0xFF) as u8);
    d.write((word >> 8) as u8);
    d.stop();
}

/// Point at `reg`, repeated-START into the read phase, and read `n` bytes.
fn read_reg_n(d: &mut dyn I2cDevice, reg: u8, n: usize) -> Vec<u8> {
    d.start();
    d.write(reg);
    d.start(); // repeated START into the read phase
    (0..n).map(|_| d.read()).collect()
}

/// Read a register's 2-byte word (the common case).
fn read_reg(d: &mut dyn I2cDevice, reg: u8) -> Vec<u8> {
    read_reg_n(d, reg, 2)
}

fn word(bytes: &[u8]) -> u16 {
    (bytes[0] as u16) | ((bytes[1] as u16) << 8)
}

/// Drive the `lux` input channel.
fn set_lux(d: &mut dyn I2cDevice, lux: f64) -> Result<(), SimInputError> {
    d.as_sim_input_mut()
        .expect("veml7700 exposes a SimInput")
        .set_input("lux", lux)
}

// The ALS_CONF bit layout: gain in [12:11], integration time in [6:9] (4 bits).
fn als_conf(gain_field: u16, it_field: u16) -> u16 {
    ((gain_field & 0x3) << 11) | ((it_field & 0xF) << 6)
}

/// Every integration-time field the oracle distinguished, plus a spread of the
/// reserved encodings (which must fall through to the 100 ms / ×1 default).
const IT_FIELDS: &[u16] = &[
    0x0, 0x1, 0x2, 0x3, 0x8, 0xC, // distinguished: 100/200/400/800/50/25 ms
    0x4, 0x5, 0x6, 0x7, 0x9, 0xA, 0xB, 0xD, 0xE, 0xF, // reserved → default
];
/// All four gain fields (the field is 2 bits, so every value is defined).
const GAIN_FIELDS: &[u16] = &[0x0, 0x1, 0x2, 0x3];

// ─── transcripts (one per scenario; goldens captured from the oracle) ──────

/// ALS + WHITE after powering on at gain ×1 / IT 100 ms at the default 450 lx.
fn powered_on_transcript(d: &mut dyn I2cDevice) -> Vec<u8> {
    write_reg(d, REG_ALS_CONF, 0x0000);
    let mut out = read_reg(d, REG_ALS);
    out.extend(read_reg(d, REG_WHITE));
    out
}

/// ALS for every gain × IT with ALS_SD clear, at the default scene.
fn sd_clear_matrix_transcript(make: &dyn Fn() -> Box<dyn I2cDevice>) -> Vec<u8> {
    let mut out = Vec::new();
    for it in IT_FIELDS {
        for gain in GAIN_FIELDS {
            let mut d = make();
            write_reg(d.as_mut(), REG_ALS_CONF, als_conf(*gain, *it));
            out.extend(read_reg(d.as_mut(), REG_ALS));
        }
    }
    out
}

fn power_on_transcript(d: &mut dyn I2cDevice) -> Vec<u8> {
    let mut out = Vec::new();
    for reg in [
        REG_ALS_CONF,
        REG_ALS_WH,
        REG_ALS_WL,
        REG_PSM,
        REG_ALS,
        REG_WHITE,
        REG_ALS_INT,
        0x7E, // an unmapped pointer
    ] {
        out.extend(read_reg(d, reg));
    }
    out
}

fn full_matrix_transcript(make: &dyn Fn() -> Box<dyn I2cDevice>) -> Vec<u8> {
    // A spread that spans the count range without being a random sweep: small
    // values, the default, and values large enough to clamp at high gain / long
    // integration time.
    let lux_points: &[f64] = &[
        0.0, 0.01, 0.0288, 0.0576, 1.0, 13.5, 27.0, 40.5, 100.0, 450.0, 1000.0, 12000.0, 60000.0,
        120000.0,
    ];
    let mut out = Vec::new();
    for &gain in GAIN_FIELDS {
        for &it in IT_FIELDS {
            let mut d = make();
            write_reg(d.as_mut(), REG_ALS_CONF, als_conf(gain, it));
            for &lux in lux_points {
                set_lux(d.as_mut(), lux).unwrap();
                out.extend(read_reg(d.as_mut(), REG_ALS));
                out.extend(read_reg(d.as_mut(), REG_WHITE));
            }
        }
    }
    out
}

fn nice_value_transcript(make: &dyn Fn() -> Box<dyn I2cDevice>) -> Vec<u8> {
    // 0.0 … 5000.0 in steps of 0.5 — the "nice" decimals firmware actually
    // reports, dense enough that the ×1.15 WHITE path repeatedly hits x.5 ties.
    let nice_luxes: Vec<f64> = (0..=10_000).map(|k| k as f64 * 0.5).collect();
    let mut out = Vec::new();
    for &gain in GAIN_FIELDS {
        for &it in &[0x0u16, 0x1, 0x2, 0x3, 0x8, 0xC] {
            let mut d = make();
            write_reg(d.as_mut(), REG_ALS_CONF, als_conf(gain, it));
            for &lux in &nice_luxes {
                set_lux(d.as_mut(), lux).unwrap();
                out.extend(read_reg(d.as_mut(), REG_ALS));
                out.extend(read_reg(d.as_mut(), REG_WHITE));
            }
        }
    }
    out
}

fn over_read_transcript(d: &mut dyn I2cDevice) -> Vec<u8> {
    // Power the ALS on so the over-read runs past a REAL measurement word, not
    // past the zeros a shut-down part reports.
    write_reg(d, REG_ALS_CONF, 0x0000);
    read_reg_n(d, REG_ALS, 3)
}

fn lux_333_transcript(d: &mut dyn I2cDevice) -> Vec<u8> {
    write_reg(d, REG_ALS_CONF, 0x0000);
    set_lux(d, 333.0).unwrap();
    read_reg(d, REG_ALS)
}

fn boxed_declarative() -> Box<dyn I2cDevice> {
    Box::new(declarative())
}

// ─── goldens captured from the deleted hand-written oracle ─────────────────

/// ALS + WHITE at 450 lx after clearing ALS_SD (gain ×1, IT 100 ms).
const POWERED_ON_GOLDEN: [u8; 4] = [0x85, 0x1E, 0x18, 0x23];
/// ALS with ALS_SD clear, for every IT × gain at 450 lx.
const SD_CLEAR_MATRIX_GOLDEN: (usize, u64) = (128, 0x3c48a19454a218b9);
/// Power-on read of every register plus the unmapped pointer 0x7E.
const POWER_ON_GOLDEN: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const FULL_MATRIX_GOLDEN: (usize, u64) = (3584, 0xb71ca177dc0f719d);
const NICE_VALUE_GOLDEN: (usize, u64) = (960096, 0x66252c03cb4d5f9d);
const OVER_READ_GOLDEN: [u8; 3] = [0x85, 0x1E, 0xFF];
/// ALS at 333 lx, powered on.
const LUX_333_GOLDEN: [u8; 2] = [0x95, 0x16];

// ─── the datasheet power-on state (ABSOLUTE) ────────────────────────────────

/// Vishay VEML7700 datasheet Rev. 1.8, p7: *"Command code 0 default value is
/// 01 = devices is shut down"*, with Table 1 defining bit 0 `ALS_SD` as
/// *"0 = ALS power on, 1 = ALS shut down"*. Reset is therefore `0x0001`. Both
/// the oracle and the descriptor once reset to `0x0000` and agreed on it, so
/// this is asserted against the document, not against a model.
#[test]
fn power_on_als_conf_is_0x0001_shut_down() {
    let w = word(&read_reg(&mut declarative(), REG_ALS_CONF));
    assert_eq!(
        w, 0x0001,
        "VEML7700 powers up SHUT DOWN — datasheet Rev. 1.8 p7 gives \
         command code 0 default = 01 (ALS_SD set), got {w:#06x}"
    );
}

/// A shut-down VEML7700 has run no conversion, so ALS and WHITE report
/// nothing — even though the scene is a bright 450 lx. Clearing `ALS_SD` (what
/// every real driver does) must bring the light back, and re-asserting it must
/// silence the part again.
#[test]
fn a_shut_down_part_reports_no_light() {
    let mut g = declarative();
    for reg in [REG_ALS, REG_WHITE] {
        assert_eq!(
            read_reg(&mut g, reg),
            vec![0, 0],
            "reg {reg:#04x} must read zero while ALS_SD is set"
        );
    }
    // Power the ALS on (ALS_SD = 0, gain ×1, IT 100 ms) — light appears.
    let on = powered_on_transcript(&mut g);
    assert_eq!(on, POWERED_ON_GOLDEN, "after clearing ALS_SD");
    assert_ne!(
        on[..2],
        [0, 0],
        "ALS must report light once ALS_SD is cleared"
    );
    assert_ne!(
        on[2..],
        [0, 0],
        "WHITE must report light once ALS_SD is cleared"
    );
    // Re-asserting ALS_SD silences it again (with the rest of ALS_CONF intact).
    write_reg(&mut g, REG_ALS_CONF, 0x0001);
    for reg in [REG_ALS, REG_WHITE] {
        assert_eq!(
            read_reg(&mut g, reg),
            vec![0, 0],
            "reg {reg:#04x} must go quiet again when ALS_SD is set"
        );
    }
}

/// The gate must key on `ALS_SD` ALONE, not on "ALS_CONF is nonzero".
#[test]
fn only_bit0_gates_the_light_not_the_rest_of_als_conf() {
    let clear = sd_clear_matrix_transcript(&boxed_declarative);
    assert_golden(&clear, SD_CLEAR_MATRIX_GOLDEN, "ALS_SD clear matrix");
    assert!(
        clear.chunks(2).all(|w| w != [0, 0]),
        "ALS_SD clear must report light for every gain × IT"
    );
    for it in IT_FIELDS {
        for gain in GAIN_FIELDS {
            let mut g = declarative();
            write_reg(&mut g, REG_ALS_CONF, als_conf(*gain, *it) | 0x0001);
            assert_eq!(
                read_reg(&mut g, REG_ALS),
                vec![0, 0],
                "gain={gain:#x} it={it:#x}: ALS_SD set must silence the part"
            );
        }
    }
}

/// The gate covers the measurement registers ONLY. The config/threshold
/// registers stay readable while the part is shut down.
#[test]
fn shutdown_does_not_gate_the_storage_registers() {
    let mut g = declarative();
    write_reg(&mut g, REG_ALS_WH, 0xBEEF);
    write_reg(&mut g, REG_ALS_WL, 0x1234);
    for (reg, want) in [(REG_ALS_WH, 0xBEEFu16), (REG_ALS_WL, 0x1234)] {
        assert_eq!(
            word(&read_reg(&mut g, reg)),
            want,
            "reg {reg:#04x} is storage — shutdown must not gate it"
        );
    }
    assert_eq!(word(&read_reg(&mut g, REG_ALS_CONF)), 0x0001);
}

// ─── power-on defaults ──────────────────────────────────────────────────────

#[test]
fn power_on_defaults_match_across_every_register() {
    let mut g = declarative();
    assert_eq!(g.address(), VEML7700_ADDR, "default address");
    assert_eq!(power_on_transcript(&mut g), POWER_ON_GOLDEN);
}

#[test]
fn als_int_reads_zero_and_unknown_register_reads_zero() {
    let mut g = declarative();
    assert_eq!(read_reg(&mut g, REG_ALS_INT), vec![0, 0]);
    assert_eq!(read_reg(&mut g, 0x7E), vec![0, 0], "unknown register");
}

// ─── rw storage registers round-trip ───────────────────────────────────────

#[test]
fn threshold_and_psm_registers_round_trip() {
    let mut g = declarative();
    for (reg, w) in [
        (REG_ALS_WH, 0xBEEFu16),
        (REG_ALS_WL, 0x1234),
        (REG_PSM, 0x0007),
        (REG_ALS_CONF, 0x1846),
    ] {
        write_reg(&mut g, reg, w);
        assert_eq!(
            word(&read_reg(&mut g, reg)),
            w,
            "reg 0x{reg:02x} stored its written word"
        );
    }
}

// ─── the full gain × IT resolution matrix ───────────────────────────────────

/// For every gain × integration-time combination, drive a spread of lux values
/// and assert ALS + WHITE match the oracle transcript, including the reserved
/// IT encodings.
#[test]
fn full_gain_it_matrix_matches_on_als_and_white() {
    assert_golden(
        &full_matrix_transcript(&boxed_declarative),
        FULL_MATRIX_GOLDEN,
        "gain × IT matrix",
    );
}

/// The case that exposes a reciprocal-multiply regression: the dense "nice"
/// lux grid where the WHITE channel's ×1.15 lands the quotient on an x.5
/// rounding tie, across every gain × IT, on ALS and WHITE.
#[test]
fn nice_value_tie_sweep() {
    assert_golden(
        &nice_value_transcript(&boxed_declarative),
        NICE_VALUE_GOLDEN,
        "nice-value tie sweep",
    );
}

// ─── set_input validation ───────────────────────────────────────────────────

#[test]
fn set_input_range_rejection() {
    let mut g = declarative();
    // Below range and above the 120 000 lx maximum are rejected.
    assert!(set_lux(&mut g, -1.0).is_err());
    assert!(set_lux(&mut g, 120_000.1).is_err());
    // The exact bounds are accepted.
    assert!(set_lux(&mut g, 0.0).is_ok());
    assert!(set_lux(&mut g, 120_000.0).is_ok());
}

#[test]
fn unknown_input_channel_is_rejected() {
    let mut g = declarative();
    assert!(g
        .as_sim_input_mut()
        .unwrap()
        .set_input("brightness", 10.0)
        .is_err());
}

// ─── transaction-framing edge cases ─────────────────────────────────────────

#[test]
fn over_read_past_the_word_yields_ff() {
    let bytes = over_read_transcript(&mut declarative());
    assert_eq!(bytes, OVER_READ_GOLDEN);
    assert_eq!(bytes[2], 0xFF, "3rd byte is a not-present marker");
}

#[test]
fn incomplete_config_write_does_not_store() {
    let mut g = declarative();
    write_reg(&mut g, REG_ALS_CONF, 0x0846);
    // A partial write: pointer + a single data byte, no high byte.
    g.start();
    g.write(REG_ALS_CONF);
    g.write(0xFF);
    g.stop();
    assert_eq!(
        word(&read_reg(&mut g, REG_ALS_CONF)),
        0x0846,
        "partial write left the prior value intact"
    );
}

#[test]
fn repeated_reads_are_stable() {
    // Reading the same register many times without re-driving lux returns the
    // same bytes (no self-running scene). Powered on first, so this compares a
    // real reading rather than a shut-down part's zeros.
    let mut g = declarative();
    let first = lux_333_transcript(&mut g);
    assert_eq!(first, LUX_333_GOLDEN);
    assert_ne!(first, vec![0, 0], "powered on, so this is a real reading");
    for _ in 0..16 {
        assert_eq!(read_reg(&mut g, REG_ALS), first, "stable");
    }
}
