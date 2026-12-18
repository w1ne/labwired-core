// SPDX-License-Identifier: MIT
//! Fast boot keeps ELF text/data flat. IDF still uses cache2phys and
//! spi_flash_mmap to discover the running partition, so expose the real
//! SPI0 MMU registers and translate mappings beyond the linked image.
use crate::bus::SystemBus;
use crate::peripherals::esp32s3::{
    flash_xip::{FlashXipPeripheral, MmuFmt, SharedMmu},
    spi_mem_flash::SpiMemFlash,
};
use crate::{Bus, Peripheral};
use anyhow::{ensure, Context, Result};
use std::sync::{Arc, Mutex};

// IDF esp32s31/include/soc/ext_mem_defs.h SOC_MMU_FLASH_VALID,
// SOC_MMU_FLASH_VALID_VAL_MASK, SOC_MMU_ENTRY_NUM, SOC_MMU_VADDR_MASK.
const PAGE: usize = 65536;
const ENTRIES: usize = 1024;
const FMT: MmuFmt = MmuFmt {
    invalid_bit: 0,
    valid_bit: 1 << 12,
    valid_val_mask: 0x7ff,
    vaddr_mask: 0x03ff_ffff,
    spiram_bit: 0,
};
fn word(b: &[u8]) -> usize {
    u32::from_le_bytes(b[..4].try_into().unwrap()) as usize
}

pub fn install(bus: &mut SystemBus, bin: &[u8], partitions: &[u8]) -> Result<()> {
    // esp_partition.h: factory app partition, type/subtype 0/0.
    ensure!(bin.len() >= 24 && bin[0] == 0xe9, "invalid ESP app header");
    let entry = partitions
        .chunks_exact(32)
        .find(|r| r[..4] == [0xaa, 0x50, 0, 0])
        .context("no factory partition")?;
    let factory = word(&entry[4..]);
    let pt = 0x8000;
    let mut flash = vec![0xff; 16 << 20];
    ensure!(
        partitions.len() <= 0xc00
            && factory >= pt + partitions.len()
            && factory <= flash.len()
            && bin.len() <= word(&entry[8..])
            && bin.len() <= flash.len() - factory,
        "invalid factory image placement"
    );
    flash[pt..pt + partitions.len()].copy_from_slice(partitions);
    flash[factory..factory + bin.len()].copy_from_slice(bin);
    let mut pages = vec![0; ENTRIES];
    let mut end = 0;
    let base = bus.flash.base_addr as usize;
    // esp_app_format.h esp_image_header_t followed by segment headers.
    let mut offset = 24;
    for _ in 0..bin[1] {
        let seg = bin
            .get(offset..offset + 8)
            .context("missing ESP segment header")?;
        offset += 8;
        let addr = word(seg);
        let len = word(&seg[4..]);
        ensure!(len <= bin.len() - offset, "short ESP segment");
        if (base..base + PAGE * ENTRIES).contains(&addr) {
            let va = addr - base;
            let pa = factory + offset;
            ensure!(
                va % PAGE == pa % PAGE && len <= PAGE * ENTRIES - va,
                "invalid XIP segment"
            );
            let limit = (va + len).div_ceil(PAGE);
            end = end.max(limit * PAGE);
            for (i, p) in pages[va / PAGE..limit].iter_mut().enumerate() {
                *p = FMT.valid_bit | (pa / PAGE + i) as u32;
            }
        }
        offset += len;
    }
    let table = Arc::new(SharedMmu {
        entries: Mutex::new(pages),
        generation: 1.into(),
    });
    let storage = Arc::new(Mutex::new(flash));
    // reg_base.h DR_REG_FLASH_SPI0_BASE, spi_mem_c_reg.h MMU_ITEM_CONTENT
    // +0x37c, INDEX +0x380, MMU_POWER_CTRL.PAGE_SIZE[4:3]=2 (hal/mmu_ll.h).
    let mut spi = SpiMemFlash::new(storage.clone()).with_mmu(table.clone());
    spi.write_u32(0x384, 2 << 3)?;
    bus.replace_or_add_peripheral_at("spi_mem_c", 0x20500000, 4096, None, Box::new(spi));
    if end < PAGE * ENTRIES {
        let xip = FlashXipPeripheral::new_mmu_fmt(storage, (base + end) as u32, table, FMT)
            .with_entry_base(0);
        bus.replace_or_add_peripheral_at(
            "flash_irom_xip",
            (base + end) as u64,
            (PAGE * ENTRIES - end) as u64,
            None,
            Box::new(xip),
        );
    }
    // esp32s31_rev0_rom.elf rom_default_spiflash_legacy_data, chip_size
    // in esp_rom_spiflash_chip_t (esp_rom_spiflash.h), header spi_size.
    let capacity = 1u32
        .checked_shl(20 + u32::from(bin[3] >> 4))
        .context("invalid flash size")?;
    bus.write_u32(super::esp32s31_rom::SPIFLASH_LEGACY_DATA + 4, capacity)?;
    bus.config.optimized_bus_access = false;
    bus.refresh_peripheral_index();
    Ok(())
}
