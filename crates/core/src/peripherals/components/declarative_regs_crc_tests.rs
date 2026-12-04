// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn embedded_crc_tracks_composite_word_and_preserves_other_bits() {
    // Polynomial long division with input bits appended, independent of the production helper.
    fn reference(word: u32, bits: u32, width: u32, poly: u32, init: u32) -> u32 {
        let mut remainder = init;
        for bit in (0..bits).rev() {
            remainder = remainder * 2 + ((word >> bit) & 1);
            if remainder >= (1 << width) {
                remainder ^= (1 << width) | poly;
            }
        }
        remainder
    }
    let yaml = r#"
name: VALUE
addr: 0x30
width: 3
endian: be
access: r
reset: 0xfe0000
fields:
  - {source: data, shift: 0, width_bits: 16}
  - {source: valid, shift: 16, width_bits: 1}
crc: {width: 7, poly: 0x09, init: 0x7f, shift: 17}
"#;
    let mut r: RegisterSpec = serde_yaml::from_str(yaml).unwrap();
    r.validate_crc().unwrap();
    let mut slots = HashMap::from([("data".into(), 0x1234 as f64), ("valid".into(), 1.0)]);
    let read = |r: &RegisterSpec, slots: &HashMap<String, f64>| {
        register_read_bytes(r, slots, &HashMap::new())
    };
    let word = 0x11234;
    let crc = reference(word, 17, 7, 9, 127);
    assert_eq!(crc, 0x1a);
    let expected = ((crc << 17) | word).to_be_bytes()[1..].to_vec();
    assert_eq!(read(&r, &slots), expected);
    slots.insert("data".into(), 0x1235 as f64);
    let changed_word = 0x11235;
    let changed_crc = reference(changed_word, 17, 7, 9, 127);
    assert_ne!(crc, changed_crc);
    assert_eq!(
        read(&r, &slots),
        ((changed_crc << 17) | changed_word).to_be_bytes()[1..]
    );
    r.crc.as_mut().unwrap().over_bits = Some(8);
    let short_crc = reference(changed_word, 8, 7, 9, 127);
    assert_eq!(
        read(&r, &slots),
        ((short_crc << 17) | changed_word).to_be_bytes()[1..]
    );
    // A field below the top of the word must not disturb surrounding bits.
    let c = r.crc.as_mut().unwrap();
    c.shift = 8;
    c.over_bits = Some(8);
    r.endian = Endian::Le;
    let expected =
        (0xfe0000u32 | changed_word) & !(0x7f << 8) | (reference(changed_word, 8, 7, 9, 127) << 8);
    assert_eq!(read(&r, &slots), expected.to_le_bytes()[..3]);
    r.endian = Endian::Be;
    let mut sourced: RegisterSpec = serde_yaml::from_str(
        "name: SOURCED\naddr: 0x30\nwidth: 2\nendian: be\naccess: r\nsource: data\n",
    )
    .unwrap();
    sourced.crc = Some(labwired_config::RegisterCrcSpec {
        width: 8,
        poly: 0xff,
        init: 0xff,
        shift: 0,
        over_bits: Some(0),
    });
    sourced.validate_crc().unwrap();
    assert_eq!(read(&sourced, &slots), vec![0x12, 0xff]);
    let c = sourced.crc.as_mut().unwrap();
    *c = labwired_config::RegisterCrcSpec {
        width: 1,
        poly: 1,
        init: 1,
        shift: 15,
        over_bits: Some(0),
    };
    sourced.validate_crc().unwrap();
    assert_eq!(read(&sourced, &slots), vec![0x92, 0x35]);
    r.crc = None;
    assert_eq!(
        read(&r, &slots),
        (0xfe0000u32 | changed_word).to_be_bytes()[1..]
    );
}
