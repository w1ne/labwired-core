// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Classic ESP32 flash-cache MMU + hybrid XIP windows.
//!
//! Silicon layout (TRM / `soc/dport_reg.h` / `hal/mmu_ll.h`):
//! - `DPORT_PRO_FLASH_MMU_TABLE` @ `0x3FF1_0000` (384 × u32)
//! - `DPORT_APP_FLASH_MMU_TABLE` @ `0x3FF1_2000` (384 × u32)
//! - Entry: bit8 = invalid (`SOC_MMU_INVALID`), bits[7:0] = flash page (64 KiB)
//! - Page size always 64 KiB
//!
//! Fast-boot loads the ELF into an overlay (`write` path). Dirty overlay pages
//! serve instruction/data for execution. Clean pages with a valid MMU entry
//! serve the shared flash backing — that is how temporary `spi_flash_mmap` of
//! the partition table (flash `0x8000`) becomes visible without a firmware
//! OTA thunk. Pre-seeded MMU entries for the app IROM/DROM ranges make
//! `spi_flash_cache2phys` return a physical address inside `app0`.

use crate::{Peripheral, SimResult};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

/// ESP32 flash MMU page size (bytes).
pub const PAGE_SIZE: u32 = 64 * 1024;
/// Number of MMU table entries used by IDF for flash (excludes PSRAM tail).
pub const ENTRY_NUM: usize = 384;
/// `SOC_MMU_INVALID` — entry is free / unmapped when this bit is set.
pub const MMU_INVALID: u32 = 1 << 8;

const VADDR_MASK: u32 = 0x003F_FFFF;

/// Shared PRO/APP MMU tables + physical flash array.
#[derive(Debug)]
pub struct Esp32FlashShared {
    pub flash: Arc<Mutex<Vec<u8>>>,
    pub pro_mmu: Mutex<Vec<u32>>,
    pub app_mmu: Mutex<Vec<u32>>,
}

impl Esp32FlashShared {
    pub fn new(flash_size: usize) -> Arc<Self> {
        Arc::new(Self {
            flash: Arc::new(Mutex::new(vec![0xFFu8; flash_size])),
            pro_mmu: Mutex::new(vec![MMU_INVALID; ENTRY_NUM]),
            app_mmu: Mutex::new(vec![MMU_INVALID; ENTRY_NUM]),
        })
    }

    /// Write `data` into the physical flash image at `offset`.
    pub fn write_flash(this: &Arc<Self>, offset: usize, data: &[u8]) {
        let mut flash = this.flash.lock().unwrap();
        if offset >= flash.len() {
            return;
        }
        let n = data.len().min(flash.len() - offset);
        flash[offset..offset + n].copy_from_slice(&data[..n]);
    }

    /// Pre-seed MMU so `cache2phys` of app IROM/DROM lands inside `app0`
    /// (flash base `app_flash_base`, typically `0x1_0000`). Does **not**
    /// change overlay contents — execution still comes from the ELF load.
    pub fn seed_app_xip_mmu(this: &Arc<Self>, app_flash_base: u32, num_pages: u32) {
        let first_phys = app_flash_base / PAGE_SIZE;
        let mut pro = this.pro_mmu.lock().unwrap();
        let mut app = this.app_mmu.lock().unwrap();
        for i in 0..num_pages {
            let phys = first_phys.wrapping_add(i) & 0xFF;
            let drom_va = 0x3F40_0000u32.wrapping_add(i * PAGE_SIZE);
            if let Some(e) = entry_id(drom_va) {
                if e < ENTRY_NUM {
                    pro[e] = phys;
                    app[e] = phys;
                }
            }
            let irom_va = 0x400D_0000u32.wrapping_add(i * PAGE_SIZE);
            if let Some(e) = entry_id(irom_va) {
                if e < ENTRY_NUM {
                    pro[e] = phys;
                    app[e] = phys;
                }
            }
        }
    }
}

/// Map classic-ESP32 vaddr → MMU entry index (`mmu_ll_get_entry_id`).
pub fn entry_id(vaddr: u32) -> Option<usize> {
    let page = ((vaddr & VADDR_MASK) >> 16) as usize;
    if (0x3F40_0000..0x3F80_0000).contains(&vaddr) {
        Some(page) // DROM0, offset 0
    } else if (0x400D_0000..0x4040_0000).contains(&vaddr) {
        Some(64 + page) // IRAM0 cache
    } else if (0x4040_0000..0x4080_0000).contains(&vaddr) {
        Some(128 + page) // IRAM1 cache
    } else if (0x4080_0000..0x40C0_0000).contains(&vaddr) {
        Some(192 + page) // IROM0 cache
    } else {
        None
    }
}

/// MMU table register block (PRO or APP).
#[derive(Debug)]
pub struct Esp32FlashMmuRegs {
    shared: Arc<Esp32FlashShared>,
    is_pro: bool,
}

impl Esp32FlashMmuRegs {
    pub fn new_pro(shared: Arc<Esp32FlashShared>) -> Self {
        Self {
            shared,
            is_pro: true,
        }
    }
    pub fn new_app(shared: Arc<Esp32FlashShared>) -> Self {
        Self {
            shared,
            is_pro: false,
        }
    }

    pub fn shared(&self) -> &Arc<Esp32FlashShared> {
        &self.shared
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
        if self.is_pro {
            self.shared.pro_mmu.lock().unwrap()
        } else {
            self.shared.app_mmu.lock().unwrap()
        }
    }
}

impl Peripheral for Esp32FlashMmuRegs {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word_off = (offset as usize) & !3;
        let shift = ((offset as usize) & 3) * 8;
        let idx = word_off / 4;
        let table = self.table();
        let w = table.get(idx).copied().unwrap_or(MMU_INVALID);
        Ok(((w >> shift) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = (offset as usize) & !3;
        let shift = ((offset as usize) & 3) * 8;
        let idx = word_off / 4;
        if idx >= ENTRY_NUM {
            return Ok(());
        }
        let mut table = self.table();
        let mut w = table[idx];
        w = (w & !(0xFFu32 << shift)) | ((value as u32) << shift);
        table[idx] = w;
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let idx = (offset as usize) / 4;
        let table = self.table();
        Ok(table.get(idx).copied().unwrap_or(MMU_INVALID))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let idx = (offset as usize) / 4;
        if idx < ENTRY_NUM {
            self.table()[idx] = value;
        }
        Ok(())
    }
}

/// Hybrid flash XIP window: dirty overlay (ELF) + clean MMU→flash path.
#[derive(Debug)]
pub struct ClassicFlashWindow {
    base: u32,
    size: usize,
    overlay: RefCell<Vec<u8>>,
    /// Bit i set ⇒ page i was written (serve overlay).
    dirty: RefCell<u64>,
    shared: Arc<Esp32FlashShared>,
}

impl ClassicFlashWindow {
    pub fn new(base: u32, size: usize, shared: Arc<Esp32FlashShared>) -> Self {
        assert!(size <= 4 * 1024 * 1024);
        Self {
            base,
            size,
            overlay: RefCell::new(vec![0u8; size]),
            dirty: RefCell::new(0),
            shared,
        }
    }

    fn page_of(offset: u64) -> usize {
        (offset / PAGE_SIZE as u64) as usize
    }

    fn mark_dirty(&self, offset: u64, nbytes: usize) {
        if nbytes == 0 {
            return;
        }
        let start = Self::page_of(offset);
        let end = Self::page_of(offset + nbytes as u64 - 1);
        let mut d = self.dirty.borrow_mut();
        for p in start..=end.min(63) {
            *d |= 1u64 << p;
        }
    }

    fn page_dirty(&self, page: usize) -> bool {
        page < 64 && (*self.dirty.borrow() & (1u64 << page)) != 0
    }

    fn translate_flash(&self, offset: u64) -> Option<usize> {
        let vaddr = self.base.wrapping_add(offset as u32);
        let entry = entry_id(vaddr)?;
        let mmu = self.shared.pro_mmu.lock().unwrap();
        let val = *mmu.get(entry)?;
        if val & MMU_INVALID != 0 {
            return None;
        }
        let phys_page = (val & 0xFF) as usize;
        let in_page = (offset as usize) & (PAGE_SIZE as usize - 1);
        Some(phys_page * PAGE_SIZE as usize + in_page)
    }

    /// `read_u32` when all four bytes share one page, both as a window page
    /// (`page_dirty`) and as an MMU page (`translate_flash`): one dirty test,
    /// one translation and one flash lock instead of four of each. Every byte
    /// then takes the same branch of `read_byte` and the physical addresses
    /// are consecutive, so the word is the one four `read_byte`s assemble.
    /// `None` (straddling a page, past the window, or a flash image too short
    /// for all four bytes) falls back to the byte path.
    fn read_u32_one_page(&self, offset: u64) -> Option<u32> {
        let last = PAGE_SIZE as u64 - 4;
        let vaddr = self.base.wrapping_add(offset as u32);
        if offset & (PAGE_SIZE as u64 - 1) > last
            || u64::from(vaddr & (PAGE_SIZE - 1)) > last
            || offset + 4 > self.size as u64
        {
            return None;
        }
        let at = offset as usize;
        let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if !self.page_dirty(Self::page_of(offset)) {
            if let Some(phys) = self.translate_flash(offset) {
                let flash = self.shared.flash.lock().unwrap();
                return flash.get(phys..phys + 4).map(word);
            }
        }
        Some(word(&self.overlay.borrow()[at..at + 4]))
    }

    fn read_byte(&self, offset: u64) -> u8 {
        if offset as usize >= self.size {
            return 0;
        }
        let page = Self::page_of(offset);
        if self.page_dirty(page) {
            return self.overlay.borrow()[offset as usize];
        }
        if let Some(phys) = self.translate_flash(offset) {
            let flash = self.shared.flash.lock().unwrap();
            return flash.get(phys).copied().unwrap_or(0xFF);
        }
        self.overlay.borrow()[offset as usize]
    }
}

impl Peripheral for ClassicFlashWindow {
    fn read_xip_code_byte(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }

    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(self.read_byte(offset))
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if (offset as usize) < self.size {
            self.overlay.borrow_mut()[offset as usize] = value;
            self.mark_dirty(offset, 1);
        }
        Ok(())
    }

    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        let b0 = self.read_byte(offset) as u16;
        let b1 = self.read_byte(offset + 1) as u16;
        Ok(b0 | (b1 << 8))
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        if let Some(v) = self.read_u32_one_page(offset) {
            return Ok(v);
        }
        let b0 = self.read_byte(offset) as u32;
        let b1 = self.read_byte(offset + 1) as u32;
        let b2 = self.read_byte(offset + 2) as u32;
        let b3 = self.read_byte(offset + 3) as u32;
        Ok(b0 | (b1 << 8) | (b2 << 16) | (b3 << 24))
    }

    fn write_u16(&mut self, offset: u64, value: u16) -> SimResult<()> {
        self.write(offset, value as u8)?;
        self.write(offset + 1, (value >> 8) as u8)
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write(offset, value as u8)?;
        self.write(offset + 1, (value >> 8) as u8)?;
        self.write(offset + 2, (value >> 16) as u8)?;
        self.write(offset + 3, (value >> 24) as u8)
    }
}

/// Seed partition table at flash `0x8000`, pre-map app XIP MMU for
/// `cache2phys`, and attach the same flash image to SPI0/SPI1.
///
/// `partitions = None` does **not** mean "leave flash erased" — it means "no
/// firmware-specific table, use the built-in default". Erased flash at `0x8000`
/// is never a correct answer: ESP-IDF reads it as "this chip has no NVS and no
/// coredump partition", so `nvs_flash_init()` returns `ESP_ERR_NOT_FOUND` and
/// every `Preferences`-using sketch fails on the twin while working on silicon.
/// See `boot::esp_partition_table`.
///
/// A real `partitions.bin` (the CLI resolves one next to the ELF) always wins;
/// it describes that image's actual flash layout.
pub fn seed_esp32_flash_image(
    bus: &mut crate::bus::SystemBus,
    partitions: Option<&[u8]>,
) -> anyhow::Result<()> {
    let idx = bus
        .find_peripheral_index_by_name("flash_mmu_pro")
        .ok_or_else(|| anyhow::anyhow!("flash_mmu_pro missing — configure_xtensa_esp32 first"))?;
    let shared = {
        let any = bus.peripherals[idx]
            .dev
            .as_any()
            .ok_or_else(|| anyhow::anyhow!("flash_mmu_pro as_any missing"))?;
        let regs = any
            .downcast_ref::<Esp32FlashMmuRegs>()
            .ok_or_else(|| anyhow::anyhow!("flash_mmu_pro type mismatch"))?;
        regs.shared().clone()
    };

    let default_pt;
    let pt: &[u8] = match partitions {
        Some(pt) => pt,
        None => {
            default_pt = crate::boot::esp_partition_table::default_partition_table();
            &default_pt
        }
    };
    Esp32FlashShared::write_flash(
        &shared,
        crate::boot::esp_partition_table::PARTITION_TABLE_OFFSET as usize,
        pt,
    );
    // App image identity for cache2phys: map ~1 MiB of IROM/DROM → flash 0x10000+.
    Esp32FlashShared::seed_app_xip_mmu(&shared, 0x1_0000, 16);

    for name in ["spi0", "spi1"] {
        if let Some(spi_idx) = bus.find_peripheral_index_by_name(name) {
            if let Some(spi) = bus.peripherals[spi_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<crate::peripherals::esp32::spi::Esp32Spi>())
            {
                spi.set_flash_backing(shared.flash.clone());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_id_irom_app_text() {
        // 0x400D_4748 → page 0xD within IRAM0 → entry 64+13 = 77
        assert_eq!(entry_id(0x400D_4748), Some(77));
    }

    #[test]
    fn entry_id_drom_base() {
        // 0x3F40_0000 & 0x3F_FFFF == 0 → first DROM MMU entry
        assert_eq!(entry_id(0x3F40_0000), Some(0));
        assert_eq!(entry_id(0x3F41_0000), Some(1));
    }

    /// `read_u32`'s one-page path against the four-`read_byte` word it
    /// replaces, at every offset near a page edge, over each branch: a clean
    /// page mapped to flash, an MMU-invalid page (overlay), a dirty page
    /// (overlay), a mapping whose flash image ends mid-word, the window end,
    /// and a window whose base is not page aligned (window pages and MMU
    /// pages then disagree, and the path must decline where either is split).
    #[test]
    fn word_read_matches_four_byte_reads() {
        let page = PAGE_SIZE as u64;
        // Physical page 1 holds only 0x10 bytes: the short-image case.
        let shared = Esp32FlashShared::new(PAGE_SIZE as usize + 0x10);
        let image: Vec<u8> = (0..PAGE_SIZE as usize + 0x10)
            .map(|i| (i * 7 + 3) as u8)
            .collect();
        Esp32FlashShared::write_flash(&shared, 0, &image);
        {
            let mut mmu = shared.pro_mmu.lock().unwrap();
            let e = entry_id(0x3F40_0000).unwrap();
            mmu[e] = 1; // window page 0 -> physical page 1 (short)
            mmu[e + 1] = MMU_INVALID; // page 1 -> overlay
            mmu[e + 2] = 0; // page 2 -> physical page 0, then dirtied
            mmu[e + 3] = 0; // page 3 -> physical page 0, clean
            mmu[e + 4] = 0;
        }
        let check = |base: u32| {
            let mut win = ClassicFlashWindow::new(base, 4 * PAGE_SIZE as usize, shared.clone());
            // Dirty window page 2 only (both ends of it); pages 0, 1, 3 stay
            // clean so the flash, MMU-invalid and short-image branches run.
            for i in 0..0x20u64 {
                win.write(2 * page + i, 0xC0 | i as u8).unwrap();
                win.write(3 * page - 0x20 + i, 0x80 | i as u8).unwrap();
            }
            assert!(!win.page_dirty(1) && win.page_dirty(2) && !win.page_dirty(3));
            let (mut fast, mut slow) = (0, 0);
            let mut offsets = Vec::new();
            for p in 0..4 {
                for d in 0..0x14 {
                    offsets.push(p * page + d);
                    offsets.push(p * page + page - 1 - d);
                }
            }
            for &off in &offsets {
                let bytes = [0, 1, 2, 3].map(|i| win.read_byte(off + i) as u32);
                let want = bytes[0] | bytes[1] << 8 | bytes[2] << 16 | bytes[3] << 24;
                match win.read_u32_one_page(off) {
                    Some(v) => {
                        fast += 1;
                        assert_eq!(v, want, "base {base:#x} offset {off:#x}");
                    }
                    None => slow += 1,
                }
                assert_eq!(
                    win.read_u32(off).unwrap(),
                    want,
                    "base {base:#x} offset {off:#x}"
                );
            }
            (fast, slow)
        };
        let (fast, slow) = check(0x3F40_0000);
        assert!(
            fast > 100 && slow >= 3 * 4,
            "aligned: fast {fast}, slow {slow}"
        );
        let (fast, slow) = check(0x3F40_8000);
        assert!(
            fast > 100 && slow > 3 * 4,
            "unaligned: fast {fast}, slow {slow}"
        );
    }

    #[test]
    fn hybrid_clean_page_serves_flash() {
        let shared = Esp32FlashShared::new(4 * 1024 * 1024);
        Esp32FlashShared::write_flash(&shared, 0x8000, &[0xAA, 0x50]);
        {
            let e = entry_id(0x3F40_0000).unwrap();
            shared.pro_mmu.lock().unwrap()[e] = 0; // valid, page 0
        }
        let win = ClassicFlashWindow::new(0x3F40_0000, 0x40_0000, shared);
        assert_eq!(win.read_byte(0x8000), 0xAA);
        assert_eq!(win.read_byte(0x8001), 0x50);
    }

    #[test]
    fn hybrid_dirty_page_prefers_overlay() {
        let shared = Esp32FlashShared::new(4 * 1024 * 1024);
        {
            let e = entry_id(0x400D_0000).unwrap();
            shared.pro_mmu.lock().unwrap()[e] = 1;
        }
        let mut win = ClassicFlashWindow::new(0x400D_0000, 0x40_0000, shared);
        win.write(0, 0xE9).unwrap();
        assert_eq!(win.read_byte(0), 0xE9);
    }
}
