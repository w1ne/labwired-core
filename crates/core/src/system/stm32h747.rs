// SPDX-License-Identifier: MIT

//! Shared D3 data SRAM for two STM32H747 buses (RM0399, D3_SRAM_BASE).
//! This models a coherent data window only. No M7 cache, execution or DMA timing.

use crate::{bus::SystemBus, memory::LinearMemory, Peripheral, SimResult, SimulationError};
use std::sync::{Arc, Mutex};

const BASE: u64 = 0x3800_0000;
const SIZE: u64 = 64 * 1024;

/// Install one zeroed SRAM4 bank before starting the pair. Reject overlapping
/// mappings on either CPU before modifying either bus.
pub fn connect_sram4(cm7: &mut SystemBus, cm4: &mut SystemBus) -> anyhow::Result<()> {
    let overlaps = |start: u64, size: u64| start < BASE + SIZE && start.saturating_add(size) > BASE;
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
                    .any(|p| p.name == "sram4" || overlaps(p.base, p.size)),
            "STM32H747 SRAM4 already mapped"
        );
    }
    let bank = Arc::new(Mutex::new(LinearMemory::new(SIZE as usize, 0)));
    for bus in [cm7, cm4] {
        bus.add_peripheral("sram4", BASE, SIZE, None, Box::new(Sram4(bank.clone())));
    }
    Ok(())
}

struct Sram4(Arc<Mutex<LinearMemory>>);

impl std::fmt::Debug for Sram4 {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("STM32H747 SRAM4")
    }
}

impl Sram4 {
    fn access<T>(
        &self,
        offset: u64,
        op: impl FnOnce(&mut LinearMemory) -> Option<T>,
    ) -> SimResult<T> {
        op(&mut self.0.lock().unwrap())
            .ok_or_else(|| SimulationError::MemoryViolation(BASE.saturating_add(offset)))
    }
}

impl Peripheral for Sram4 {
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
