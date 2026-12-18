// SPDX-License-Identifier: MIT
//! ESP32-S31 ELF fast boot. The second hart still enters the mask ROM.
use super::esp32s3_rom::{build_window, DramWindow};
use anyhow::{ensure, Context, Result};
use goblin::elf::Elf;
use std::path::PathBuf;

// soc/esp32s31/include/soc/soc.h and esp32s31_rev0_rom.elf (20260528).
const ROM: u32 = 0x2f80_0000;
pub const STACK_TOP: u32 = 0x2f06_8d00;
// rom_default_spiflash_legacy_data (esp_rom_spiflash_chip_t). flatten()
// rejects any ROM whose symbol differs, so install() never writes blind.
pub(crate) const SPIFLASH_LEGACY_DATA: u64 = 0x2f07_f9ac;
// The RW PT_LOAD ends at 0x2f07fc34. Non-allocated .data.interface.*
// sections (including heap and cache dispatch pointers) extend above it.
const DRAM: DramWindow = DramWindow {
    lo: STACK_TOP,
    hi: 0x2f08_0000,
};

pub(crate) fn resolve() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LABWIRED_ESP32S31_ROM") {
        return (!path.is_empty()).then(|| path.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [
        home.join(".espressif/tools/esp-rom-elfs"),
        home.join(".cache/labwired/esp-rom-elfs"),
    ]
    .into_iter()
    .map(|p| p.join("20260528/esp32s31_rev0_rom.elf"))
    .find(|p| p.is_file())
}

pub(crate) fn flatten(bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let elf = Elf::parse(bytes)?;
    ensure!(
        elf.entry == ROM as u64 && elf.header.e_machine == goblin::elf::header::EM_RISCV,
        "expected ESP32-S31 mask ROM ELF"
    );
    ensure!(
        elf.syms.iter().any(|s| {
            elf.strtab.get_at(s.st_name) == Some("rom_default_spiflash_legacy_data")
                && s.st_value == SPIFLASH_LEGACY_DATA
        }),
        "unsupported ESP32-S31 ROM build: rom_default_spiflash_legacy_data moved"
    );
    let mut rom = build_window(&elf, bytes, ROM, 320 * 1024, false, DRAM);
    let data = build_window(
        &elf,
        bytes,
        DRAM.lo,
        (DRAM.hi - DRAM.lo) as usize,
        false,
        DRAM,
    );
    // S31 normal_boot iterates triples, unlike the zero-terminated S3
    // quads. Restore their LMA bytes from the ELF's VMA sections too.
    let symbol = |name: &str| {
        elf.syms
            .iter()
            .find(|s| elf.strtab.get_at(s.st_name) == Some(name))
            .and_then(|s| s.st_value.checked_sub(ROM as u64))
            .map(|n| n as usize)
            .context("missing S31 ROM data table")
    };
    let table = rom
        .get(symbol("_data_table_start")?..symbol("_data_table_end")?)
        .context("invalid S31 ROM table")?
        .to_vec();
    ensure!(table.len() % 12 == 0, "invalid S31 ROM record");
    for r in table.chunks_exact(12) {
        let word = |i: usize| u32::from_le_bytes(r[i..i + 4].try_into().unwrap());
        let (start, end, src) = (word(0), word(4), word(8));
        if start == end {
            continue;
        }
        ensure!(
            start >= DRAM.lo && start < end && end <= DRAM.hi && src >= ROM,
            "invalid S31 copy range"
        );
        let from = &data[(start - DRAM.lo) as usize..(end - DRAM.lo) as usize];
        let off = (src - ROM) as usize;
        rom.get_mut(off..off + from.len())
            .context("invalid S31 ROM source")?
            .copy_from_slice(from);
    }
    Ok((rom, data))
}

pub fn stack_or_ram_top(chip: &labwired_config::ChipDescriptor) -> u32 {
    if chip.name.eq_ignore_ascii_case("esp32s31") {
        STACK_TOP
    } else {
        (chip.ram.base + chip.ram.size) as u32
    }
}

/// IDF maps the first 32 bytes (image and first segment headers) immediately
/// before .flash.appdesc. They live in the packaged BIN, outside the ELF.
/// Accept only a matching image and never overwrite ELF payload.
pub fn map_app_header(bus: &mut crate::bus::SystemBus, elf: &[u8], bin: &[u8]) -> Result<()> {
    let Some(page) = super::esp32c6_rom::appdesc_page_offset(elf, bus.flash.base_addr) else {
        return Ok(());
    };
    let slot = bus
        .flash
        .data
        .get_mut(page..)
        .and_then(|d| d.get_mut(..64))
        .context("invalid app descriptor page")?;
    // esp_app_format.h esp_image_header_t and esp_image_segment_header_t
    let image = bin.get(..64).context("truncated ESP app BIN")?;
    let word = |i: usize| u32::from_le_bytes(image[i..i + 4].try_into().unwrap());
    ensure!(
        image[0] == 0xe9
            && word(4) as u64 == Elf::parse(elf)?.entry
            && word(24) as u64 == bus.flash.base_addr + page as u64 + 32
            && image[32..] == slot[32..],
        "ESP app BIN does not match the ELF"
    );
    ensure!(
        slot[..32].iter().all(|b| *b == 0)
            || slot[..32].iter().all(|b| *b == 0xff)
            || slot[..32] == image[..32],
        "occupied image header slot"
    );
    slot[..32].copy_from_slice(&image[..32]);
    Ok(())
}

pub fn map_sibling_header(
    bus: &mut crate::bus::SystemBus,
    elf: &[u8],
    path: &std::path::Path,
) -> Result<()> {
    if super::esp32c6_rom::appdesc_page_offset(elf, bus.flash.base_addr).is_none() {
        return Ok(());
    }
    let path = path.with_extension("bin");
    let bin = std::fs::read(&path)
        .with_context(|| format!("read ESP app header from {}", path.display()))?;
    map_app_header(bus, elf, &bin)?;
    let table = std::fs::read(path.with_file_name("partition-table.bin"))
        .context("read sibling partition-table.bin")?;
    super::esp32s31_flash::install(bus, &bin, &table)
}
