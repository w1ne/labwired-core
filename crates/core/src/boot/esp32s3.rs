// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Fast-boot for ESP32-S3 ELFs (`xtensa-esp32s3-none-elf` target).
//!
//! Skips the BROM and 2nd-stage bootloader; places ELF segments at their
//! virtual addresses via the bus and synthesises post-bootloader CPU state.
//!
//! Plan 2 Task 1: this initial version places ALL segments via `bus.write_u8`.
//! Task 8 extends `BootOpts` with a `flash_backing` field and routes flash-XIP
//! segments to the shared backing buffer directly.

use crate::boot::{BootError, BootResult};
use crate::bus::SystemBus;
use crate::cpu::xtensa_lx7::XtensaLx7;
use crate::{Bus, Cpu};
use goblin::elf::program_header::PT_LOAD;
use goblin::elf::Elf;

/// Per-call options for `fast_boot`.
#[derive(Clone)]
pub struct BootOpts {
    /// Used as the SP if the ELF lacks a recognized stack-top symbol
    /// (`_stack_start_cpu0` or `_stack_top`).
    pub stack_top_fallback: u32,
    /// I-cache (0x4200_0000) flash backing buffer.  When set, segments whose
    /// virtual address falls in [0x4200_0000, 0x4400_0000) are written here
    /// instead of through the bus (since FlashXipPeripheral::write raises
    /// MemoryViolation).
    pub icache_backing: Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>>,
    /// D-cache (0x3C00_0000) flash backing buffer; same role as
    /// `icache_backing` but for the read-only data window.
    pub dcache_backing: Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>>,
    /// When set (typical factory app0 @ `0x10000`), XIP segments are stored at
    /// `factory_flash_base + (vaddr & window_offset)` so MMU entries that map
    /// VA pages → factory pages make both XIP fetch and `cache2phys` agree.
    pub factory_flash_base: Option<u32>,
}

impl Default for BootOpts {
    fn default() -> Self {
        Self {
            stack_top_fallback: 0x3FCD_FFF0,
            factory_flash_base: None,
            icache_backing: None,
            dcache_backing: None,
        }
    }
}

/// Classification of a flash-XIP virtual address.
enum XipWindow {
    Icache(usize),
    Dcache(usize),
}

/// If `vaddr` lies in either flash-XIP window, return which window plus the
/// byte offset into the corresponding backing (assuming identity mapping,
/// which `configure_xtensa_esp32s3` sets up). Else None.
fn classify_xip(vaddr: u32) -> Option<XipWindow> {
    const ICACHE_BASE: u32 = 0x4200_0000;
    const DCACHE_BASE: u32 = 0x3C00_0000;
    const WINDOW_SIZE: u32 = 0x0200_0000;
    if (ICACHE_BASE..ICACHE_BASE + WINDOW_SIZE).contains(&vaddr) {
        return Some(XipWindow::Icache((vaddr - ICACHE_BASE) as usize));
    }
    if (DCACHE_BASE..DCACHE_BASE + WINDOW_SIZE).contains(&vaddr) {
        return Some(XipWindow::Dcache((vaddr - DCACHE_BASE) as usize));
    }
    None
}

/// Result of a successful boot.
#[derive(Debug, Clone, Copy)]
pub struct BootSummary {
    pub entry: u32,
    pub stack: u32,
    pub segments_loaded: usize,
}

/// Load `elf_bytes` into the bus, set the CPU's PC and SP, return a summary.
///
/// This function does NOT touch peripherals other than via `Bus::write_u8`.
/// The caller is responsible for having registered all relevant peripherals
/// (IRAM, DRAM, etc.) before calling.
pub fn fast_boot(
    elf_bytes: &[u8],
    bus: &mut SystemBus,
    cpu: &mut XtensaLx7,
    opts: &BootOpts,
) -> BootResult<BootSummary> {
    let elf = Elf::parse(elf_bytes).map_err(|e| BootError::ElfParse(format!("{e}")))?;

    let mut segments_loaded = 0;
    for ph in &elf.program_headers {
        // Skip BSS-only segments (p_filesz == 0); they're zero-init from
        // the bus's RAM regions. Only load segments with file content.
        if ph.p_type != PT_LOAD || ph.p_filesz == 0 {
            continue;
        }
        let vaddr = ph.p_vaddr as u32;
        let file_off = ph.p_offset as usize;
        let size = ph.p_filesz as usize;
        let end = file_off.checked_add(size).ok_or_else(|| {
            BootError::ElfParse(format!(
                "segment p_offset 0x{file_off:x} + p_filesz 0x{size:x} overflows usize"
            ))
        })?;
        let bytes = elf_bytes.get(file_off..end).ok_or_else(|| {
            BootError::ElfParse(format!(
                "segment beyond file: offset 0x{file_off:x} size 0x{size:x} file_len 0x{:x}",
                elf_bytes.len()
            ))
        })?;
        if let Some(window) = classify_xip(vaddr) {
            let (backing_opt, window_off) = match window {
                XipWindow::Icache(off) => (&opts.icache_backing, off),
                XipWindow::Dcache(off) => (&opts.dcache_backing, off),
            };
            let target_phys_off = match opts.factory_flash_base {
                Some(base) => base as usize + window_off,
                None => window_off,
            };
            if let Some(backing) = backing_opt {
                let mut buf = backing.lock().unwrap();
                let backing_end = target_phys_off + size;
                if backing_end > buf.len() {
                    return Err(BootError::SegmentOutsideMap { addr: vaddr, size });
                }
                buf[target_phys_off..backing_end].copy_from_slice(bytes);
                segments_loaded += 1;
                continue; // Skip the per-byte bus write loop below.
            }
            return Err(BootError::SegmentOutsideMap { addr: vaddr, size });
        }
        // Boot-time placement is a host write, not a CPU store: it must
        // neither be rejected by a CPU-write policy nor latch a debug watch.
        let placed: Result<(), BootError> = bus.with_debug_watch_bypass(|bus| {
            bus.with_memory_policy_bypass(|bus| {
                for (i, &b) in bytes.iter().enumerate() {
                    let addr = vaddr.wrapping_add(i as u32) as u64;
                    bus.write_u8(addr, b)
                        .map_err(|_| BootError::SegmentOutsideMap {
                            addr: addr as u32,
                            size: size - i,
                        })?;
                }
                Ok(())
            })
        });
        placed?;
        segments_loaded += 1;
    }

    if segments_loaded == 0 {
        tracing::warn!(
            "fast_boot: ELF has no loadable segments — entry 0x{:08x} will likely fault",
            elf.entry
        );
    }

    // Look up `_stack_start_cpu0`; fall back to opts.stack_top_fallback.
    let stack = elf
        .syms
        .iter()
        .find(|sym| {
            let name = elf.strtab.get_at(sym.st_name).unwrap_or("");
            name == "_stack_start_cpu0" || name == "_stack_top"
        })
        .map(|sym| sym.st_value as u32)
        .unwrap_or(opts.stack_top_fallback);

    let entry = elf.entry as u32;
    cpu.set_pc(entry);
    cpu.set_sp(stack);

    // Synthesise the PS state that real silicon's ROM bootloader leaves the
    // application in before jumping to `Reset`. On hardware, `Reset` runs
    // with PS = { WOE=1, EXCM=0, INTLEVEL=0 } (windowed ABI active, no
    // outstanding exception, all interrupts unmasked at the PS level).
    //
    // The XtensaLx7::reset default is the post-power-on state PS=0x1F
    // (EXCM=1, INTLEVEL=15) — what OpenOCD `reset halt` reports on a real
    // S3-Zero, but not what the firmware Reset routine expects. esp-hal's
    // Reset stub does not lower INTLEVEL (it relies on the ROM bootloader
    // having done so), so without this fixup `critical_section::with`
    // saves PS=0x1F on entry and restores PS=0x1F on exit, leaving all
    // interrupts permanently masked. Plan 2 hello-world (no IRQs needed)
    // was unaffected; Plan 3 blinky's SYSTIMER alarm never gets dispatched.
    //
    // INTLEVEL must be 0 for level-1 interrupts to fire; SYSTIMER_TARGET0
    // at Priority::Priority1 binds to CPU interrupt slot 1 (level 1 in our
    // IRQ_LEVELS table), so INTLEVEL=1 would mask it.
    //
    // Set WOE=1 (bit 18) → 0x4_0000.
    cpu.ps = crate::cpu::xtensa_regs::Ps::from_raw(1 << 18);

    Ok(BootSummary {
        entry,
        stack,
        segments_loaded,
    })
}

/// Switch a fast-booted core to the real window machinery and give it the
/// caller frame a ROM `callx4` would have left.
///
/// `faithful_windows` makes window overflow vector to the firmware's own
/// `_WindowOverflow{4,8,12}` handlers. Those handlers need a save chain:
/// `_WindowOverflow8` reads the caller's SP from `[a1 - 12]`, which the
/// caller's own spill wrote. A core that starts at the app entry with
/// `PS.CALLINC = 0` has no caller frame, so the first spill of the entry
/// function reads 0 there and stores to `0xffff_ffe0`.
///
/// Setting `PS.CALLINC = 1` makes the entry's `ENTRY` rotate into a new
/// window above a root frame (window 0, `a1` = the boot SP, return address
/// 0). That root frame is spilled first, by `_WindowOverflow4`, and its
/// spill writes the boot SP to `[entry_sp - 12]`, which is the chain the
/// later `_WindowOverflow8` reads. The entry function never returns, so the
/// root frame is never restored. Call it after the SP is set, on a core that
/// is about to run its app entry (`call_start_cpu0` / `call_start_cpu1`).
pub fn prime_faithful_windows(cpu: &mut XtensaLx7) {
    cpu.faithful_windows = true;
    // WOE=1, EXCM=0, INTLEVEL=0, as `fast_boot` sets, plus the call width.
    let mut ps = crate::cpu::xtensa_regs::Ps::from_raw(1 << 18);
    ps.set_callinc(1);
    cpu.ps = ps;
}

/// Seed the ESP32-S3 flash-cache MMU so `spi_flash_cache2phys` / OTA
/// `esp_ota_get_running_partition` see the factory app (flash `0x10000`).
///
/// Fast-boot skips the 2nd-stage bootloader, so `DR_REG_MMU_TABLE`
/// (`0x600C_5000`) stays invalid/zero. Firmware then does
/// `cache2phys(code)` → `SPI_FLASH_CACHE2PHYS_FAIL` → assert
/// `phys_offs != SPI_FLASH_CACHE2PHYS_FAIL` in `esp_ota_ops.c`.
///
/// Entry formula (esp-idf `mmu_ll_get_entry_id`):
///   `(vaddr & 0x01FF_FFFF) >> 16`
/// Valid entry = physical 64 KiB page number (bit 14 clear = valid).
/// Factory app0 starts at flash page 1 (`0x10000`). IROM `0x4200_0000` and
/// DROM `0x3C00_0000` share the low 25-bit window so page *P* of either
/// maps through entry *P* → phys page `1 + P`. Leave higher entries free
/// for `spi_flash_mmap` of the partition table @ `0x8000`.
pub fn seed_factory_mmu_for_cache2phys(bus: &mut SystemBus, irom_pages: u32, drom_pages: u32) {
    const MMU_TABLE: u64 = 0x600C_5000;
    const FACTORY_PAGE: u32 = 1; // flash 0x10000 / 64 KiB
    const VADDR_MASK: u32 = 0x01FF_FFFF;
    let max_entry = 512u32;
    let mut seeded = 0u32;
    for (base, pages) in [(0x4200_0000u32, irom_pages), (0x3C00_0000u32, drom_pages)] {
        for p in 0..pages {
            let vaddr = base.wrapping_add(p * 0x1_0000);
            let entry = (vaddr & VADDR_MASK) >> 16;
            if entry >= max_entry {
                continue;
            }
            let phys = FACTORY_PAGE.wrapping_add(p);
            // Host boot seed, not a CPU store: same bypass contract as
            // `fast_boot`'s segment placement.
            bus.with_debug_watch_bypass(|bus| {
                bus.with_memory_policy_bypass(|bus| {
                    let _ = bus.write_u32(MMU_TABLE + (entry as u64) * 4, phys);
                })
            });
            seeded += 1;
        }
    }
    tracing::info!(
        "esp32s3: seeded factory MMU ({seeded} entries, app0 @ flash 0x10000) for cache2phys"
    );
}

/// Seed the ROM SPI-flash chip descriptor that the boot ROM's flash-attach
/// (`esp_rom_spiflash_attach` / `esp_rom_spiflash_config_param`) normally fills
/// at reset. Fast-boot / the thunk harness skip that, so the ROM pointer
/// `rom_spiflash_legacy_data` (@ `0x3FCE_FFE4`) stays NULL and
/// `spi_flash_mmap` reads `chip.chip_size == 0`. Its flash-bounds guard
/// (`if (chip_size < src+size) return ESP_ERR_INVALID_ARG`) then rejects EVERY
/// mmap — including the partition-table mmap in `esp_partition`'s
/// `load_partitions`, which aborts with `0x102` before any UART output.
///
/// Mirrors the classic-ESP32 `g_rom_flashchip` post-BROM seed
/// (`esp32_boot_state::seed_esp32_post_brom_dram`). On the S3 ROM
/// `g_rom_flashchip` is `rom_spiflash_legacy_data->chip` (esp-idf
/// `esp32s3/rom/spi_flash.h`), so we place the `esp_rom_spiflash_chip_t`
/// (24 B: device_id, chip_size, block_size, sector_size, page_size,
/// status_mask) in the ROM-reserved DRAM page (`0x3FCEF000..0x3FCF0000`, which
/// no app section claims) and point the ROM pointer at it. `0x3FCEFF00` is
/// below the lowest ROM-BSS symbol on that page (`0x3FCEFF48`).
pub fn seed_esp32s3_rom_flashchip(bus: &mut SystemBus, flash_size: u32) {
    const ROM_SPIFLASH_LEGACY_DATA: u64 = 0x3FCE_FFE4;
    const CHIP: u32 = 0x3FCE_FF00;
    // Keep the legacy Winbond ID with the capacity reported by SPI RDID.
    let capacity =
        crate::peripherals::esp32s3::spi_mem_flash::part_capacity_byte(flash_size as usize);
    // Host boot seed, not a CPU store: bypass both gates like `fast_boot`.
    bus.with_debug_watch_bypass(|bus| {
        bus.with_memory_policy_bypass(|bus| {
            let _ = bus.write_u32(CHIP as u64, 0x40EF | (capacity << 16)); // device_id
            let _ = bus.write_u32(CHIP as u64 + 4, flash_size); // chip_size
            let _ = bus.write_u32(CHIP as u64 + 8, 64 * 1024); // block_size
            let _ = bus.write_u32(CHIP as u64 + 12, 4 * 1024); // sector_size
            let _ = bus.write_u32(CHIP as u64 + 16, 256); // page_size
            let _ = bus.write_u32(CHIP as u64 + 20, 0xFFFF); // status_mask
            let _ = bus.write_u32(ROM_SPIFLASH_LEGACY_DATA, CHIP);
        })
    });
    tracing::info!(
        "esp32s3: seeded rom_spiflash_legacy_data -> chip@{CHIP:#010x} (chip_size={flash_size:#x})"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::xtensa_lx7::XtensaLx7;
    use crate::{Bus, Cpu, Peripheral, SimResult};

    /// A minimal `Peripheral` backed by a flat byte array, used to satisfy
    /// `fast_boot`'s `bus.write_u8` calls in unit tests.
    #[derive(Debug)]
    struct RamPeripheral {
        data: std::cell::RefCell<Vec<u8>>,
    }

    impl Peripheral for RamPeripheral {
        /// Same answer as the production window this stands in for
        /// (`crate::system::xtensa::RamPeripheral`): a flat byte array with no
        /// `tick`/`tick_elapsed` override, so the walk gets the trait default
        /// and it emits nothing. Declared here too so a bus assembled from
        /// this double derives walk-deletion the same way the real one does.
        fn needs_legacy_walk(&self) -> bool {
            false
        }
        fn read(&self, offset: u64) -> SimResult<u8> {
            Ok(*self.data.borrow().get(offset as usize).unwrap_or(&0))
        }
        fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
            let mut d = self.data.borrow_mut();
            if let Some(slot) = d.get_mut(offset as usize) {
                *slot = value;
            }
            Ok(())
        }
    }

    /// Build a minimal valid Xtensa ELF in memory: one PT_LOAD segment of 4
    /// bytes at `0x4037_0000`, entry point at the same address, no symbols.
    fn build_minimal_elf() -> Vec<u8> {
        // ELF64 header (64 bytes) + 1 program header (56 bytes) + 4 bytes payload
        let mut elf = vec![0u8; 64 + 56 + 4];

        // ELF identification
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2; // EI_CLASS = ELFCLASS64
        elf[5] = 1; // EI_DATA = ELFDATA2LSB
        elf[6] = 1; // EI_VERSION = EV_CURRENT
        elf[16] = 2; // e_type = ET_EXEC
        elf[17] = 0;
        elf[18] = 94; // e_machine = EM_XTENSA (94)
        elf[19] = 0;
        // e_version (4 bytes) at 20
        elf[20] = 1;
        // e_entry (8 bytes) at 24
        elf[24..28].copy_from_slice(&0x4037_0000u32.to_le_bytes());
        // e_phoff (8 bytes) at 32
        elf[32] = 64;
        // e_ehsize at 52, e_phentsize at 54, e_phnum at 56
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());

        // Program header at offset 64
        let ph = 64;
        elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // p_type = PT_LOAD
        elf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // p_flags = R+X
        elf[ph + 8..ph + 16].copy_from_slice(&120u64.to_le_bytes()); // p_offset
        elf[ph + 16..ph + 24].copy_from_slice(&0x4037_0000u64.to_le_bytes()); // p_vaddr
        elf[ph + 24..ph + 32].copy_from_slice(&0x4037_0000u64.to_le_bytes()); // p_paddr
        elf[ph + 32..ph + 40].copy_from_slice(&4u64.to_le_bytes()); // p_filesz
        elf[ph + 40..ph + 48].copy_from_slice(&4u64.to_le_bytes()); // p_memsz

        // Payload at offset 120
        elf[120..124].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);

        elf
    }

    #[test]
    fn fast_boot_places_segment_and_sets_pc_sp() {
        let elf_bytes = build_minimal_elf();

        let mut bus = SystemBus::new();
        bus.add_peripheral(
            "iram",
            0x4037_0000,
            0x1_0000,
            None,
            Box::new(RamPeripheral {
                data: std::cell::RefCell::new(vec![0u8; 0x1_0000]),
            }),
        );

        let mut cpu = XtensaLx7::new();
        cpu.reset(&mut bus).unwrap();

        let summary = fast_boot(
            &elf_bytes,
            &mut bus,
            &mut cpu,
            &BootOpts {
                stack_top_fallback: 0x3FCD_FFF0,
                icache_backing: None,
                dcache_backing: None,
                factory_flash_base: None,
            },
        )
        .expect("fast_boot");

        assert_eq!(summary.entry, 0x4037_0000);
        assert_eq!(summary.stack, 0x3FCD_FFF0);
        assert_eq!(summary.segments_loaded, 1);

        assert_eq!(cpu.get_pc(), 0x4037_0000);
        assert_eq!(
            cpu.get_register(1),
            0x3FCD_FFF0,
            "a1 (SP) should hold the stack top"
        );
        assert_eq!(bus.read_u8(0x4037_0000).unwrap(), 0xAA);
        assert_eq!(bus.read_u8(0x4037_0003).unwrap(), 0xDD);
    }

    #[test]
    fn fast_boot_reports_segment_outside_map_when_no_peripheral_covers_vaddr() {
        // SystemBus is strict: writes to addresses outside any peripheral
        // return MemoryViolation. fast_boot maps that to SegmentOutsideMap
        // so the caller knows their peripheral map is missing a region the
        // ELF wants to load into.
        let elf_bytes = build_minimal_elf();

        let mut bus = SystemBus::new();
        // Note: no IRAM peripheral mapped at 0x4037_0000.
        let mut cpu = XtensaLx7::new();
        cpu.reset(&mut bus).unwrap();

        let res = fast_boot(
            &elf_bytes,
            &mut bus,
            &mut cpu,
            &BootOpts {
                stack_top_fallback: 0x3FCD_FFF0,
                icache_backing: None,
                dcache_backing: None,
                factory_flash_base: None,
            },
        );

        match res {
            Err(BootError::SegmentOutsideMap { addr, size }) => {
                assert_eq!(addr, 0x4037_0000);
                assert_eq!(size, 4);
            }
            other => panic!("expected SegmentOutsideMap, got {other:?}"),
        }
    }

    #[test]
    fn fast_boot_loads_xip_segment_into_backing() {
        // Build an ELF with one PT_LOAD at 0x4200_1000 (XIP window).
        let mut elf = vec![0u8; 64 + 56 + 8];
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[6] = 1;
        elf[16] = 2; // ET_EXEC
        elf[18] = 94; // EM_XTENSA
        elf[20] = 1;
        elf[24..28].copy_from_slice(&0x4200_1000u32.to_le_bytes());
        elf[32] = 64;
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());

        let ph = 64;
        elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        elf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes());
        elf[ph + 8..ph + 16].copy_from_slice(&120u64.to_le_bytes()); // p_offset
        elf[ph + 16..ph + 24].copy_from_slice(&0x4200_1000u64.to_le_bytes());
        elf[ph + 24..ph + 32].copy_from_slice(&0x4200_1000u64.to_le_bytes());
        elf[ph + 32..ph + 40].copy_from_slice(&8u64.to_le_bytes());
        elf[ph + 40..ph + 48].copy_from_slice(&8u64.to_le_bytes());

        elf[120..128].copy_from_slice(b"FLASHHHH");

        let mut bus = SystemBus::new();
        let backing = std::sync::Arc::new(std::sync::Mutex::new(vec![0u8; 4 * 1024 * 1024]));
        let mut cpu = XtensaLx7::new();
        cpu.reset(&mut bus).unwrap();

        let summary = fast_boot(
            &elf,
            &mut bus,
            &mut cpu,
            &BootOpts {
                stack_top_fallback: 0x3FCD_FFF0,
                icache_backing: Some(backing.clone()),
                dcache_backing: None,
                factory_flash_base: None,
            },
        )
        .expect("fast_boot");

        assert_eq!(summary.entry, 0x4200_1000);
        assert_eq!(summary.segments_loaded, 1);
        let buf = backing.lock().unwrap();
        assert_eq!(&buf[0x1000..0x1008], b"FLASHHHH");
    }
}
