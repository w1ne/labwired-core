// SPDX-License-Identifier: MIT
use labwired_core::{
    bus::SystemBus,
    peripherals::{ethos_u55::EthosU55, nvic::NvicState},
    Bus,
};
use std::sync::{atomic::Ordering::SeqCst, Arc};

#[test]
fn ethos_u55_external_dma_stop_and_bad_stream() {
    use labwired_config::{ChipDescriptor, SystemManifest};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs");
    let chip = ChipDescriptor::from_file(root.join("chips/mps3-an547.yaml")).unwrap();
    let system = SystemManifest::from_file(root.join("systems/mps3-an547.yaml")).unwrap();
    let mut b = SystemBus::from_config(&chip, &system).unwrap();
    let nvic = Arc::new(NvicState::default());
    b.nvic = Some(nvic.clone());
    let base = 0x4810_2000;
    let q = b.ram.base_addr;
    // Source and destination use different base pointers and offsets.
    let commands = [
        0x130, 0x10131, 0x4030, 4, 0x4031, 8, 0x4032, 8, 0x10, 0x11, 0xffff0000,
    ];
    for (i, c) in commands.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    b.write_u32(q + 68, 0x01234567).unwrap();
    b.write_u32(q + 72, 0x89abcdef).unwrap();
    for (off, v) in [
        (0x10, q),
        (0x80, q + 64),
        (0x88, q + 96),
        (0x20, 44),
        (8, 1),
    ] {
        b.write_u32(base + off, v as u32).unwrap();
    }
    for _ in 0..10 {
        b.tick_peripherals_fully();
    }
    assert_eq!(b.read_u32(q + 104).unwrap(), 0x01234567);
    assert_eq!(b.read_u32(q + 108).unwrap(), 0x89abcdef);
    assert_eq!(b.read_u32(base + 4).unwrap(), 0xffff0022);
    assert_eq!(nvic.ispr[1].load(SeqCst), 1 << 24);
    b.write_u32(base + 8, 0xffff0002).unwrap();
    assert_eq!(nvic.ispr[1].load(SeqCst), 0);
    b.write_u32(base + 0x20, 12).unwrap(); // missing CMD1 payload
    b.write_u32(base + 8, 1).unwrap();
    for _ in 0..3 {
        b.tick_peripherals_fully();
    }
    assert_eq!(b.read_u32(base + 4).unwrap(), 16);
}

#[test]
fn ethos_u55_signed_max_pool_clips_each_channel() {
    let mut b = SystemBus::new();
    let base = 0x4810_2000;
    b.add_peripheral("ethosu", base, 0x1000, None, Box::new(EthosU55::default()));
    let q = b.ram.base_addr;
    // Two pixels, two channels, kernel 2x1, activation range [-8, 8].
    let commands = [
        0x1010a, 0x10104, 0x10105, 0x10113, 0x10114, 0x10120, 0xfff80126, 0x80127, 0x4000, 64,
        0x4004, 2, 0x4006, 1, 0x4010, 68, 0x4016, 1, 5,
        // Reuse the pooled output for signed min and max. Kernel registers persist.
        0x4000, 68, 0x4080, 72, 0x4086, 1, 0x10185, 0x4024, 1, 0x4010, 76, 0x30006, 0x4010, 80,
        0x40006, // Quarter-scale product. -3.5 rounds to -4 and -10 clips to -8.
        0x204024, 0x40000000, 0x1010114, 0x4010, 84, 6,
        // -13 times 1/4 uses -6 as the intermediate, then -3.
        0x4000, 88, 0x4080, 90, 0x4010, 92, 6, 0xffff0000,
    ];
    b.write_u32(q + 320, 0x07f9_0af0).unwrap();
    b.write_u16(q + 328, 0xfb02).unwrap();
    b.write_u32(q + 344, 0x0101_0df3).unwrap();
    // Use a separate input region so the queue and tensor cannot overlap.
    b.write_u32(base + 0x80, q as u32 + 256).unwrap();
    for (i, c) in commands.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    b.write_u32(base + 0x10, q as u32).unwrap();
    b.write_u32(base + 0x20, commands.len() as u32 * 4).unwrap();
    b.write_u32(base + 8, 1).unwrap();
    for _ in 0..56 {
        b.tick_peripherals_fully();
    }
    assert_eq!(b.read_u32(base + 4).unwrap(), 0xffff0022);
    assert_eq!(b.read_u16(q + 324).unwrap(), 0x08f9);
    assert_eq!(b.read_u16(q + 332).unwrap(), 0xfbf9);
    assert_eq!(b.read_u16(q + 336).unwrap(), 0x0802);
    assert_eq!(b.read_u16(q + 340).unwrap(), 0xf8fc);
    assert_eq!(b.read_u16(q + 348).unwrap(), 0x04fd);
}

#[test]
fn ethos_u55_pointwise_signed_weight_and_truncated_stream() {
    let mut b = SystemBus::new();
    let base = 0x4810_2000;
    b.add_peripheral("ethosu", base, 0x1000, None, Box::new(EthosU55::default()));
    let q = b.ram.base_addr;
    // One active channel. Weight -1, bias -2, scale 1/2, output zero 128.
    let commands = [
        0x4000, 128, 0x4010, 132, 0x800118, 0xff0127, 0x4020, 160, 0x4021, 69, 0x4022, 240, 0x4023,
        10, 2, 0xffff0000,
    ];
    for (i, c) in commands.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    b.write_u8(q + 128, 8).unwrap();
    // MLW direct 2-bit slice, 256 weights with zero padding, then end marker.
    b.write_u32(q + 160, 6 | (255 << 3) | (7 << 18) | (1 << 22))
        .unwrap();
    b.write_u8(q + 164, 0x30).unwrap();
    b.write_u8(q + 228, 0x70).unwrap();
    for (i, v) in [254, 255, 255, 255, 255, 0, 0, 0, 64, 31]
        .into_iter()
        .enumerate()
    {
        b.write_u8(q + 240 + i as u64, v).unwrap();
    }
    for off in [0x10, 0x80] {
        b.write_u32(base + off, q as u32).unwrap();
    }
    b.write_u32(base + 0x20, commands.len() as u32 * 4).unwrap();
    for (length, status) in [(69, 0xffff0022), (68, 16)] {
        b.write_u32(q + 9 * 4, length).unwrap();
        b.write_u32(base + 8, 0xffff0003).unwrap();
        for _ in 0..14 {
            b.tick_peripherals_fully();
        }
        assert_eq!(b.read_u32(base + 4).unwrap(), status);
        assert_eq!(b.read_u8(q + 132).unwrap(), 123);
    }
}

#[test]
fn corstone320_u85_resumes_after_stop_and_interrupts_on_parse_error() {
    use labwired_config::{ChipDescriptor, SystemManifest};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs");
    let chip = ChipDescriptor::from_file(root.join("chips/mps4-corstone320.yaml")).unwrap();
    let system = SystemManifest::from_file(root.join("systems/mps4-corstone320.yaml")).unwrap();
    let mut b = SystemBus::from_config(&chip, &system).unwrap();
    let nvic = Arc::new(NvicState::default());
    b.nvic = Some(nvic.clone());
    let base = 0x5000_4000;
    let q = b.ram.base_addr;
    assert_eq!(b.read_u32(base + 0x28).unwrap(), 0x20000118);
    b.write_u32(q, 0x10000).unwrap();
    b.write_u32(q + 4, 0x20000).unwrap();
    b.write_u32(base + 16, q as u32).unwrap();
    b.write_u32(base + 32, 8).unwrap();
    for (offset, status) in [(4, 0x10002), (8, 0x20022)] {
        b.write_u32(base + 8, 0xffff0003).unwrap();
        b.tick_peripherals_fully();
        assert_eq!(b.read_u32(base + 24).unwrap(), offset);
        assert_eq!(b.read_u32(base + 4).unwrap(), status);
    }
    b.write_u32(q, 0x4024).unwrap(); // unsupported output scale encoding
    b.write_u32(base + 8, 0xffff0003).unwrap();
    b.tick_peripherals_fully();
    assert_eq!(b.read_u32(base + 4).unwrap(), 18);
    assert_eq!(nvic.ispr[0].load(SeqCst), 1 << 16);
}

#[test]
fn corstone320_u85_signed_comparisons_require_unit_scales() {
    use labwired_core::peripherals::ethos_u55::EthosU85;
    let mut b = SystemBus::new();
    let base = 0x5000_4000;
    b.add_peripheral("ethosu", base, 0x1000, None, Box::new(EthosU85::default()));
    let q = b.ram.base_addr;
    let cmd = [
        0x4024, 1, 0x4025, 1, 0x4026, 1, 0x108, 0x10105, 0x10185, 0x1010114, 0xff800126, 0x7f0127,
        0x4000, 0, 0x4080, 1, 0x4010, 2, 0x30006, 0x4010, 3, 0x40006, 0xffff0000,
    ];
    for (i, c) in cmd.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    b.write_u16(q + 128, 0x03fe).unwrap();
    b.write_u32(base + 0x80, q as u32 + 128).unwrap();
    b.write_u32(base + 16, q as u32).unwrap();
    b.write_u32(base + 32, cmd.len() as u32 * 4).unwrap();
    for (scale, status) in [(1, 0xffff0022), (2, 18)] {
        b.write_u32(q + 20, scale).unwrap();
        b.write_u32(base + 8, 0xffff0003).unwrap();
        for _ in 0..cmd.len() {
            b.tick_peripherals_fully();
        }
        assert_eq!(b.read_u32(base + 4).unwrap(), status);
        assert_eq!(b.read_u16(q + 130).unwrap(), 0x03fe);
    }
}

#[test]
fn corstone320_u85_pointwise_second_output_group() {
    use labwired_core::peripherals::ethos_u55::EthosU85;
    let mut b = SystemBus::new();
    let base = 0x5000_4000;
    b.add_peripheral("ethosu", base, 0x1000, None, Box::new(EthosU85::default()));
    let q = b.ram.base_addr;
    let cmd = [
        0x3000124, 0x1f4024, 0x40000000, 0x10105, 0x3f0104, 0x10114, 0xf0113, 0xf0117, 0xff800126,
        0x7f0127, 0x4000, 128, 0x4006, 1, 0x4010, 192, 0x4016, 1, 0x12e, 0x4020, 224, 0x4021, 261,
        0x4022, 512, 0x4023, 160, 2, 0xffff0000,
    ];
    for (i, c) in cmd.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    // Direct two-bit MLW. Only output 8 uses input 0, with weight -1.
    b.write_u32(q + 224, 6 | (1023 << 3) | (7 << 18) | (1 << 22))
        .unwrap();
    b.write_u8(q + 224 + 4 + 128, 0x30).unwrap();
    b.write_u8(q + 224 + 260, 0x70).unwrap();
    b.write_u8(q + 128, 8).unwrap();
    b.write_u32(q + 512 + 80, (-2i32) as u32).unwrap();
    for c in 0..16 {
        b.write_u32(q + 512 + 10 * c + 4, 1 << 30).unwrap();
        b.write_u8(q + 512 + 10 * c + 8, if c == 8 { 32 } else { 31 })
            .unwrap();
    }
    for off in [16, 128] {
        b.write_u32(base + off, q as u32).unwrap();
    }
    b.write_u32(base + 32, cmd.len() as u32 * 4).unwrap();
    for (format, status) in [(0x3000124, 0xffff0022), (0x3010124, 18)] {
        b.write_u32(q, format).unwrap();
        b.write_u32(base + 8, 0xffff0003).unwrap();
        for _ in 0..48 {
            b.tick_peripherals_fully();
        }
        assert_eq!(b.read_u32(base + 4).unwrap(), status);
        assert_eq!(b.read_u8(q + 192).unwrap(), 0);
        assert_eq!(b.read_u8(q + 200).unwrap() as i8, -3);
    }
}

#[test]
fn u85_pool_output_axis_order() {
    use labwired_core::peripherals::ethos_u55::EthosU85;
    let mut b = SystemBus::new();
    let base = 0x5000_4000;
    b.add_peripheral("ethosu", base, 0x1000, None, Box::new(EthosU85::default()));
    let q = b.ram.base_addr;
    // 1x1 pooling over 2x2x2, with each input byte equal to its HWC index.
    let cmd = [
        0x1010114, 0x10105, 0x10104, 0x1010a, 0x1010b, 0x10111, 0x10112, 0x10113, 0x1011a, 0x1011b,
        0x4024, 1, 0x7f0127, 0x4004, 2, 0x4005, 4, 0x4006, 1, 0x4010, 8, 0x4014, 2, 0x4015, 4,
        0x4016, 1, 5, 0xffff0000,
    ];
    for (i, c) in cmd.into_iter().enumerate() {
        b.write_u32(q + 4 * i as u64, c).unwrap();
    }
    let data = q + 256;
    b.write_u32(data, 0x03020100).unwrap();
    b.write_u32(data + 4, 0x07060504).unwrap();
    b.write_u32(base + 0x80, data as u32).unwrap();
    b.write_u32(base + 16, q as u32).unwrap();
    b.write_u32(base + 32, cmd.len() as u32 * 4).unwrap();
    for (mode, expected) in [
        (0, 0x03020100),
        (1, 0x05040100),
        (2, 0x03010200),
        (3, 0x05010400),
        (6, 0x06040200),
        (7, 0x06020400),
    ] {
        b.write_u32(q, cmd[0] | mode << 27).unwrap();
        b.write_u32(base + 8, 0xffff0003).unwrap();
        for _ in 0..48 {
            b.tick_peripherals_fully();
        }
        assert_eq!(b.read_u32(base + 4).unwrap(), 0xffff0022);
        assert_eq!(b.read_u32(data + 8).unwrap(), expected);
    }
    for reserved in [4, 5] {
        b.write_u32(q, cmd[0] | reserved << 27).unwrap();
        b.write_u32(data + 8, 0xdead_beef).unwrap();
        b.write_u32(base + 8, 0xffff0003).unwrap();
        for _ in 0..48 {
            b.tick_peripherals_fully();
        }
        assert_eq!(b.read_u32(base + 4).unwrap(), 18);
        assert_eq!(b.read_u32(data + 8).unwrap(), 0xdead_beef);
    }
}
