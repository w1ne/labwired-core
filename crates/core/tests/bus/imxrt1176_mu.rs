// SPDX-License-Identifier: MIT
use labwired_core::{
    bus::SystemBus,
    peripherals::{imxrt::mu::connect_rt1176, nvic::NvicState},
    Bus,
};
use std::sync::{atomic::Ordering::SeqCst, Arc};

#[test]
fn imxrt1176_mu_transfer_and_peer_irq() {
    let (mut a, mut b) = (SystemBus::new(), SystemBus::new());
    let nvic = Arc::new(NvicState::default());
    b.nvic = Some(nvic.clone());
    connect_rt1176(&mut a, &mut b);
    let (tx, rx) = (0x40c4_8000, 0x40c4_c000);
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0xf0_0000);
    b.write_u32(rx + 0x24, 1 << 27).unwrap();
    a.write_u32(tx + 12, 0).unwrap();
    b.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    a.write_u32(tx, 0x1234).unwrap();
    b.tick_peripherals_fully();
    assert_eq!(nvic.ispr[3].load(SeqCst), 1 << 22);
    assert_eq!(b.peek_byte(rx + 0x10), Some(0x34));
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0x60_0000);
    assert_eq!(b.read_u32(rx + 0x20).unwrap(), 0x9f0_0000);
    assert_eq!(b.read_u32(rx + 0x10).unwrap(), 0x1234);
    assert_eq!(nvic.ispr[3].load(SeqCst), 0);
    assert_eq!(b.read_u32(rx + 0x1c).unwrap(), 0);
    assert_eq!(a.read_u32(tx + 0x20).unwrap(), 0xf0_0000);
    b.write_u32(rx + 4, u32::MAX).unwrap();
    assert_eq!(a.read_u32(tx + 0x14).unwrap(), u32::MAX);
}
