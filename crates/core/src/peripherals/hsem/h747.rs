// SPDX-License-Identifier: MIT

//! STM32H747 HSEM (RM0399, stm32h747xx.h). The two buses share 32 locks
//! and have separate interrupt masks and release flags. Word accesses only.
//! Keyed bulk release, RCC gating and reset sequencing are outside this model.

use super::LOCK;
use crate::peripherals::nvic::NvicState;
use crate::{bus::SystemBus, Peripheral, SimResult};
use std::sync::{
    atomic::{AtomicU32, Ordering::SeqCst},
    Arc,
};

#[derive(Debug, Default)]
struct Bank {
    owner: [AtomicU32; 32],
    ier: [AtomicU32; 2],
    pending: [AtomicU32; 2],
    emr3: [AtomicU32; 2],
    receivers: [Option<Arc<NvicState>>; 2],
}

#[derive(Debug)]
struct Port {
    bank: Arc<Bank>,
    cpu: usize,
    core_id: u32,
}

/// Install on two independently stepped buses before either core runs.
/// A peer release reaches the receiving NVIC on its next peripheral tick.
pub fn connect_h747(cm7: &mut SystemBus, cm4: &mut SystemBus) {
    let bank = Arc::new(Bank {
        receivers: [cm7.nvic.clone(), cm4.nvic.clone()],
        ..Bank::default()
    });
    for (bus, cpu, core_id, irq) in [(cm7, 0, 3, 125), (cm4, 1, 1, 126)] {
        // Each core can configure both EXTI target masks. Only the HSEM
        // event bit is implemented in each EMR3 (lines 77 and 78).
        for (target, name, base) in [
            (0, "exti_d1_emr3", 0x5800_00a4),
            (1, "exti_d2_emr3", 0x5800_00e4),
        ] {
            bus.replace_or_add_peripheral_at(
                name,
                base,
                4,
                None,
                Box::new(EventMask {
                    bank: bank.clone(),
                    target,
                }),
            );
        }
        let port = Port {
            bank: bank.clone(),
            cpu,
            core_id: core_id << 8,
        };
        bus.replace_or_add_peripheral_at("hsem", 0x5802_6400, 0x120, Some(irq), Box::new(port));
    }
}

#[derive(Debug)]
struct EventMask {
    bank: Arc<Bank>,
    target: usize,
}

fn event_bit(cpu: usize) -> u32 {
    1 << (13 + cpu)
}

impl Peripheral for EventMask {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.bank.emr3[self.target].load(SeqCst).to_le_bytes()[offset as usize & 3])
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if offset == 1 {
            self.bank.emr3[self.target]
                .store((u32::from(value) << 8) & event_bit(self.target), SeqCst);
        }
        Ok(())
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

impl Port {
    fn masked(&self, cpu: usize) -> u32 {
        self.bank.ier[cpu].load(SeqCst) & self.bank.pending[cpu].load(SeqCst)
    }

    fn word(&self, offset: u64, acquire: bool) -> u32 {
        let n = (offset as usize >> 2) & 31;
        let cpu = ((offset >> 4) & 1) as usize;
        match offset {
            0x80..=0xff if acquire => {
                let mine = LOCK | self.core_id;
                self.bank.owner[n]
                    .compare_exchange(0, mine, SeqCst, SeqCst)
                    .map_or_else(|owner| owner, |_| mine)
            }
            0..=0xff => self.bank.owner[n].load(SeqCst),
            0x100 | 0x110 => self.bank.ier[cpu].load(SeqCst),
            0x108 | 0x118 => self.bank.pending[cpu].load(SeqCst),
            0x10c | 0x11c => self.masked(cpu),
            _ => 0,
        }
    }
}

impl Peripheral for Port {
    fn peek(&self, offset: u64) -> Option<u8> {
        Some(self.word(offset & !3, false).to_le_bytes()[offset as usize & 3])
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.word(offset & !3, false).to_le_bytes()[offset as usize & 3])
    }

    fn write(&mut self, _: u64, _: u8) -> SimResult<()> {
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.word(offset, true))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let cpu = ((offset >> 4) & 1) as usize;
        match offset {
            0..=0x7c if value & 0xff00 == self.core_id => {
                let n = offset as usize / 4;
                let owner = LOCK | self.core_id | (value & 0xff);
                let slot = &self.bank.owner[n];
                if value & LOCK != 0 {
                    let _ = slot.compare_exchange(0, owner, SeqCst, SeqCst);
                } else if slot.compare_exchange(owner, 0, SeqCst, SeqCst).is_ok() {
                    for (target, pending) in self.bank.pending.iter().enumerate() {
                        let bit = 1 << n;
                        let previous = pending.fetch_or(bit, SeqCst);
                        let enabled = self.bank.ier[target].load(SeqCst);
                        // Pulse the receiving CPU event latch on a rising
                        // masked notification, independently of NVIC.ISER.
                        if previous & enabled == 0
                            && enabled & bit != 0
                            && self.bank.emr3[target].load(SeqCst) != 0
                        {
                            if let Some(nvic) = &self.bank.receivers[target] {
                                nvic.event_register.store(true, SeqCst);
                            }
                        }
                    }
                }
            }
            0x100 | 0x110 => self.bank.ier[cpu].store(value, SeqCst),
            0x104 | 0x114 => {
                self.bank.pending[cpu].fetch_and(!value, SeqCst);
            }
            _ => {}
        }
        Ok(())
    }

    fn irq_line_level(&self) -> Option<bool> {
        Some(self.masked(self.cpu) != 0)
    }
}
