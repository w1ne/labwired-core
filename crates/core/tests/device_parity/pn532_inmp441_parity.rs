// Behavior parity tests for the Batch 9 declarative drain of `pn532` and `inmp441`.
//
// Legacy `pn532.rs` and `inmp441.rs` passed bit-for-bit differential parity
// against `configs/devices/pn532.yaml` (`i2c_device` + `stream_responses`) and
// `configs/devices/inmp441.yaml` (`i2s_device`) before deletion. These tests
// lock in the exact bus frames, samples, counters, artifacts, and validation
// contracts of both generic primitives.

use labwired_config::{embedded_device_yaml, DeviceDescriptor, I2sChannelSide};
use labwired_core::inspect::InspectOpts;
use labwired_core::peripherals::components::declarative_i2c::{GenericI2cDevice, PN532_KIT};
use labwired_core::peripherals::components::declarative_i2s::{
    validate_descriptor as validate_i2s_descriptor, DeclarativeI2sDevice, INMP441_KIT,
};
use labwired_core::peripherals::device::I2sDevice;
use labwired_core::peripherals::i2c::I2cDevice;
use labwired_core::peripherals::kit::PeripheralKit;

fn make_inmp441(id: &str, channel: I2sChannelSide) -> DeclarativeI2sDevice {
    DeclarativeI2sDevice::from_yaml(
        id,
        embedded_device_yaml("inmp441").expect("inmp441 embedded yaml"),
    )
    .expect("valid inmp441 declarative i2s device")
    .with_channel(channel)
}

#[test]
fn pn532_declarative_get_firmware_version_protocol_parity() {
    assert_eq!(PN532_KIT.metadata().device_type, "pn532");

    let mut d = GenericI2cDevice::from_yaml(
        embedded_device_yaml("pn532").expect("pn532 embedded yaml"),
        0x24,
    )
    .expect("valid pn532 declarative i2c device");

    assert_eq!(d.address(), 0x24);

    // Idle reads before any command return 0x00.
    for _ in 0..4 {
        assert_eq!(d.read(), 0x00);
    }

    // Full PN532 GetFirmwareVersion frame -> STOP -> ACK read -> STOP -> response read -> idle.
    let frame = [0x00, 0x00, 0xFF, 0x02, 0xFE, 0xD4, 0x02, 0x2A, 0x00];
    d.start();
    for &b in &frame {
        d.write(b);
    }
    d.stop();

    // 6-byte ACK frame survives STOP/START.
    d.start();
    let ack: Vec<u8> = (0..6).map(|_| d.read()).collect();
    assert_eq!(ack, [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00]);
    d.stop();

    // 13-byte GetFirmwareVersion frame (IC=0x32, Ver=1.6, Rev=0x07) + trailing idle 0x00s.
    d.start();
    let reply: Vec<u8> = (0..17).map(|_| d.read()).collect();
    assert_eq!(
        &reply[..13],
        &[0x00, 0x00, 0xFF, 0x06, 0xFA, 0xD5, 0x03, 0x32, 0x01, 0x06, 0x07, 0xE8, 0x00]
    );
    assert_eq!(&reply[13..], &[0x00, 0x00, 0x00, 0x00]);
    d.stop();

    // Repeated START clears partial rx bytes (matches legacy Pn532::start).
    d.start();
    d.write(0xD4);
    d.start();
    d.write(0x02);
    d.stop();
    assert_eq!(d.read(), 0x00);

    // STOP is a no-op on partial rx bytes in stream mode (matches legacy Pn532).
    d.start();
    d.write(0xD4);
    d.stop();
    d.write(0x02);
    let after_stop: Vec<u8> = (0..6).map(|_| d.read()).collect();
    assert_eq!(after_stop, [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00]);
    for _ in 0..13 {
        let _ = d.read();
    }

    // Stream-mode devices emit no spurious empty i2c_registers artifact.
    assert!(d.artifacts("nfc", &InspectOpts::default()).is_empty());

    // Unknown command leaves reply idle.
    d.start();
    for &b in &[0x00, 0x00, 0xFF, 0x02, 0xFE, 0xD4, 0x99] {
        d.write(b);
    }
    d.stop();
    for _ in 0..8 {
        assert_eq!(d.read(), 0x00);
    }
}

#[test]
fn i2c_stream_responses_validation_rejects_mixed_shapes_and_empty_match() {
    let mixed = r#"
schema_version: "1.0"
type: bad_mixed
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x24
    registers:
      - addr: 0x00
        reset: 0x01
    stream_responses:
      - match_bytes: [0xD4, 0x02]
        reply: [0x01]
"#;
    assert!(GenericI2cDevice::from_yaml(mixed, 0x24).is_err());

    let empty_match = r#"
schema_version: "1.0"
type: bad_empty
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x24
    stream_responses:
      - match_bytes: []
        reply: [0x01]
"#;
    assert!(GenericI2cDevice::from_yaml(empty_match, 0x24).is_err());
}

#[test]
fn inmp441_declarative_channel_selection_alignment_and_artifacts() {
    assert_eq!(INMP441_KIT.metadata().device_type, "inmp441");

    // Left mic drives only left slot; right slot tri-states to 0.
    let mut left_mic = make_inmp441("mic", I2sChannelSide::Left);
    assert_ne!(left_mic.next_slot(false), 0);
    assert_eq!(left_mic.next_slot(true), 0);
    assert_eq!(left_mic.driven_slots(), 1);
    assert_eq!(left_mic.declined_slots(), 1);

    // Right mic is the mirror.
    let mut right_mic = make_inmp441("mic", I2sChannelSide::Right);
    assert_eq!(right_mic.next_slot(false), 0);
    assert_ne!(right_mic.next_slot(true), 0);

    // Wrong-channel reads are silence with rising declined_slots counter.
    let mut wrong = make_inmp441("mic", I2sChannelSide::Left);
    for _ in 0..32 {
        assert_eq!(wrong.next_slot(true), 0);
    }
    assert_eq!(wrong.driven_slots(), 0);
    assert_eq!(wrong.declined_slots(), 32);

    // 24-bit MSB-aligned in 32-bit slots: low byte is always 0.
    let mut aligned = make_inmp441("mic", I2sChannelSide::Left);
    for _ in 0..128 {
        assert_eq!(aligned.next_slot(false) & 0xFF, 0);
    }

    // Zero level still clocks driven slots with value 0.
    let mut quiet = make_inmp441("mic", I2sChannelSide::Left);
    quiet.set_level_pct(0.0);
    for _ in 0..8 {
        assert_eq!(quiet.next_slot(false), 0);
    }
    assert_eq!(quiet.driven_slots(), 8);
    assert_eq!(quiet.declined_slots(), 0);

    // Integer-exact reproducible tone across two runs and full inspect artifact contract.
    let take = || {
        let mut m = make_inmp441("mic", I2sChannelSide::Left);
        (0..128).map(|_| m.next_slot(false)).collect::<Vec<_>>()
    };
    assert_eq!(take(), take());

    let opts = InspectOpts::default();
    let arts = left_mic.artifacts("mic", &opts);
    assert_eq!(arts.len(), 1);
    assert_eq!(arts[0].kind, "i2s_microphone");
    assert_eq!(arts[0].id, "mic");
    assert_eq!(arts[0].meta["channel"], "left");
    assert_eq!(arts[0].meta["bits"], 24);
    assert_eq!(arts[0].meta["encoding"], "twos_complement_msb_aligned");
    assert_eq!(arts[0].meta["driven_slots"], 1);
    assert_eq!(arts[0].meta["declined_slots"], 1);
    assert_eq!(
        arts[0].meta["signal"],
        "synthesised triangle test tone, not real audio"
    );
}

#[test]
fn i2s_device_validation_rejects_invalid_geometry() {
    let bad_bits = r#"
schema_version: "1.0"
type: bad_i2s
behavior:
  primitive: i2s_device
  i2s:
    data_bits: 24
    slot_bits: 16
"#;
    let desc = DeviceDescriptor::from_yaml(bad_bits).unwrap();
    assert!(validate_i2s_descriptor(&desc).is_err());

    let bad_period = r#"
schema_version: "1.0"
type: bad_i2s_period
behavior:
  primitive: i2s_device
  i2s:
    data_bits: 24
    slot_bits: 32
    tone_period_frames: 3
"#;
    let desc = DeviceDescriptor::from_yaml(bad_period).unwrap();
    assert!(validate_i2s_descriptor(&desc).is_err());

    let bad_one_bit = r#"
schema_version: "1.0"
type: bad_i2s_one_bit
behavior:
  primitive: i2s_device
  i2s:
    data_bits: 1
    slot_bits: 32
"#;
    let desc = DeviceDescriptor::from_yaml(bad_one_bit).unwrap();
    assert!(validate_i2s_descriptor(&desc).is_err());

    // Narrow 16-bit slots still land MSB-aligned in the 32-bit controller word.
    let narrow_slot_yaml = r#"
schema_version: "1.0"
type: generic_16bit_slot
behavior:
  primitive: i2s_device
  i2s:
    data_bits: 16
    slot_bits: 16
    align: msb
    tone_period_frames: 8
    default_level_pct: 100.0
"#;
    let mut narrow = DeclarativeI2sDevice::from_yaml("mic16", narrow_slot_yaml).unwrap();
    let w = narrow.next_slot(false);
    assert_ne!(
        w, 0,
        "16-bit slot must carry non-zero sample in top 16 bits"
    );
    assert_eq!(
        w & 0x0000_FFFF,
        0,
        "16-bit slot must be MSB-aligned in the 32-bit I2sDevice word"
    );

    // LSB alignment inside a 32-bit slot keeps data in the low 16 bits.
    let lsb_yaml = r#"
schema_version: "1.0"
type: generic_lsb_mic
behavior:
  primitive: i2s_device
  i2s:
    data_bits: 16
    slot_bits: 32
    align: lsb
    tone_period_frames: 8
    default_level_pct: 100.0
"#;
    let mut lsb = DeclarativeI2sDevice::from_yaml("mic16", lsb_yaml).unwrap();
    let s = lsb.next_slot(false);
    assert_eq!(
        s & 0xFFFF_0000,
        0,
        "16-bit LSB-aligned sample stays in low 16 bits of 32-bit slot"
    );
}
