//! Byte-level BME280 golden transcripts, including integer inverse selection,
//! oversampling skip codes, and the ignored soft-reset write.
//!
//! The hand-written `components/bme280.rs` model was the differential oracle
//! for this descriptor until V3 Phase 0 deleted it. Every golden below was
//! captured from that oracle (while the oracle and the descriptor were still
//! asserted byte-identical) and is now the reference: `configs/devices/bme280.yaml`
//! is the only BME280 model, and these transcripts keep it byte-identical to
//! what the oracle put on the bus.
use labwired_core::peripherals::components::declarative_i2c::GenericI2cDevice;
use labwired_core::peripherals::components::i2c_factory::build_i2c_device;
use labwired_core::peripherals::i2c::I2cDevice;
use labwired_core::sim_input::SimInput;

fn yaml() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/devices/bme280.yaml"
    ))
    .expect("BME280 must have an actual YAML model")
}

fn model(address: u8) -> GenericI2cDevice {
    GenericI2cDevice::from_yaml(&yaml(), address).unwrap()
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

fn read(device: &mut dyn I2cDevice, register: u8, count: usize) -> Vec<u8> {
    device.stop();
    device.write(register);
    device.start();
    let bytes = (0..count).map(|_| device.read()).collect();
    device.stop();
    bytes
}

fn write(device: &mut dyn I2cDevice, register: u8, bytes: &[u8]) {
    device.stop();
    device.write(register);
    for byte in bytes {
        device.write(*byte);
    }
    device.stop();
}

fn set(device: &mut dyn I2cDevice, key: &str, value: f64) -> bool {
    device
        .as_sim_input_mut()
        .expect("BME280 exposes a SimInput")
        .set_input(key, value)
        .is_ok()
}

fn enable_measurements(device: &mut dyn I2cDevice) {
    write(device, 0xf2, &[0x01]);
    write(device, 0xf4, &[0x27]);
}

fn measurements(device: &mut dyn I2cDevice, out: &mut Vec<u8>) {
    let bytes = read(device, 0xf7, 8);
    assert_eq!(bytes[2] & 15, 0);
    assert_eq!(bytes[5] & 15, 0);
    out.extend(bytes);
}

// ─── transcripts (one per scenario; goldens captured from the oracle) ──────

fn register_file(device: &mut dyn I2cDevice) -> Vec<u8> {
    read(device, 0, 256)
}

fn controls_transcript(device: &mut dyn I2cDevice) -> Vec<u8> {
    let mut out = Vec::new();
    for (register, bytes) in [
        (0xf2, vec![7, 255, 0x27, 0xa5]),
        (0xe0, vec![0xb6]), // The reference deliberately ignores soft reset.
        (0x88, vec![0; 26]),
        (0xd0, vec![0xff]),
        (0xe1, vec![0xff; 7]),
        (0xf7, vec![0xff; 8]),
        (0xff, vec![0x11, 0x22]),
    ] {
        write(device, register, &bytes);
        out.extend(read(device, 0, 256));
    }
    out.extend(read(device, 0xfd, 9));
    out
}

fn stimulus_samples() -> Vec<[f64; 3]> {
    let mut samples = vec![
        [-40.0, 0.0, 300.0],
        [85.0, 100.0, 1100.0],
        [25.0, 50.0, 1013.25],
        [-20.25, 12.5, 450.0],
        [63.75, 88.125, 1080.0],
    ];
    let mut rng = 0x18b2_05adu32;
    for _ in 0..256 {
        let mut unit = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(rng) / f64::from(u32::MAX)
        };
        samples.push([
            -40.0 + unit() * 125.0,
            unit() * 100.0,
            300.0 + unit() * 800.0,
        ]);
    }
    samples
}

fn stimulus_transcript(device: &mut dyn I2cDevice) -> Vec<u8> {
    let mut out = Vec::new();
    measurements(device, &mut out);
    for sample in stimulus_samples() {
        for (key, value) in ["temperature", "humidity", "pressure"]
            .into_iter()
            .zip(sample)
        {
            assert!(set(device, key, value), "{key}={value}");
            // Read after EACH update, not only after all three: a temperature
            // update must also re-invert humidity and pressure using t_fine.
            measurements(device, &mut out);
        }
    }
    out
}

fn quantization_transcript(device: &mut dyn I2cDevice) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, targets, scale) in [
        (
            "temperature",
            vec![-3999.5, -0.5, 0.5, 2499.5, 8499.5],
            100.0,
        ),
        ("humidity", vec![0.5, 1023.5, 51199.5, 102399.5], 1024.0),
        ("pressure", vec![7680000.5, 25939199.5, 28159999.5], 25600.0),
    ] {
        for target in targets {
            for delta in [-1e-10, 0.0, 1e-10] {
                let value = target / scale + delta;
                assert!(set(device, key, value), "quantization {key}={value}");
                measurements(device, &mut out);
            }
        }
    }
    for (key, value) in [
        ("temperature", -40.01),
        ("temperature", 85.01),
        ("humidity", -0.01),
        ("humidity", 100.01),
        ("pressure", 299.99),
        ("pressure", 1100.01),
        ("humidity", f64::INFINITY),
        ("missing", 0.0),
    ] {
        assert!(!set(device, key, value), "{key}={value} must be rejected");
        measurements(device, &mut out);
    }
    out
}

// ─── goldens captured from the deleted hand-written oracle ─────────────────

/// `read(0, 256)` of a fresh device (identical at 0x76 and 0x77).
const REGISTER_FILE_GOLDEN: (usize, u64) = (256, 0xca1f01f3effc2c4a);
const CONTROLS_GOLDEN: (usize, u64) = (1801, 0xc614b01f6f621381);
const STIMULUS_GOLDEN: (usize, u64) = (6272, 0x697ef87d1a4ccd25);
const QUANTIZATION_GOLDEN: (usize, u64) = (352, 0xe248e14f0649f8a5);
/// `read(0xf7, 8)` after `enable_measurements` at the default stimulus.
const ENABLED_MEASUREMENT_GOLDEN: [u8; 8] = [0x4b, 0x9d, 0xc0, 0x82, 0xdc, 0x00, 0x71, 0x43];

#[test]
fn factory_uses_descriptor_at_both_addresses_and_preserves_metadata() {
    for address in [0x76u8, 0x77] {
        let config = [("i2c_address".to_string(), serde_yaml::Value::from(address))].into();
        let device = build_i2c_device("bme280", &config).unwrap();
        assert!(device.as_any().unwrap().is::<GenericI2cDevice>());
        assert_eq!(device.address(), address);
        let mut new = model(address);
        assert_golden(
            &register_file(&mut new),
            REGISTER_FILE_GOLDEN,
            "register file",
        );
        let inputs: Vec<_> = new
            .input_channels()
            .iter()
            .map(|c| {
                (
                    c.key.to_string(),
                    c.label.to_string(),
                    c.unit.to_string(),
                    c.min,
                    c.max,
                )
            })
            .collect();
        let expected = [
            ("temperature", "Temperature", "°C", -40.0, 85.0),
            ("humidity", "Humidity", "%RH", 0.0, 100.0),
            ("pressure", "Pressure", "hPa", 300.0, 1100.0),
        ]
        .map(|(k, l, u, lo, hi)| (k.to_string(), l.to_string(), u.to_string(), lo, hi));
        assert_eq!(inputs, expected);
    }
}

#[test]
fn controls_read_only_registers_unknown_bytes_and_pointer_wrap_match() {
    let mut new = model(0x76);
    assert_golden(&controls_transcript(&mut new), CONTROLS_GOLDEN, "controls");
    assert_eq!(read(&mut new, 0xf2, 4), vec![7, 0, 0x27, 0xa5]);
    // STOP releases pointer-write framing but retains the next read address.
    new.stop();
    new.write(0xd0);
    new.stop();
    new.start();
    assert_eq!(new.read(), 0x60);
    assert_eq!(new.read(), 0);
}

#[test]
fn stimulus_updates_rederive_all_raw_channels_exactly() {
    let mut new = model(0x76);
    assert_golden(&stimulus_transcript(&mut new), STIMULUS_GOLDEN, "stimulus");
}

#[test]
fn target_quantization_ties_and_rejected_inputs_match() {
    let mut new = model(0x76);
    assert_golden(
        &quantization_transcript(&mut new),
        QUANTIZATION_GOLDEN,
        "quantization",
    );
}

#[test]
fn nan_is_rejected_explicitly_instead_of_silently_becoming_an_adc_endpoint() {
    let mut new = model(0x76);
    let before = read(&mut new, 0xf7, 8);
    assert!(new.set_input("temperature", f64::NAN).is_err());
    assert_eq!(read(&mut new, 0xf7, 8), before);
}

#[test]
fn each_inverse_is_live_not_a_constant_register_or_rust_thunk() {
    let mut reference = model(0x76);
    enable_measurements(&mut reference);
    let expected = read(&mut reference, 0xf7, 8);
    assert_eq!(expected, ENABLED_MEASUREMENT_GOLDEN);
    for (from, to) in [
        ("temperature * 100", "temperature * 90"),
        ("pressure * 100 * 256", "pressure * 100 * 250"),
        ("humidity * 1024", "humidity * 1000"),
    ] {
        let source = yaml();
        assert!(source.contains(from));
        let mut changed = GenericI2cDevice::from_yaml(&source.replace(from, to), 0x76).unwrap();
        enable_measurements(&mut changed);
        assert_ne!(read(&mut changed, 0xf7, 8), expected, "sabotage {from}");
    }
}
