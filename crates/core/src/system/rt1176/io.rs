// SPDX-License-Identifier: MIT

//! Shared RT1176 register access for preloaded firmware. Layout from
//! MIMXRT1176_cm7.h and fsl_clock.h. No pad routing, locks or GPIO IRQs.

use crate::{
    bus::SystemBus,
    peripherals::{
        gpio::{GpioPort, GpioRegisterLayout},
        imxrt::lpcg,
    },
    Peripheral, SimResult,
};
use std::sync::{
    atomic::{AtomicBool, Ordering::SeqCst},
    Arc, Mutex,
};

/// Attach the shared main IOMUXC and GPIO banks to two bare buses.
pub fn connect_io(a: &mut SystemBus, b: &mut SystemBus) {
    let mux = lpcg::connect(a, b, "ccm_iomuxc", 49);
    let gpio = lpcg::connect(a, b, "ccm_gpio", 51);
    let pads = Arc::new(Mutex::new(Iomux([0; 450])));
    for bus in [&mut *a, &mut *b] {
        bus.replace_or_add_peripheral_at(
            "iomuxc",
            0x400e_8010,
            450 * 4,
            None,
            Box::new(Shared(pads.clone(), mux.clone())),
        );
    }
    for n in 1..=13 {
        let base = match n {
            1..=6 => 0x4012_c000 + (n - 1) * 0x4000,
            7..=12 => 0x40c5_c000 + (n - 7) * 0x4000,
            _ => 0x40ca_0000,
        };
        let port = Arc::new(Mutex::new(GpioPort::new_with_layout(
            GpioRegisterLayout::Imxrt,
        )));
        for bus in [&mut *a, &mut *b] {
            bus.replace_or_add_peripheral_at(
                &format!("gpio{n}"),
                base,
                0x90,
                None,
                Box::new(Shared(port.clone(), gpio.clone())),
            );
        }
    }
}

#[derive(Debug)]
struct Shared<T>(Arc<Mutex<T>>, Arc<AtomicBool>);

impl<T: Peripheral> Peripheral for Shared<T> {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if self.1.load(SeqCst) {
            self.0.lock().unwrap().read_u32(offset)
        } else {
            Ok(0)
        }
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if self.1.load(SeqCst) {
            self.0.lock().unwrap().write_u32(offset, value)?;
        }
        Ok(())
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.read_u32(offset & !3)?.to_le_bytes()[offset as usize & 3])
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if self.1.load(SeqCst) {
            self.0.lock().unwrap().write(offset, value)?;
        }
        Ok(())
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

// Low configuration fields only. 145 mux, 145 pad and 160 daisy registers.
#[derive(Debug)]
struct Iomux([u8; 450]);
impl Peripheral for Iomux {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(if offset & 3 == 0 {
            self.0[offset as usize / 4]
        } else {
            0
        })
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if offset & 3 == 0 {
            let i = offset as usize / 4;
            self.0[i] = value
                & match i {
                    0..=289 => 31,
                    413..=418 => 0,
                    _ => 3,
                };
        }
        Ok(())
    }
}
