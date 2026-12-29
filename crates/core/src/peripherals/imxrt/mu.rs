// SPDX-License-Identifier: MIT

//! i.MX RT1176 messaging unit. Layout and bit ordering from NXP
//! MIMXRT1176_cm7.h, MIMXRT1176_cm4.h and fsl_mu.h (MCUX SDK 8a289764).
//! Word transfers, peer flags and TX-empty/RX-full interrupts. No reset requests,
//! general interrupts or link latency. Flag updates complete immediately.

use crate::{bus::SystemBus, Peripheral, SimResult};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
    Arc,
};

// A zero payload must be distinguishable from an empty slot.
const FULL: u64 = 1 << 32;
#[derive(Debug, Default)]
struct Channels {
    slots: [AtomicU64; 4],
    flags: AtomicU32,
}

#[derive(Debug)]
struct Mu {
    tx: Arc<Channels>,
    rx: Arc<Channels>,
    enables: u32,
    clock: Arc<AtomicBool>,
}

/// Attach one bidirectional MU to the two CPU-local address spaces.
pub fn connect_rt1176(cm7: &mut SystemBus, cm4: &mut SystemBus) {
    let a = Arc::new(Channels::default());
    let b = Arc::new(Channels::default());
    let ca = super::lpcg::connect(cm7, cm4, "ccm_mua", 20);
    let cb = super::lpcg::connect(cm7, cm4, "ccm_mub", 21);
    for (bus, name, base, tx, rx, clock) in [
        (cm7, "mua", 0x40c4_8000, a.clone(), b.clone(), ca),
        (cm4, "mub", 0x40c4_c000, b, a, cb),
    ] {
        bus.replace_or_add_peripheral_at(
            name,
            base,
            0x28,
            Some(118),
            Box::new(Mu {
                tx,
                rx,
                enables: 0,
                clock,
            }),
        );
    }
}

impl Mu {
    fn status(&self) -> u32 {
        let mut sr = self.rx.flags.load(SeqCst);
        for i in 0..4 {
            if self.tx.slots[i].load(SeqCst) == 0 {
                sr |= 1 << (23 - i);
            }
            if self.rx.slots[i].load(SeqCst) != 0 {
                sr |= 1 << (27 - i);
            }
        }
        sr
    }

    fn word(&self, offset: u64, consume: bool) -> u32 {
        if !self.clock.load(SeqCst) {
            return 0;
        }
        match offset {
            0x10..=0x1c => {
                let slot = &self.rx.slots[((offset - 0x10) / 4) as usize];
                let data = if consume {
                    slot.swap(0, SeqCst)
                } else {
                    slot.load(SeqCst)
                };
                data as u32
            }
            0x20 => self.status(),
            0x24 => self.enables | self.tx.flags.load(SeqCst),
            _ => 0,
        }
    }
}

impl Peripheral for Mu {
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.word(offset, true))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if !self.clock.load(SeqCst) {
            return Ok(());
        }
        match offset {
            0..=0xc => {
                // The SDK waits for TE before transmitting. Preserve an
                // unread message on an out-of-protocol second write.
                let _ = self.tx.slots[offset as usize / 4].compare_exchange(
                    0,
                    FULL | u64::from(value),
                    SeqCst,
                    SeqCst,
                );
            }
            0x24 => {
                self.enables = value & 0x0ff0_0000;
                self.tx.flags.store(value & 7, SeqCst);
            }
            _ => {}
        }
        Ok(())
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.word(offset & !3, false).to_le_bytes()[offset as usize & 3])
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn write(&mut self, _: u64, _: u8) -> SimResult<()> {
        Ok(())
    }
    fn irq_line_level(&self) -> Option<bool> {
        Some(self.enables != 0 && self.clock.load(SeqCst) && self.status() & self.enables != 0)
    }
    fn reads_can_deassert_irq(&self) -> bool {
        true
    }
}
