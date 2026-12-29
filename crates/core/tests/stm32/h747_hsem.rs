// SPDX-License-Identifier: MIT
use labwired_core::{
    bus::SystemBus,
    peripherals::{hsem::connect_h747, nvic::NvicState},
    Bus,
};
use std::sync::{atomic::Ordering::SeqCst, Arc};

#[test]
fn h747_hsem_contention_and_peer_notification() {
    let (mut m7, mut m4) = (SystemBus::new(), SystemBus::new());
    let nvic = Arc::new(NvicState::default());
    m4.nvic = Some(nvic.clone());
    connect_h747(&mut m7, &mut m4);
    let base = 0x5802_6400;
    let r = base + 31 * 4;
    let bit = 1 << 31;
    m4.write_u32(base + 0x110, bit).unwrap();
    assert_eq!(m4.peek_byte(r + 0x83), Some(0));
    m7.write_u32(r, bit | 0x307).unwrap();
    assert_eq!(m4.read_u32(r + 0x80).unwrap(), bit | 0x307);
    m4.write_u32(r, 0x107).unwrap();
    m7.write_u32(r, 0x308).unwrap();
    assert_eq!(m7.read_u32(r).unwrap(), bit | 0x307);
    assert_eq!(m4.read_u32(base + 0x11c).unwrap(), 0);
    m7.write_u32(r, 0x307).unwrap();
    m4.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 1 << 30);
    assert_eq!(m4.read_u32(base + 0x11c).unwrap(), bit);
    m4.write_u32(base + 0x114, bit).unwrap();
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    assert_eq!(m7.read_u32(base + 0x108).unwrap(), bit);
    assert_eq!(m7.read_u32(base + 0x10c).unwrap(), 0);
    assert_eq!(m4.read_u32(r + 0x80).unwrap(), bit | 0x100);
    assert_eq!(m7.read_u32(r + 0x80).unwrap(), bit | 0x100);
}
