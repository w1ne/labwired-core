// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! SPS30: the declarative descriptor against the hand-written model it
//! replaces.
//!
//! The deleted `components/sps30.rs` is reproduced below as [`legacy`] — the
//! wire behaviour only — and both models are driven through the SAME I²C
//! script. Transcripts that must be identical are asserted equal byte for
//! byte; those that must differ are asserted as differences, by name.
//!
//! Held identical:
//!   * the 60-byte float measurement frame — ten IEEE-754 words, each split
//!     into two CRC-framed 16-bit halves — over the whole stimulus range, in
//!     both float (`0x0300`) and uint16 (`0x0500`) mode;
//!   * the power-on stimulus (the four bins coupled to `pm2_5` at 0.78 /
//!     1.10 / 1.18×), including for a placement that sets `pm2_5:` itself;
//!   * the mode decode: any `0x05xx` word selects the uint16 frame, and the
//!     bare two-byte `start_measurement` restarts in float encoding;
//!   * `read_data_ready` gated on measurement mode running;
//!   * every identity command: product type, version, status register,
//!     auto-cleaning interval, 16-word serial number;
//!   * 0xFF past the end of the frame, and the documented-but-unimplemented
//!     opcodes (wake, sleep, fan cleaning, reset, clear status) still
//!     answering nothing, i.e. 0xFF.
//!
//! Deliberately DIFFERENT:
//!   * an explicit `set_input("pm10", 1180.0)` is rejected at the input
//!     boundary (the descriptor's declared 0..=1000 µg/m³ mass range); the old
//!     model framed whatever it was handed. The *derived* bins are a different
//!     story: `seed_from` ratios are not clamped, so `pm2_5: 1000` still frames
//!     `pm10 = 1180`, exactly as the old model did — the sweep covers it. See
//!     `an_explicit_placement_above_the_mass_range_is_rejected`.
//!
//! Scripts are driven through Phase A's shared harness
//! (`tests/common/transcript.rs`), the same one the byte-parity ratchet uses.

use crate::common;
use common::transcript::{read_stream, run_i2c, script, send_cmd16, Step};
use labwired_core::peripherals::components::declarative_i2c::GenericI2cDevice;
use labwired_core::peripherals::i2c::I2cDevice;
use labwired_core::sim_input::SimInput;

const ADDR: u8 = 0x69;

/// Sensirion's default SPS30 address.
const DEFAULT_ADDRESS: u8 = 0x69;

const CMD_START_MEASUREMENT: u16 = 0x0010;
const CMD_STOP_MEASUREMENT: u16 = 0x0104;
const CMD_READ_DATA_READY: u16 = 0x0202;
const CMD_READ_MEASURED_VALUES: u16 = 0x0300;
const CMD_GET_SERIAL: u16 = 0xD033;
const CMD_READ_PRODUCT_TYPE: u16 = 0xD002;
const CMD_READ_VERSION: u16 = 0xD100;
const CMD_READ_STATUS_REGISTER: u16 = 0xD206;
const CMD_READ_AUTO_CLEAN_INTERVAL: u16 = 0x8004;

// ─── the model this descriptor replaces ────────────────────────────────────

/// `crates/core/src/peripherals/components/sps30.rs` at `origin/main`, wire
/// behaviour only: no `SimInput`, no kit, no tests. The stimulus is set on the
/// struct fields instead of through the script so this copy stays independent
/// of the trait the production model implements.
mod legacy {
    use labwired_core::peripherals::i2c::I2cDevice;

    const PM1_0_RATIO: f64 = 0.78;
    const PM4_0_RATIO: f64 = 1.10;
    const PM10_RATIO: f64 = 1.18;

    #[derive(Clone, Copy)]
    enum Mode {
        Float,
        Uint16,
    }

    pub struct Sps30 {
        address: u8,
        pub pm1_0: f64,
        pub pm2_5: f64,
        pub pm4_0: f64,
        pub pm10: f64,
        mode: Mode,
        running: bool,
        write_buf: Vec<u8>,
        read_buf: Vec<u8>,
        read_idx: usize,
    }

    impl Sps30 {
        pub fn new(address: u8, pm2_5: f64) -> Self {
            let address = if address == 0 {
                super::DEFAULT_ADDRESS
            } else {
                address
            };
            Self {
                address,
                pm1_0: pm2_5 * PM1_0_RATIO,
                pm2_5,
                pm4_0: pm2_5 * PM4_0_RATIO,
                pm10: pm2_5 * PM10_RATIO,
                mode: Mode::Float,
                running: false,
                write_buf: Vec::with_capacity(8),
                read_buf: Vec::new(),
                read_idx: 0,
            }
        }

        fn push_float(buf: &mut Vec<u8>, value: f32) {
            let b = value.to_be_bytes();
            for word in [[b[0], b[1]], [b[2], b[3]]] {
                buf.push(word[0]);
                buf.push(word[1]);
                buf.push(crc8(&word));
            }
        }

        fn measured_values(&mut self) -> Vec<u8> {
            let pm1_0 = self.pm1_0.max(0.0);
            let pm2_5 = self.pm2_5.max(0.0);
            let pm4_0 = self.pm4_0.max(0.0);
            let pm10 = self.pm10.max(0.0);
            let n0_5 = pm2_5 * 3.5;
            let n1_0 = pm2_5 * 4.0;
            let n2_5 = pm2_5 * 4.1;
            let n4_0 = pm2_5 * 4.15;
            let n10 = pm2_5 * 4.2;
            let typ_size = 0.55_f64;

            let values = [
                pm1_0, pm2_5, pm4_0, pm10, n0_5, n1_0, n2_5, n4_0, n10, typ_size,
            ];

            match self.mode {
                Mode::Float => {
                    let mut buf = Vec::with_capacity(60);
                    for v in values {
                        Self::push_float(&mut buf, v as f32);
                    }
                    buf
                }
                Mode::Uint16 => {
                    let words: Vec<u16> = values
                        .iter()
                        .enumerate()
                        .map(|(i, &v)| {
                            if i == 9 {
                                (v * 1000.0).round().clamp(0.0, 65535.0) as u16
                            } else {
                                v.round().clamp(0.0, 65535.0) as u16
                            }
                        })
                        .collect();
                    let mut buf = Vec::with_capacity(30);
                    for w in words {
                        let [hi, lo] = w.to_be_bytes();
                        buf.push(hi);
                        buf.push(lo);
                        buf.push(crc8(&[hi, lo]));
                    }
                    buf
                }
            }
        }

        fn dispatch(&mut self, cmd: u16) {
            self.read_buf.clear();
            self.read_idx = 0;
            match cmd {
                0x0010 => {
                    self.running = true;
                    self.mode = Mode::Float;
                }
                0x0104 => self.running = false,
                0x0202 => {
                    let flag = if self.running { 0x0001 } else { 0x0000 };
                    self.read_buf = encode_words(&[flag]);
                }
                0x0300 => self.read_buf = self.measured_values(),
                0xD033 => {
                    let mut words = vec![0x4C45, 0x4F30, 0x3100];
                    words.resize(16, 0x0000);
                    self.read_buf = encode_words(&words);
                }
                0xD002 => self.read_buf = encode_words(&[0x3030, 0x3038, 0x3030, 0x3030]),
                0xD100 => self.read_buf = encode_words(&[0x0202]),
                0xD206 => self.read_buf = encode_words(&[0x0000, 0x0000]),
                0x8004 => self.read_buf = encode_words(&[0x0009, 0x3A80]),
                _ => {}
            }
        }
    }

    fn encode_words(words: &[u16]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(words.len() * 3);
        for w in words {
            let [hi, lo] = w.to_be_bytes();
            buf.push(hi);
            buf.push(lo);
            buf.push(crc8(&[hi, lo]));
        }
        buf
    }

    /// Sensirion CRC-8 (poly 0x31, init 0xFF), local to this copy.
    fn crc8(data: &[u8]) -> u8 {
        let mut crc: u8 = 0xFF;
        for &b in data {
            crc ^= b;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 {
                    (crc << 1) ^ 0x31
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    impl I2cDevice for Sps30 {
        fn address(&self) -> u8 {
            self.address
        }

        fn start(&mut self) {
            self.write_buf.clear();
            self.read_idx = 0;
        }

        fn stop(&mut self) {
            self.write_buf.clear();
        }

        fn write(&mut self, data: u8) {
            self.write_buf.push(data);
            match self.write_buf.len() {
                2 => {
                    let cmd = ((self.write_buf[0] as u16) << 8) | (self.write_buf[1] as u16);
                    self.dispatch(cmd);
                }
                4 => {
                    let cmd = ((self.write_buf[0] as u16) << 8) | (self.write_buf[1] as u16);
                    if cmd == 0x0010 {
                        self.mode = if self.write_buf[2] == 0x05 {
                            Mode::Uint16
                        } else {
                            Mode::Float
                        };
                    }
                }
                _ => {}
            }
        }

        fn read(&mut self) -> u8 {
            let byte = self.read_buf.get(self.read_idx).copied().unwrap_or(0xFF);
            self.read_idx += 1;
            byte
        }
    }
}

// ─── the descriptor ────────────────────────────────────────────────────────

/// Build the YAML model the way a placement does: one `pm2_5` value, with
/// `pm1_0` / `pm4_0` / `pm10` following it through the descriptor's `seed_from:`
/// coupling — the same rule `Sps30::new` applies. Driving the followers through
/// `set_input` instead would test the descriptor's range validation rather than
/// its seeding, and would refuse the out-of-range derivatives the legacy model
/// happily framed.
fn declarative(pm2_5: f64) -> GenericI2cDevice {
    let yaml = labwired_config::embedded_device_yaml("sps30")
        .expect("sps30 descriptor is not embedded — check embedded_device_yaml");
    let mut dev = GenericI2cDevice::from_yaml(yaml, ADDR).expect("sps30.yaml does not build");
    dev.seed_from_config(move |key| match key {
        "pm2_5" => Some(pm2_5),
        _ => None,
    });
    dev
}

/// The seeding rule `Sps30::new` applies to a single `pm2_5` config value.
fn seeded(pm2_5: f64) -> [(&'static str, f64); 4] {
    [
        ("pm1_0", pm2_5 * 0.78),
        ("pm2_5", pm2_5),
        ("pm4_0", pm2_5 * 1.10),
        ("pm10", pm2_5 * 1.18),
    ]
}

/// The descriptor as a placement builds it: nothing seeded by hand, so the
/// `inputs:` defaults and any `seed_from:` coupling are what the chip boots
/// with. Used by the coupling tests, which drive `seed_from_config` the way a
/// real placement does.
fn raw_declarative() -> GenericI2cDevice {
    let yaml = labwired_config::embedded_device_yaml("sps30")
        .expect("sps30 descriptor is not embedded — check embedded_device_yaml");
    GenericI2cDevice::from_yaml(yaml, ADDR).expect("sps30.yaml does not build")
}

fn both(pm2_5: f64, steps: &[Step<'_>]) -> (Vec<u8>, Vec<u8>) {
    let mut old = legacy::Sps30::new(DEFAULT_ADDRESS, pm2_5);
    let mut new = declarative(pm2_5);
    (
        run_i2c(&mut old, steps).bytes,
        run_i2c(&mut new, steps).bytes,
    )
}

fn assert_parity(name: &str, pm2_5: f64, steps: &[Step<'_>]) -> Vec<u8> {
    let (old, new) = both(pm2_5, steps);
    assert!(!old.is_empty(), "{name}: the script read no bytes at all");
    assert_eq!(old, new, "{name}: the YAML model changed the transcript");
    new
}

/// Sensirion CRC-8 (poly 0x31, init 0xFF), recomputed here so the assertion
/// does not borrow the implementation it is checking.
fn crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0xFF;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x31
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// `start_measurement` plus its mode parameter word — the datasheet's
/// `0x0300` (float) / `0x0500` (uint16).
fn start_measurement(mode: u16) -> Vec<Step<'static>> {
    vec![
        Step::Start,
        Step::Write((CMD_START_MEASUREMENT >> 8) as u8),
        Step::Write((CMD_START_MEASUREMENT & 0xFF) as u8),
        Step::Write((mode >> 8) as u8),
        Step::Write((mode & 0xFF) as u8),
        Step::Stop,
    ]
}

fn float_frame_script() -> Vec<Step<'static>> {
    script([
        start_measurement(0x0300),
        send_cmd16(CMD_READ_MEASURED_VALUES),
        read_stream(60),
    ])
}

fn uint16_frame_script() -> Vec<Step<'static>> {
    script([
        start_measurement(0x0500),
        send_cmd16(CMD_READ_MEASURED_VALUES),
        read_stream(30),
    ])
}

/// µg/m³, the datasheet's full PM2.5 range. The derived bins are NOT clamped
/// to their own `max:` — `seed_from` ratios distribute a base measurement — so
/// the sweep runs all the way to 1000 and lets `pm4_0` (1100) and `pm10` (1180)
/// go past the 0..=1000 mass range the way the legacy model's did. That
/// out-of-range derivative is the exact case the old model framed, so covering
/// 1000 is what keeps the "byte identical over the stimulus range" claim honest.
const SWEEP: [f64; 8] = [0.0, 1.0, 6.0, 12.5, 100.0, 250.75, 800.0, 1000.0];

/// Decode the `value`-th (0-based) IEEE-754 value out of a float-mode frame.
fn frame_float(frame: &[u8], value: usize) -> f32 {
    let base = value * 6;
    let hi = u16::from_be_bytes([frame[base], frame[base + 1]]);
    let lo = u16::from_be_bytes([frame[base + 3], frame[base + 4]]);
    f32::from_bits((u32::from(hi) << 16) | u32::from(lo))
}

// ─── held identical ────────────────────────────────────────────────────────

#[test]
fn the_default_address_is_the_same_sensor() {
    assert_eq!(legacy::Sps30::new(0, 6.0).address(), DEFAULT_ADDRESS);
    assert_eq!(declarative(6.0).address(), DEFAULT_ADDRESS);
    assert_eq!(ADDR, DEFAULT_ADDRESS);
}

#[test]
fn the_float_frame_is_byte_identical_over_the_stimulus_range() {
    for pm2_5 in SWEEP {
        let name = format!("float frame, pm2_5 = {pm2_5}");
        let frame = assert_parity(&name, pm2_5, &float_frame_script());

        assert_eq!(
            frame.len(),
            60,
            "{name}: float mode answers ten 6-byte values"
        );
        for (i, word) in frame.chunks(3).enumerate() {
            assert_eq!(
                word[2],
                crc8(&word[..2]),
                "{name}: word {i} CRC over {:02X?}",
                &word[..2]
            );
        }
        // Positive control: the frame really carries the stimulus, so an
        // accidental "both answer 0xFF" would not pass as parity.
        let expected = seeded(pm2_5)[1].1 as f32;
        assert_eq!(
            frame_float(&frame, 1),
            expected,
            "{name}: value 1 is the PM2.5 mass concentration"
        );
        assert_eq!(
            frame_float(&frame, 0),
            seeded(pm2_5)[0].1 as f32,
            "{name}: value 0 is PM1.0"
        );
        assert_eq!(
            frame_float(&frame, 9),
            0.55_f32,
            "{name}: value 9 is the typical particle size in µm"
        );
    }
}

#[test]
fn the_uint16_frame_is_byte_identical_over_the_stimulus_range() {
    for pm2_5 in SWEEP {
        let name = format!("uint16 frame, pm2_5 = {pm2_5}");
        let frame = assert_parity(&name, pm2_5, &uint16_frame_script());

        assert_eq!(
            frame.len(),
            30,
            "{name}: uint16 mode answers ten 3-byte words"
        );
        for (i, word) in frame.chunks(3).enumerate() {
            assert_eq!(
                word[2],
                crc8(&word[..2]),
                "{name}: word {i} CRC over {:02X?}",
                &word[..2]
            );
        }
        let word = |i: usize| u16::from_be_bytes([frame[i * 3], frame[i * 3 + 1]]);
        assert_eq!(
            word(1),
            seeded(pm2_5)[1].1.round() as u16,
            "{name}: PM2.5 as an integer"
        );
        assert_eq!(word(9), 550, "{name}: typical size in nm");
    }
}

#[test]
fn data_ready_is_gated_on_measurement_mode() {
    // Not running: the datasheet's "no new data" word.
    let idle = assert_parity(
        "data ready before start",
        6.0,
        &script([send_cmd16(CMD_READ_DATA_READY), read_stream(3)]),
    );
    assert_eq!(idle, vec![0x00, 0x00, crc8(&[0x00, 0x00])]);

    // Running (float mode): low byte 0x01.
    let ready = assert_parity(
        "data ready while running",
        6.0,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_DATA_READY),
            read_stream(3),
        ]),
    );
    assert_eq!(ready, vec![0x00, 0x01, crc8(&[0x00, 0x01])]);

    // After stop_measurement it is not running again.
    let stopped = assert_parity(
        "data ready after stop",
        6.0,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_STOP_MEASUREMENT),
            send_cmd16(CMD_READ_DATA_READY),
            read_stream(3),
        ]),
    );
    assert_eq!(stopped, vec![0x00, 0x00, crc8(&[0x00, 0x00])]);
}

#[test]
fn the_identity_commands_are_byte_identical() {
    let cases: [(u16, usize, &str); 5] = [
        (CMD_READ_PRODUCT_TYPE, 12, "product type"),
        (CMD_READ_VERSION, 3, "version"),
        (CMD_READ_STATUS_REGISTER, 6, "status register"),
        (CMD_READ_AUTO_CLEAN_INTERVAL, 6, "auto cleaning interval"),
        (CMD_GET_SERIAL, 48, "serial number"),
    ];
    for (code, n, label) in cases {
        let frame = assert_parity(label, 6.0, &script([send_cmd16(code), read_stream(n)]));
        assert_eq!(frame.len(), n, "{label}: datasheet reply length");
        for (i, word) in frame.chunks(3).enumerate() {
            assert_eq!(word[2], crc8(&word[..2]), "{label}: word {i} CRC");
        }
    }
}

#[test]
fn reading_past_the_end_of_the_frame_answers_ones() {
    let frame = assert_parity(
        "past the end",
        6.0,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            read_stream(65),
        ]),
    );
    assert_eq!(frame.len(), 65);
    assert_eq!(&frame[60..], &[0xFF; 5], "bytes past the frame are 0xFF");
}

#[test]
fn unimplemented_opcodes_answer_nothing() {
    // Datasheet commands the old model documented but did not simulate. They
    // must keep answering 0xFF, not turn into a measurement frame.
    for code in [0x1103, 0x1001, 0x5607, 0xD304, 0xD210, 0xABCD] {
        let name = format!("undeclared opcode {code:#06X}");
        let frame = assert_parity(&name, 6.0, &script([send_cmd16(code), read_stream(3)]));
        assert_eq!(frame, vec![0xFF; 3], "{name}: no reply");
    }
}

#[test]
fn stop_measurement_keeps_the_queued_frame() {
    // Both models queue the measurement frame at the command, so a read after
    // STOP still sees it — the transaction boundary, not the read, decides.
    let frame = assert_parity(
        "frame survives stop",
        6.0,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            send_cmd16(CMD_STOP_MEASUREMENT),
            read_stream(60),
        ]),
    );
    assert_eq!(frame.len(), 60);
}

// ─── the input boundary ────────────────────────────────────────────────────

#[test]
fn a_placement_that_sets_only_pm2_5_keeps_the_bin_coupling() {
    // The legacy model seeded pm1_0 / pm4_0 / pm10 from `pm2_5:` alone, so a
    // placement that only said `pm2_5: 12` reported 9.36 / 13.2 / 14.16. The
    // descriptor keeps that through generic `seed_from:` channels; a placement
    // that names a bin explicitly still wins over the coupling.
    let mut dev = raw_declarative();
    dev.seed_from_config(|key| (key == "pm2_5").then_some(12.0));
    let frame = run_i2c(
        &mut dev,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            read_stream(60),
        ]),
    )
    .bytes;
    for (i, (name, expected)) in [
        ("pm1_0", 9.36_f32),
        ("pm2_5", 12.0),
        ("pm4_0", 13.2),
        ("pm10", 14.16),
    ]
    .into_iter()
    .enumerate()
    {
        let got = frame_float(&frame, i);
        assert!(
            (got - expected).abs() < 1e-3,
            "{name}: {got} != {expected} — the pm2_5 coupling was lost"
        );
    }
    assert_eq!(
        frame_float(&frame, 3),
        14.16_f32,
        "pm10 stays the 1.18× bin of a pm2_5 setting"
    );
}

#[test]
fn a_placement_that_names_a_bin_overrides_the_coupling() {
    let mut dev = raw_declarative();
    dev.seed_from_config(|key| match key {
        "pm2_5" => Some(12.0),
        "pm10" => Some(3.0),
        _ => None,
    });
    let frame = run_i2c(
        &mut dev,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            read_stream(60),
        ]),
    )
    .bytes;
    assert!((frame_float(&frame, 1) - 12.0).abs() < 1e-3, "pm2_5 = 12");
    assert!(
        (frame_float(&frame, 3) - 3.0).abs() < 1e-3,
        "an explicit pm10: wins over 1.18 × pm2_5"
    );
}
#[test]
fn an_explicit_placement_above_the_mass_range_is_rejected() {
    // The descriptor declares the datasheet's 0..=1000 µg/m³ mass range on
    // every bin, and a placement may only set what the part can report. The old
    // model took any value it was handed. This is the ONE deliberate divergence,
    // and it is on the *explicit* route only: a `seed_from` ratio is not
    // clamped, so the derived `pm10 = 1180` of `pm2_5: 1000` still frames
    // identically — that is the last SWEEP case, not this test.
    let mut dev = declarative(6.0);
    let err = dev
        .set_input("pm10", 1180.0)
        .expect_err("a bin above 1000 µg/m³ is not a legal measurement");
    assert!(
        err.to_string().contains("out of range"),
        "the rejection names the range: {err}"
    );

    // The same value is reachable through the coupling, and there it PARITYs:
    // the legacy model seeds pm10 at 1.18 × pm2_5 and so does the descriptor.
    let mut old = legacy::Sps30::new(DEFAULT_ADDRESS, 1000.0);
    let old_frame = run_i2c(
        &mut old,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            read_stream(60),
        ]),
    )
    .bytes;
    assert_eq!(
        frame_float(&old_frame, 3),
        1180.0_f32,
        "the old model reported a distance-bin mass far above the specified range"
    );

    let mut new = raw_declarative();
    new.seed_from_config(|key| match key {
        "pm2_5" => Some(1000.0),
        _ => None,
    });
    let new_frame = run_i2c(
        &mut new,
        &script([
            start_measurement(0x0300),
            send_cmd16(CMD_READ_MEASURED_VALUES),
            read_stream(60),
        ]),
    )
    .bytes;
    assert_eq!(
        new_frame, old_frame,
        "a derived pm10 past the mass range must frame exactly as the legacy model did"
    );
}

#[test]
fn a_bare_start_restarts_in_float_on_both() {
    // The two-byte form carries no mode word; the SPS30 datasheet defines it
    // as "start measurement, float". Both models therefore come back to float
    // after a uint16 measurement was running.
    let steps = script([
        start_measurement(0x0500),
        send_cmd16(CMD_START_MEASUREMENT),
        send_cmd16(CMD_READ_MEASURED_VALUES),
        read_stream(30),
    ]);
    let (old, new) = both(6.0, &steps);
    assert_eq!(old, new, "a bare start means float mode for both models");

    let uint16 = both(6.0, &uint16_frame_script()).1;
    assert_ne!(new, uint16, "the descriptor left uint16 mode");
    let float = both(6.0, &float_frame_script()).1;
    assert_eq!(
        old,
        float[..30].to_vec(),
        "the old model fell back to float"
    );
    assert_eq!(
        new,
        float[..30].to_vec(),
        "the descriptor fell back to float"
    );
}

#[test]
fn a_truncated_parameter_word_still_starts_in_float() {
    // A driver that writes the opcode and only ONE byte of the mode word (a
    // bus error, or a tool slicing the message wrong) never completes the
    // parameter. The old model switched to float on the opcode alone, so the
    // descriptor must fall back to the declared `absent` value instead of
    // staying in whatever mode the previous measurement used.
    let steps = script([
        start_measurement(0x0500),
        vec![
            Step::Start,
            Step::Write((CMD_START_MEASUREMENT >> 8) as u8),
            Step::Write((CMD_START_MEASUREMENT & 0xFF) as u8),
            Step::Write(0x05),
            Step::Stop,
        ],
        send_cmd16(CMD_READ_MEASURED_VALUES),
        read_stream(60),
    ]);
    let (old, new) = both(6.0, &steps);
    assert_eq!(
        old, new,
        "a truncated mode word means float for both models"
    );
    assert_ne!(
        new,
        both(6.0, &uint16_frame_script()).1,
        "the descriptor never left uint16 mode"
    );
}

#[test]
fn any_0x05xx_word_selects_the_uint16_frame() {
    // The old model decoded the high byte alone, so a driver writing
    // `0x0501` (measurement mode unchanged, "uint16 encoding") got the uint16
    // frame. The descriptor keeps that decode with `mask: 0xFF00` — the wire
    // behaviour real firmware sees, not a tightened interpretation of it.
    let steps = script([
        start_measurement(0x0501),
        send_cmd16(CMD_READ_MEASURED_VALUES),
        read_stream(30),
    ]);
    let (old, new) = both(6.0, &steps);
    assert_eq!(old, new, "0x0501 selects uint16 in both models");
    let uint16 = both(6.0, &uint16_frame_script()).1;
    assert_eq!(new, uint16, "the descriptor answered the uint16 frame");
    let float = both(6.0, &float_frame_script()).1;
    assert_ne!(new, float[..30].to_vec(), "not the float frame");
}
