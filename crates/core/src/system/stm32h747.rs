// SPDX-License-Identifier: MIT

//! Shared D3 data SRAM for two STM32H747 buses (RM0399, D3_SRAM_BASE).
//! This models a coherent data window only. No M7 cache, execution or DMA timing.

use crate::{bus::SystemBus, Peripheral, SimResult};
use std::sync::Arc;

/// Install one zeroed SRAM4 bank before starting the pair. Reject overlapping
/// mappings on either CPU before modifying either bus.
pub fn connect_sram4(cm7: &mut SystemBus, cm4: &mut SystemBus) -> anyhow::Result<()> {
    super::shared_ram::connect(cm7, cm4, "sram4", 0x3800_0000, 64 * 1024)
}

use crate::{cpu::CortexM, peripherals::hsem::connect_h747, Machine};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

const GCR: u64 = 0x5802_44a0;
const BOOT_C2: u8 = 1 << 3;

/// RCC_GCR is shared and software can only set its four low bits. Reset
/// routing via WW1RSC and WW2RSC is outside this boot-only model.
#[derive(Debug, Clone, Default)]
struct GlobalControl(Arc<AtomicU8>);

impl Peripheral for GlobalControl {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(if offset == 0 { self.0.load(Relaxed) } else { 0 })
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if offset == 0 {
            self.0.fetch_or(value & 0xf, Relaxed);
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

/// Deterministic instruction interleaving for paired H747 firmware.
/// Each supplied machine owns its firmware image and boot VTOR. A round
/// represents one step per released core, not a physical clock ratio.
pub struct H747Pair {
    pub cm7: Machine<CortexM>,
    pub cm4: Machine<CortexM>,
    control: GlobalControl,
    cm4_boot_vtor: u32,
    released: bool,
    in_wfe: bool,
}

impl H747Pair {
    /// Connect two already loaded images with BCM4 off (CM7 first).
    pub fn new(mut cm7: Machine<CortexM>, mut cm4: Machine<CortexM>) -> anyhow::Result<Self> {
        connect_sram4(&mut cm7.bus, &mut cm4.bus)?;
        connect_h747(&mut cm7.bus, &mut cm4.bus);
        let control = GlobalControl::default();
        for bus in [&mut cm7.bus, &mut cm4.bus] {
            bus.add_peripheral("rcc_gcr", GCR, 4, None, Box::new(control.clone()));
        }
        let cm4_boot_vtor = cm4.cpu.get_vtor();
        Ok(Self {
            cm7,
            cm4,
            control,
            cm4_boot_vtor,
            released: false,
            in_wfe: false,
        })
    }

    /// Both boot option bits set. CubeH7 uses M4 STOP for synchronization.
    pub fn simultaneous(cm7: Machine<CortexM>, cm4: Machine<CortexM>) -> anyhow::Result<Self> {
        let mut pair = Self::new(cm7, cm4)?;
        pair.released = true;
        Ok(pair)
    }

    // Only inspect the SCB on WFE transitions. An ordinary WFE keeps D2
    // running. This covers the CubeH7 STOP path, not standby or D2 DMA.
    fn update_d2(&mut self) {
        use crate::peripherals::{rcc::Rcc, scb::Scb};
        let waiting = self.cm4.cpu.waiting_for_event();
        if self.in_wfe == waiting {
            return;
        }
        self.in_wfe = waiting;
        let bus = &self.cm4.bus;
        let stopped = waiting
            && bus
                .find_peripheral_index(0xe000_ed10)
                .and_then(|i| bus.peripherals[i].dev.as_any())
                .and_then(|p| p.downcast_ref::<Scb>())
                .is_some_and(|scb| scb.scr & 4 != 0);
        for bus in [&mut self.cm7.bus, &mut self.cm4.bus] {
            if let Some(Rcc::Stm32H7(rcc)) = bus
                .find_peripheral_index(0x5802_4400)
                .and_then(|i| bus.peripherals[i].dev.as_any_mut())
                .and_then(|p| p.downcast_mut::<Rcc>())
            {
                rcc.d2_stopped = stopped;
            }
        }
    }

    /// Restart the M4 alone. Preserve shared SRAM, HSEM, GCR and the M7.
    pub fn reset_cm4(&mut self) -> SimResult<()> {
        self.cm4.cpu.set_vtor(self.cm4_boot_vtor);
        self.cm4.reset()?;
        self.update_d2();
        Ok(())
    }

    /// Return whether the M4 took a step this round.
    pub fn step(&mut self) -> SimResult<bool> {
        self.cm7.step()?;
        if !self.released && self.control.0.load(Relaxed) & BOOT_C2 != 0 {
            self.reset_cm4()?;
            self.released = true;
        }
        if self.released {
            self.cm4.step()?;
            self.update_d2();
        }
        Ok(self.released)
    }
}

/// H747 ART_CTR for M4 instruction fetch (stm32h747xx.h). Track the
/// cacheable page and enable bit. No cache contents or latency model.
#[derive(Debug, Default)]
pub(crate) struct ArtControl(u32);

impl Peripheral for ArtControl {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.0.to_le_bytes()[offset as usize & 3])
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let mut bytes = self.0.to_le_bytes();
        bytes[offset as usize & 3] = value;
        self.0 = u32::from_le_bytes(bytes) & 0x000f_ff01;
        Ok(())
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}
