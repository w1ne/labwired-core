// SPDX-License-Identifier: MIT

use crate::{bus::SystemBus, memory::LinearMemory, Peripheral, SimResult, SimulationError};
use std::sync::{Arc, Mutex};

pub(super) fn connect(
    cm7: &mut SystemBus,
    cm4: &mut SystemBus,
    name: &str,
    base: u64,
    size_bytes: u64,
) -> anyhow::Result<()> {
    let overlaps =
        |start: u64, size: u64| start < base + size_bytes && start.saturating_add(size) > base;
    for bus in [&*cm7, &*cm4] {
        let mut memory = [&bus.flash, &bus.ram].into_iter().chain(&bus.extra_mem);
        anyhow::ensure!(
            !memory.any(|m| overlaps(m.base_addr, m.data.len() as u64))
                && !bus
                    .mem_aliases
                    .iter()
                    .any(|a| overlaps(a.start, a.end.saturating_sub(a.start)))
                && !bus
                    .peripherals
                    .iter()
                    .any(|p| p.name == name || overlaps(p.base, p.size)),
            "{name} already mapped"
        );
    }
    let bank = Arc::new(Mutex::new(LinearMemory::new(size_bytes as usize, 0)));
    for bus in [cm7, cm4] {
        bus.add_peripheral(
            name,
            base,
            size_bytes,
            None,
            Box::new(SharedRam(bank.clone(), base)),
        );
    }
    Ok(())
}

struct SharedRam(Arc<Mutex<LinearMemory>>, u64);

impl std::fmt::Debug for SharedRam {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("SharedRam")
    }
}

impl SharedRam {
    fn access<T>(
        &self,
        offset: u64,
        op: impl FnOnce(&mut LinearMemory) -> Option<T>,
    ) -> SimResult<T> {
        op(&mut self.0.lock().unwrap())
            .ok_or_else(|| SimulationError::MemoryViolation(self.1.saturating_add(offset)))
    }
}

impl Peripheral for SharedRam {
    fn read(&self, offset: u64) -> SimResult<u8> {
        self.access(offset, |m| m.read_u8(offset))
    }
    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        self.access(offset, |m| m.read_u16(offset))
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        self.access(offset, |m| m.read_u32(offset))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        self.access(offset, |m| m.write_u8(offset, value).then_some(()))
    }
    fn write_u16(&mut self, offset: u64, value: u16) -> SimResult<()> {
        self.access(offset, |m| m.write_u16(offset, value).then_some(()))
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.access(offset, |m| m.write_u32(offset, value).then_some(()))
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
