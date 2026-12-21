// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-C3 boot-ROM provisioning for the faithful `--rom-boot` path.
//!
//! The two flat images the model loads (see `configs/chips/esp32c3.yaml`
//! memory regions `rom` / `rom_data`):
//!   * IROM (code + `.data` copy sources) 0x4000_0000..0x4006_0000 (384 KiB)
//!   * DROM (ROM constant data)           0x3FF0_0000..0x3FF2_0000 (128 KiB)
//!
//! Resolution order mirrors [`super::esp32s3_rom`]: explicit env pins
//! (`LABWIRED_ESP32C3_ROM` / `LABWIRED_ESP32C3_ROM_DATA`), then the ROM ELF
//! shipped with the user's installed toolchain (PlatformIO/ESP-IDF,
//! `esp32c3_rev3_rom.elf`), then the vendored images under
//! `crates/core/roms/esp32c3/` (embedded at build time, non-wasm only) so
//! `--rom-boot` works out of the box with no toolchain installed.
//!
//! Extraction reuses the S3 module's window builder: PT_LOAD placement, the
//! boot ROM's `.data` copy-source reconstruction against the C3 DRAM window
//! (the startup `unpackloop` at 0x40001ef8 walks 16-byte
//! {dst_start, dst_end, src, 0} records at 0x40059200), and a PROGBITS
//! overlay for sections in no PT_LOAD segment.

use super::esp32s3_rom::{build_window, DramWindow, RomImages};
use crate::Bus; // seed writes below route through the single Bus-trait accessor
use goblin::elf::Elf;
use std::path::PathBuf;

pub const IROM_BASE: u32 = 0x4000_0000;
pub const IROM_SIZE: usize = 0x6_0000; // 384 KiB
pub const DROM_BASE: u32 = 0x3FF0_0000;
pub const DROM_SIZE: usize = 0x2_0000; // 128 KiB

/// C3 DRAM: the ROM's `.data` runtime window. `.data` ends exactly at the
/// DRAM top (`ets_ops_table_ptr` @ 0x3FCD_FFFC..0x3FCE_0000).
const DRAM: DramWindow = DramWindow {
    lo: 0x3FC8_0000,
    hi: 0x3FCE_0000,
};

/// Replicate the ESP32-C3 boot ROM's reset-time `.data` initialization for the
/// fast-boot path, the RISC-V analogue of [`super::esp32s3_rom::s3_rom_data_init_writes`].
///
/// Fast-boot jumps straight into the app and skips the ROM's own startup
/// `unpackloop` (0x40001ef8), so the ROM's DRAM globals — e.g. the ROM function
/// tables esp-hal's init dispatches through (`ets_ops_table_ptr` @0x3FCDFFFC) —
/// would stay zero and a ROM call jumps through a null/garbage pointer. Walking
/// the copy table here lands the genuine values exactly as the real ROM reset
/// does (zero thunks); idempotent with `--rom-boot`, which runs the copy itself.
/// The copy-table format and IROM base match the S3, so this reuses the S3
/// walker with the C3 DRAM window.
pub fn c3_rom_data_init_writes(irom: &[u8]) -> Vec<(u32, Vec<u8>)> {
    super::esp32s3_rom::rom_data_init_writes(irom, IROM_BASE, DRAM)
}

/// Extract the IROM and DROM flat images from the genuine C3 ROM ELF bytes.
pub fn extract_rom_images(elf_bytes: &[u8]) -> Result<RomImages, String> {
    let elf = Elf::parse(elf_bytes).map_err(|e| format!("parse ROM ELF: {e}"))?;
    let mut irom = build_window(&elf, elf_bytes, IROM_BASE, IROM_SIZE, true, DRAM);
    populate_btdm_data_source(&elf, elf_bytes, &mut irom);
    let drom = build_window(&elf, elf_bytes, DROM_BASE, DROM_SIZE, false, DRAM);
    Ok(RomImages { irom, drom })
}

/// Reconstruct the load image of the BT controller's `.data_btdm`.
///
/// The boot ROM's copy table does not cover it: the ESP-IDF controller init
/// calls `btdm_controller_rom_data_init`, which does
/// `memcpy(_data_start_btdm, *(u32 *)_data_start_btdm_rom, _data_end_btdm -
/// _data_start_btdm)`. The ELF gives `.data_btdm` only at its DRAM address,
/// so without this step the source is zeros and the copy clears the section.
/// It holds `misc_msg_handler_tab` — the only handler of `MISC_FREE_EM_BUF`,
/// which the link layer sends for every acknowledged ACL packet. Zeroed, each
/// sent data packet leaks an exchange-memory buffer and logs
/// `assert ke_task.c 157, param 00000901 00000004`.
fn populate_btdm_data_source(elf: &Elf, bytes: &[u8], irom: &mut [u8]) {
    let sym = |name: &str| -> Option<u32> {
        elf.syms
            .iter()
            .find_map(|s| (elf.strtab.get_at(s.st_name) == Some(name)).then_some(s.st_value as u32))
    };
    let (Some(ptr_at), Some(start), Some(end)) = (
        sym("_data_start_btdm_rom"),
        sym("_data_start_btdm"),
        sym("_data_end_btdm"),
    ) else {
        return;
    };
    let rel = |a: u32| a.checked_sub(IROM_BASE).map(|r| r as usize);
    let Some(p) = rel(ptr_at).filter(|p| p + 4 <= irom.len()) else {
        return;
    };
    let src = u32::from_le_bytes(irom[p..p + 4].try_into().unwrap());
    let Some(src_rel) = rel(src) else { return };
    let Some(data) = elf.section_headers.iter().find_map(|sh| {
        let (off, sz) = (sh.sh_offset as usize, sh.sh_size as usize);
        (sh.sh_addr as u32 == start && sh.sh_size != 0 && off + sz <= bytes.len())
            .then(|| &bytes[off..off + sz])
    }) else {
        return;
    };
    let n = data.len().min(end.saturating_sub(start) as usize);
    if src_rel + n > irom.len() || irom[src_rel..src_rel + n].iter().any(|b| *b != 0) {
        return;
    }
    irom[src_rel..src_rel + n].copy_from_slice(&data[..n]);
}

/// Resolve the C3 ROM images for the faithful path, or `None` when nothing
/// resolves (native builds always resolve via the vendored images).
///
/// Order:
///   1. Explicit pre-extracted `LABWIRED_ESP32C3_ROM`/`_ROM_DATA` bins —
///      the same env pins `from_config` honors for the chip's rom regions.
///   2. Discover the toolchain ROM ELF, extract (cached by content hash).
///   3. Vendored images embedded at build time (non-wasm only).
///
/// Images a host registered with [`register_rom_images`] win over all of
/// these: the browser has no filesystem and no vendored copy, so the page
/// fetches the ROM and hands it over before building a world.
pub fn provision_rom_images() -> Option<RomImages> {
    if let Some(images) = registered_rom_images() {
        return Some(images);
    }
    if let (Ok(rp), Ok(dp)) = (
        std::env::var("LABWIRED_ESP32C3_ROM"),
        std::env::var("LABWIRED_ESP32C3_ROM_DATA"),
    ) {
        if let (Ok(irom), Ok(drom)) = (std::fs::read(&rp), std::fs::read(&dp)) {
            return Some(RomImages { irom, drom });
        }
    }

    if let Some(elf_path) = discover_rom_elf() {
        if let Ok(elf_bytes) = std::fs::read(&elf_path) {
            let key = fnv1a_64(&elf_bytes);
            let dir = cache_dir();
            let irom_path = dir.join(format!("esp32c3_irom_v2_{key:016x}.bin"));
            let drom_path = dir.join(format!("esp32c3_drom_v2_{key:016x}.bin"));

            if let (Ok(irom), Ok(drom)) = (std::fs::read(&irom_path), std::fs::read(&drom_path)) {
                if irom.len() == IROM_SIZE && drom.len() == DROM_SIZE {
                    return Some(RomImages { irom, drom });
                }
            }

            if let Ok(images) = extract_rom_images(&elf_bytes) {
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(&irom_path, &images.irom);
                let _ = std::fs::write(&drom_path, &images.drom);
                return Some(images);
            }
        }
    }

    vendored_rom_images()
}

#[cfg(not(target_arch = "wasm32"))]
fn vendored_rom_images() -> Option<RomImages> {
    static VENDORED_IROM: &[u8] = include_bytes!("../../roms/esp32c3/esp32c3_rom.bin");
    static VENDORED_DROM: &[u8] = include_bytes!("../../roms/esp32c3/esp32c3_drom.bin");
    debug_assert_eq!(VENDORED_IROM.len(), IROM_SIZE);
    debug_assert_eq!(VENDORED_DROM.len(), DROM_SIZE);
    Some(RomImages {
        irom: VENDORED_IROM.to_vec(),
        drom: VENDORED_DROM.to_vec(),
    })
}

#[cfg(target_arch = "wasm32")]
fn vendored_rom_images() -> Option<RomImages> {
    None
}

/// Registered (IROM, DROM) bytes.
type RomSlot = std::sync::Mutex<Option<(Vec<u8>, Vec<u8>)>>;

fn registered_slot() -> &'static RomSlot {
    static SLOT: std::sync::OnceLock<RomSlot> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::Mutex::new(None))
}

/// Register the C3 ROM images for this process (the browser's `WasmWorld`
/// path: a world builds its C3 nodes through [`provision_rom_images`]).
pub fn register_rom_images(irom: Vec<u8>, drom: Vec<u8>) -> Result<(), String> {
    if irom.len() != IROM_SIZE || drom.len() != DROM_SIZE {
        return Err(format!(
            "ESP32-C3 ROM images must be {IROM_SIZE} + {DROM_SIZE} bytes, got {} + {}",
            irom.len(),
            drom.len()
        ));
    }
    if let Ok(mut slot) = registered_slot().lock() {
        *slot = Some((irom, drom));
    }
    Ok(())
}

fn registered_rom_images() -> Option<RomImages> {
    let slot = registered_slot().lock().ok()?;
    slot.as_ref().map(|(irom, drom)| RomImages {
        irom: irom.clone(),
        drom: drom.clone(),
    })
}

/// Cache directory for extracted ROM images (`$XDG_CACHE_HOME` or `~/.cache`).
fn cache_dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(x).join("labwired/esp32c3-rom");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".cache/labwired/esp32c3-rom");
    }
    std::env::temp_dir().join("labwired-esp32c3-rom")
}

/// FNV-1a 64-bit hash (no extra deps; stable cache key across runs).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Locate the genuine ESP32-C3 ROM ELF in the user's installed toolchain.
///
/// Preference order:
///   1. `LABWIRED_ESP32C3_ROM_ELF` env var (explicit path).
///   2. PlatformIO (`packages/` and `tools/` layouts): `esp32c3_rev3_rom.elf`.
///   3. ESP-IDF: `~/.espressif/tools/esp-rom-elfs/<ver>/esp32c3_rev3_rom.elf`.
pub(crate) fn discover_rom_elf() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("LABWIRED_ESP32C3_ROM_ELF") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var("HOME").ok()?;

    for layout in ["packages", "tools"] {
        let pio = PathBuf::from(format!(
            "{home}/.platformio/{layout}/tool-esp-rom-elfs/esp32c3_rev3_rom.elf"
        ));
        if pio.is_file() {
            return Some(pio);
        }
    }

    // ESP-IDF nests the elfs under a version directory; scan one level.
    let idf_root = PathBuf::from(format!("{home}/.espressif/tools/esp-rom-elfs"));
    if let Ok(entries) = std::fs::read_dir(&idf_root) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("esp32c3_rev3_rom.elf");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Options for [`build_rom_boot_machine`].
#[derive(Default)]
pub struct RomBootOpts {
    /// Pin this die's factory eFuse MAC — the base address `esp_read_mac`
    /// derives the WiFi station MAC and the BLE device address from.
    ///
    /// `None` mints a NEW die: [`next_factory_efuse_mac`] hands out an address
    /// no other die in this process has, which is what a chip on a lab bench
    /// has and what two MCUs in one lab need in order to tell each other apart.
    /// Pin a value when two runs must be the *same* die — an engine
    /// differential comparing two builds, or a capture that has to reproduce.
    ///
    /// [`next_factory_efuse_mac`]: crate::system::efuse::next_factory_efuse_mac
    pub pinned_efuse_mac: Option<[u8; 6]>,
    /// If set, USB-Serial-JTAG console bytes are mirrored into this sink (the
    /// browser widget's Serial tab). Native leaves it `None` — the same
    /// console bytes already reach stdout via UART0, and a second echo here
    /// would double every character.
    pub usb_serial_sink: Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>>,
}

/// Assemble the faithful ESP32-C3 ROM-boot machine from a prepared bus (whose
/// `rom`/`rom_data` regions already hold the genuine boot ROM images) and a
/// flash-image byte vector (`bootloader@0x0 + partition-table@0x8000 +
/// app@0x10000`).
///
/// This is the shared core of the native CLI `--rom-boot` path and the wasm
/// browser rom-boot path: it wires SPIMEM0/1 flash controllers, the flash-cache
/// MMU + two FlashXip windows, the EXTMEM cache, the USB-Serial-JTAG console,
/// and the SHA/RNG/SARADC/SYSTIMER/RTC/ana-I²C models the real mask ROM and
/// 2nd-stage bootloader drive — then resets to the BROM vector `0x4000_0000`
/// so the genuine ROM runs from reset through `app_main()`. Zero thunks.
///
/// Callers own image provisioning: the native CLI resolves the ROM (env pins /
/// toolchain ELF / vendored) and reads the flash file; the browser fetches the
/// two ROM bins and the merged flash image and passes them in. This function is
/// pure (no env / filesystem access), so it compiles and runs on wasm.
///
/// `wrap` bridges the CPU type the two callers need from the same wiring: the
/// native CLI keeps the concrete `RiscV` (`|c| c`), while the wasm
/// `WasmSimulator` needs a `Machine<Box<dyn Cpu>>` (`|c| Box::new(c)`). The
/// `RiscV`-specific setup (reset vector, `mtimecmp`) runs before `wrap`, so the
/// boxed and unboxed machines are byte-for-byte identical.
pub fn build_rom_boot_machine<C: crate::Cpu, F: FnOnce(crate::cpu::RiscV) -> C>(
    mut bus: crate::bus::SystemBus,
    flash_bytes: Vec<u8>,
    opts: RomBootOpts,
    wrap: F,
) -> crate::Machine<C> {
    use crate::Cpu as _;
    use std::sync::{Arc, Mutex};

    // The image file ends at its last written partition, but the part is the
    // chip's whole flash. Pad with erased cells so firmware can program and
    // read back data partitions past the image end (stock MicroPython formats
    // its VFS there; writes beyond the image used to be dropped, OSError 28).
    let mut flash_bytes = flash_bytes;
    let part_len = bus.flash.data.len();
    if flash_bytes.len() < part_len {
        flash_bytes.resize(part_len, 0xFF);
    }
    let backing = Arc::new(Mutex::new(flash_bytes));
    // Route reads through peripherals first: the fast path checks the
    // chip's `flash`/`drom` memory-regions (zero-filled in rom-boot) before
    // peripherals, which would shadow the FlashXip windows we install at the
    // same XIP addresses. Disabling it lets the MMU-translating FlashXip
    // serve 0x4200_0000 / 0x3C00_0000 from the real flash image.
    bus.config.optimized_bus_access = false;
    // SPIMEM1 flash-command controller (0x6000_2000) backed by the real
    // image, overriding the declarative stub — a narrower, later-registered
    // window wins, so the BROM's READ/RDID/RDSR commands return real bytes.
    // The C3's SPI1 shares the S3's SPIMEM register layout, so the S3 model
    // drops in unchanged.
    bus.add_peripheral(
        "spimem1_flash",
        0x6000_2000,
        0x100,
        None,
        Box::new(crate::peripherals::esp32s3::spi_mem_flash::SpiMemFlash::new(backing.clone())),
    );
    // SPIMEM0 (0x6000_3000) — the cache's auto-fetch MSPI controller. Back
    // it with the same flash image too, in case the BROM's bootloader load
    // path issues commands here rather than on SPIMEM1.
    bus.add_peripheral(
        "spimem0_flash",
        0x6000_3000,
        0x100,
        None,
        Box::new(crate::peripherals::esp32s3::spi_mem_flash::SpiMemFlash::new(backing.clone())),
    );
    // Flash cache MMU: the 2nd-stage bootloader programs the virtual→flash
    // page table at 0x600C_5000, then runs the app from the XIP windows
    // (IROM 0x4200_0000, DROM 0x3C00_0000). Model the real MMU table shared
    // with two FlashXip windows that translate through it (C3 entry format:
    // invalid=BIT(8), 0xFF page field, 8 MiB span) over the flash image —
    // so the app executes from flash exactly like silicon.
    use crate::peripherals::esp32s3::flash_xip::{
        new_mmu_table, Esp32s3MmuTable, FlashXipPeripheral, MMU_FMT_C3,
    };
    let mmu_table = new_mmu_table();
    bus.add_peripheral(
        "mmu_table",
        0x600C_5000,
        0x800,
        None,
        Box::new(Esp32s3MmuTable::new(mmu_table.clone())),
    );
    // EXTMEM cache controller (0x600C_4000): auto-completes the cache
    // invalidate/sync launch→done handshake the ROM busy-polls (offset 0x28,
    // launch bit0 / done bit1). Overrides the declarative stub, which never
    // asserts done and spins Cache_Invalidate_ICache_Items forever.
    bus.add_peripheral(
        "extmem_cache",
        0x600C_4000,
        0x400,
        None,
        Box::new(crate::peripherals::esp32c3::cache::Esp32c3Cache::new()),
    );
    // Analog I²C master / ANA_CONFIG block (0x6000_E000, DR_REG_I2C_ANA_MST_BASE):
    // rom_i2c_writeReg drives it (read-modify-write of ANA_CONFIG regs) during
    // PHY/clock bring-up; the libphy full RF calibration also touches regs up
    // past 0x6000_E130, so the window spans 0x400. The model reports the
    // master FSM status (0x50 bits[26:24]=7, idle/done) so the ROM's
    // transaction busy-poll exits; all other regs are register-backed.
    bus.add_peripheral(
        "rtc_i2c_ana",
        0x6000_E000,
        0x400,
        None,
        Box::new(crate::peripherals::esp32c3::ana_i2c::Esp32c3AnaI2c::new()),
    );
    // USB-Serial-JTAG (0x6004_3000): the BROM's console prints to BOTH UART0
    // and the USB CDC port — `usb_uart_tx_one_char` busy-polls EP1_CONF
    // (offset 0x04) for SERIAL_IN_EP_DATA_FREE. The declarative usb_device
    // stub reads 0 there, wedging boot_prepare's very first ets_printf line
    // (observed: banner, then a uart/usb tx ping-pong, then ret-to-0).
    //
    // The C3 and S3 blocks are the same IP and their register maps are
    // byte-identical, so ONE behavioural model serves both — but the matrix
    // source id is NOT shared (C3 = 26, S3 = 96), so the chip must be named
    // rather than defaulted. `new_esp32c3()` is what lets an interrupt-driven
    // HWCDC build (`ARDUINO_USB_CDC_ON_BOOT=1`, the ESP32-C3 SuperMini's real
    // configuration) actually take its ISR; see the model's module docs.
    //
    // Native leaves the sink `None` (the same console bytes reach stdout via
    // UART0; a second echo doubles every character); the browser widget passes
    // a sink so its Serial tab shows esp-hal / jtag-serial output.
    let mut usb_serial = crate::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag::new_esp32c3();
    usb_serial.set_sink(opts.usb_serial_sink.clone(), false);
    bus.add_peripheral(
        "usb_serial_jtag",
        0x6004_3000,
        0x100,
        None,
        Box::new(usb_serial),
    );
    // FE/PHY register block (0x6001_1000): libphy's set_rx_gain_table also
    // writes gain/FE config into the gap between uart1 (0x6001_0000) and
    // i2c0 (0x6001_3000). Register-backed storage for those RF tables.
    bus.add_peripheral(
        "wifi_fe",
        0x6001_1000,
        0x2000,
        None,
        Box::new(crate::peripherals::esp32c3::reg_block::Esp32c3RegBlock::new(0x2000)),
    );
    // Baseband/RF register block (0x6001_C000): libphy writes the RX gain
    // table and other BB/RF config here (set_rx_gain_table). Unmapped, the
    // gain-table store faults. Register-backed window up to the declarative
    // peripheral at 0x6001_CC00. (RF air-gap: storage is enough — there's
    // no real RF that would act on these values.)
    bus.add_peripheral(
        "wifi_bb",
        0x6001_C000,
        0xC00,
        None,
        Box::new(crate::peripherals::esp32c3::reg_block::Esp32c3RegBlock::new(0xC00)),
    );
    // Radio front-end PLL-lock status (RADIO_FE 0x6000_6000 + 0x174, bit16):
    // the libphy pll_cal launches the BBPLL/RF PLL then busy-polls this bit
    // for lock; without real RF it never sets and pll_cal spins/retries
    // ("pll_cal exceeds 2ms!!!"). Force-assert it (RF air-gap cut) over just
    // that one word, leaving the declarative radio_fe descriptors intact.
    bus.add_peripheral(
        "radio_fe_pll_lock",
        0x6000_6174,
        0x4,
        None,
        Box::new(
            crate::peripherals::esp32c3::forced_status::Esp32c3ForcedStatus::new(
                0x4,
                vec![(0x0, 1 << 16)],
            ),
        ),
    );
    // WiFi MAC (WIFI_MAC 0x6003_3000, 12 KiB) — behavioral model for the
    // MAC <-> SimNet bridge: register-backed bring-up, MAC-ready bit (0xD14
    // b0, polled by hal_init), RX descriptor-ring DMA + RX-frame injection,
    // and MAC interrupt (matrix source 0) on RX-done. Overrides the
    // declarative wifi_mac window. See docs/esp32c3_wifi_mac_bridge.md.
    bus.add_peripheral(
        "wifi_mac",
        0x6003_3000,
        0x3000,
        None,
        Box::new(crate::peripherals::esp32c3::wifi_mac::Esp32c3WifiMac::new()),
    );
    // Hardware RNG data register (WDEV_RND_REG, 0x6002_60B0): yields a fresh
    // word per read. bootloader_fill_random XORs successive reads and
    // process_segments refills ram_obfs_value until non-zero — a constant
    // RNG gives 0 and spins forever. Override the SYSCON stub at this word.
    bus.add_peripheral(
        "wdev_rnd",
        0x6002_60B0,
        0x4,
        None,
        Box::new(crate::peripherals::esp32c3::rng::Esp32c3Rng::new()),
    );
    // SHA accelerator (0x6003_B000): the 2nd-stage bootloader verifies the
    // app image's appended SHA-256 with it; an unmodelled (zero) digest
    // makes it reject the image. Real SHA-256 block compression here.
    // Restore resolves by name. Replace the YAML stub so it cannot receive
    // the accelerator's snapshot while MMIO reaches a different device.
    bus.replace_or_add_peripheral(
        "sha",
        0x6003_B000,
        0x100,
        None,
        Box::new(crate::peripherals::esp32c3::sha::Esp32c3Sha::new()),
    );
    bus.add_peripheral(
        "flash_irom_xip",
        0x4200_0000,
        0x80_0000, // 8 MiB I-cache window
        None,
        Box::new(FlashXipPeripheral::new_mmu_fmt(
            backing.clone(),
            0x4200_0000,
            mmu_table.clone(),
            MMU_FMT_C3,
        )),
    );
    bus.add_peripheral(
        "flash_drom_xip",
        0x3C00_0000,
        0x80_0000, // 8 MiB D-cache window
        None,
        Box::new(FlashXipPeripheral::new_mmu_fmt(
            backing.clone(),
            0x3C00_0000,
            mmu_table.clone(),
            MMU_FMT_C3,
        )),
    );
    // SAR ADC (APB_SARADC, 0x6004_0000): use the ONE behavioral controller
    // for both ROM/IDF calibration and application one-shot reads. The old
    // calibration-only replacement always returned mid-scale and silently
    // discarded levels attached by GP2Y/pot/NTC models, so real firmware's
    // analogRead() could never observe a live stimulus after ROM boot.
    if bus.find_peripheral_index_by_name("apb_saradc").is_none() {
        bus.add_peripheral(
            "apb_saradc",
            0x6004_0000,
            0x100,
            None,
            Box::new(crate::peripherals::esp32c3::apb_saradc::Esp32c3ApbSarAdc::default()),
        );
    }
    // SYSTIMER (0x6002_3000): the 16 MHz free-running counter behind
    // esp_timer and the FreeRTOS tick. systimer_hal_get_counter_value sets
    // UNITx_OP bit30 (UPDATE) then polls bit29 (VALUE_VALID) before reading
    // the snapshot; the declarative stub never asserts VALUE_VALID, so the
    // counter read spins forever right after heap_init. The C3 SYSTIMER is
    // the same IP as the S3 (identical register layout), so the S3 model
    // drops in: it asserts VALUE_VALID, advances the counter, and supports
    // the alarm/IRQ path FreeRTOS needs. Clocked relative to the 160 MHz
    // CPU (10 CPU cycles per 16 MHz tick).
    //
    // The chip YAML already declares this model (`esp32c3_systimer`), so this
    // replaces that entry in place rather than stacking a second "systimer"
    // that name lookups would miss.
    bus.replace_or_add_peripheral(
        "systimer",
        0x6002_3000,
        0x100,
        None,
        // C3 SYSTIMER_TARGET0 routes through the interrupt matrix on source
        // 37 (TARGET1/2 at 38/39), unlike the S3's 57; the FreeRTOS tick
        // alarm fires on that source.
        //
        // Walk-free (C3 SYSTIMER batch): scheduler mode. The free-running
        // counter advances lazily (write-path `sync_to` + the OP-update snapshot
        // pulling the bus-published `CycleClock`, both to the batch-start
        // cycle), and alarms fire as scheduled events at their exact expiry
        // cycle, delivered through the C3 interrupt matrix by
        // `apply_event_result`'s C3 routing arm. This un-pins SYSTIMER from the
        // per-cycle walk; delivery stays cycle-identical to the legacy walk at
        // a given tick interval (differential-gated).
        Box::new(crate::peripherals::esp32s3::systimer::Systimer::new_with_source(160_000_000, 37)),
    );
    // RTC_CNTL main timer (0x6000_8000): the free-running slow-clock counter
    // the IDF reads via rtc_time_get (set TIME_UPDATE @0x0C bit31 to latch,
    // read TIME0 @0x10 / TIME1 @0x14). A frozen counter makes every
    // RTC-deadline wait spin forever — most notably calibrate_ocode, which
    // polls a regi2c comparator that never settles without real RF and
    // relies on a ~10 ms RTC timeout to give up and continue. A real
    // advancing timer lets that loop (and other RTC delays) reach the
    // timeout exactly as silicon does. Overrides the declarative RTC_CNTL
    // stub for this window; non-timer regs stay register-backed so the
    // reset-cause seed at 0x38 below still reads back.
    bus.add_peripheral(
        "rtc_cntl_timer",
        0x6000_8000,
        0x100,
        None,
        Box::new(crate::peripherals::esp32c3::rtc_timer::Esp32c3RtcTimer::new()),
    );
    // Seed the power-on hardware reset state the BROM reads to decide it's a
    // normal flash boot (silicon has this at reset; the sim starts zeroed):
    //   * RTC_CNTL reset-cause (0x6000_8038, bits[5:0]) = 1 (POWERON_RESET).
    //     rtc_get_reset_reason returns this; BROM main treats reset_reason 0
    //     as an error and bails (ret to 0) — 1 lets it continue to flash.
    //   * GPIO_STRAP (0x6000_4038) bit3 = SPI fast-flash-boot (matches the
    //     Xtensa rom-boot strap).
    let _ = bus.write_u32(0x6000_8038, 0x0000_0001);
    let _ = bus.write_u32(0x6000_4038, 0x0000_0008);
    //   * eFuse wafer version (EFUSE_RD_MAC_SPI_SYS_3 @ 0x6000_8850,
    //     WAFER_VERSION_MINOR_LO bits[20:18]) = 4 → chip rev v0.4. The real
    //     C3 is v0.4; without it eFuse reads v0.0 and the 2nd-stage
    //     bootloader rejects the app ("requires chip rev >= v0.3").
    let _ = bus.write_u32(0x6000_8850, 0x0010_0000);
    // Enable C3 RISC-V interrupt routing: the bus routes asserted peripheral
    // sources + the SYSTEM FROM_CPU IPI registers through the INTERRUPT_CORE0
    // matrix into the CPU's external interrupt lines. FreeRTOS's first
    // context switch (vPortYield → FROM_CPU SW interrupt) depends on this.
    bus.irq_fabric.esp32c3.routing = true;
    // Re-derive walk-deletion over the COMPLETE rom-boot bus. `from_config`
    // computed `legacy_walk_disabled` from the chip-yaml peripheral set alone,
    // BEFORE the rom-boot path appended its real walk workers above (notably the
    // walk-pinning `wifi_mac`, plus the behavioral rtc_cntl_timer/systimer). Once
    // every chip-yaml peripheral is scheduler-migrated (the LEDC timer port
    // emptied the last chip-yaml pinner), that early derivation would read
    // walk-DELETED and leave the per-cycle walk globally skipped — starving
    // wifi_mac's tick(). Recomputing here over the full set restores the correct
    // value (wifi_mac pins → walk enabled → interval 1), keeping the rom-boot
    // behavior byte-identical to before the migration.
    #[cfg(feature = "event-scheduler")]
    {
        bus.recompute_walk_deletable();
    }
    // Every die has a factory MAC. There is no such thing as a shipped ESP32
    // whose eFuse base MAC reads zero, and a zero one is not neutral: it makes
    // two instances in one lab indistinguishable to every stack that derives an
    // address from it (BLE especially, where "is this advert mine?" is the only
    // way a connectionless protocol can work). So a die always gets one — the
    // caller's, or a fresh identity from the process-wide fab.
    {
        let mac = opts
            .pinned_efuse_mac
            .unwrap_or_else(crate::system::efuse::next_factory_efuse_mac);
        let lo =
            mac[5] as u32 | (mac[4] as u32) << 8 | (mac[3] as u32) << 16 | (mac[2] as u32) << 24;
        let hi = mac[1] as u32 | (mac[0] as u32) << 8;
        let _ = bus.write_u32(0x6000_8844, lo);
        let _ = bus.write_u32(0x6000_8848, hi);
    }
    let mut cpu = crate::system::riscv::configure_riscv(&mut bus);
    cpu.set_pc(0x4000_0000);
    // Disable the internal CLINT timer: the C3 has no standard MTIP — its
    // 31 interrupt lines (incl. line 7) are ESP matrix lines, so a
    // self-pending MTIP would collide. mtimecmp=MAX keeps mip bit7 clear.
    cpu.mtimecmp = u64::MAX;
    let mut machine = crate::Machine::new(wrap(cpu), bus);
    // ROM-boot firmware is interrupt-driven (FreeRTOS tick via the interrupt
    // matrix). Instruction batching freezes peripherals — and interrupt
    // delivery — across each 10k-step batch, so the scheduler never runs and
    // the app spins in vPortEnterCritical forever. Cycle-accurate stepping is
    // required for correctness here, exactly like the cycle-tight GPIO-timing
    // devices the test loop already exempts.
    machine.config.batch_mode_enabled = false;
    machine
}

/// Inject the C3 boot ROM images into the bus's zero-filled `rom` / `rom_data`
/// memory regions (IROM `0x4000_0000`, DROM `0x3FF0_0000`), matching how the
/// native `--rom-boot` path fills them from env pins or the vendored images.
/// Returns `true` if the IROM region was populated (i.e. the real ROM is
/// present and rom-boot can proceed). Shared by the native CLI and the wasm
/// browser path so both provision the ROM identically.
pub fn inject_rom_regions(bus: &mut crate::bus::SystemBus, images: &RomImages) -> bool {
    let mut irom_present = false;
    let mut drom_present = false;
    for mem in bus.extra_mem.iter_mut() {
        let src = if mem.base_addr == IROM_BASE as u64 {
            irom_present = true;
            &images.irom
        } else if mem.base_addr == DROM_BASE as u64 {
            drom_present = true;
            &images.drom
        } else {
            continue;
        };
        let n = src.len().min(mem.data.len());
        mem.data[..n].copy_from_slice(&src[..n]);
    }
    // The chip YAML declares these windows with `image_env`, and
    // SystemBus::from_config drops any image_env region whose dump did not
    // load — always the case in wasm, where no env/filesystem exists and the
    // ROM arrives as a caller-supplied blob instead. Materialize the missing
    // windows from the blobs so the browser boot paths never depend on the
    // filesystem load having succeeded. Native runs with the dumps on disk
    // hit the loop above and are unchanged.
    if !irom_present && !images.irom.is_empty() {
        let mut mem = crate::memory::LinearMemory::new(IROM_SIZE, IROM_BASE as u64);
        let n = images.irom.len().min(mem.data.len());
        mem.data[..n].copy_from_slice(&images.irom[..n]);
        bus.extra_mem.push(mem);
        irom_present = true;
    }
    if !drom_present && !images.drom.is_empty() {
        let mut mem = crate::memory::LinearMemory::new(DROM_SIZE, DROM_BASE as u64);
        let n = images.drom.len().min(mem.data.len());
        mem.data[..n].copy_from_slice(&images.drom[..n]);
        bus.extra_mem.push(mem);
    }
    irom_present
}

/// `g_uart_print`: the ROM's "print to UART" flag (DRAM, beside
/// `g_usb_print` @ 0x3FCD_FFD0).
pub const G_UART_PRINT: u32 = 0x3FCD_FFD1;

/// Set the ROM console flag the C3 boot ROM sets before it runs the app.
///
/// ROM `uart_tx_one_char` (0x4000_0068 -> 0x4004_C3EC) returns without a
/// write while `g_uart_print` is zero. The ROM's print init (0x4004_C39C)
/// sets it to 1 when the GPIO8 strap selects UART download printing, or
/// when the eFuse print control allows it, which is the default. It is not
/// in the ROM's `.data` image, so the replay of [`c3_rom_data_init_writes`]
/// leaves it zero and every esp-println `uart` byte is dropped.
///
/// `g_usb_print` stays zero. On silicon the same init also sets it with the
/// default eFuses, but a fast boot captures UART0 and USB-Serial-JTAG into
/// one console, so a second ROM channel would print every byte twice.
///
/// Call it after the `.data` replay, which covers this word.
pub fn seed_rom_console(bus: &mut crate::bus::SystemBus) {
    // A host boot write, like the `.data` replay: not a CPU store.
    bus.with_debug_watch_bypass(|bus| {
        bus.with_memory_policy_bypass(|bus| {
            let _ = bus.write_u8(u64::from(G_UART_PRINT), 1);
        })
    });
}

/// `mstatus.MIE`.
const MSTATUS_MIE: u32 = 1 << 3;

/// Give the app the CPU state the C3 ROM and 2nd-stage bootloader hand over
/// on a fast boot (the C2 twin is `esp32c2_rom::prepare_fast_boot_cpu`).
///
/// * `mstatus.MIE` set. The ROM enables interrupts through `ets_intr_unlock`
///   (jump table 0x4000_05FC -> 0x4004_7A42, `csrrsi a5, mstatus, 8` at
///   0x4004_7A52), and esp-hal 1.2 never sets MIE from zero: its critical
///   sections only restore the previous state. With MIE clear no esp-hal
///   `#[handler]` runs and no Embassy task wakes.
/// * `mtimecmp` parked. The C3 has no CLINT timer; line 7 is a matrix line,
///   so the model's default `mtimecmp = 0` must not pend MTIP.
pub fn prepare_fast_boot_cpu(cpu: &mut crate::cpu::RiscV) {
    cpu.mstatus |= MSTATUS_MIE;
    cpu.mtimecmp = u64::MAX;
}

/// Make a C3 bus ready for a bare-ELF **fast boot** with the real mask ROM
/// behind it: the one sequence the single-chip engine (`system::builder`) and a
/// world node (`system::node`) both run, so the two cannot drift.
///
///  1. the IROM / DROM images go into their windows ([`inject_rom_regions`]);
///  2. the ROM's reset-time `.data` copy is replayed
///     ([`c3_rom_data_init_writes`]) — fast boot skips the ROM's own
///     `unpackloop`, and without the copy every ROM function table esp-hal
///     dispatches through reads zero, and the ROM console flag is set
///     ([`seed_rom_console`]);
///  3. the analog I²C master / ANA_CONFIG block (0x6000_E000) is added — with
///     the real ROM present, esp-hal's PLL bring-up runs the genuine
///     `rom_i2c_*Reg` helpers against it, and it is not in the chip YAML;
///  4. the behavioural USB-Serial-JTAG console replaces the YAML's register
///     stub at 0x6004_3000 — esp-println's `jtag-serial` prints there, and
///     the stub never drains a byte;
///  5. interrupts route through the `INTERRUPT_CORE0` matrix, as the CLI's
///     C3 fast boot already arms them. The caller also runs
///     [`prepare_fast_boot_cpu`] on the CPU.
///
/// Returns `false` (and changes nothing beyond the windows) when the IROM image
/// is empty, i.e. there is no ROM to boot against.
pub fn install_fast_boot_rom(bus: &mut crate::bus::SystemBus, images: &RomImages) -> bool {
    if images.irom.is_empty() || !inject_rom_regions(bus, images) {
        return false;
    }
    // Host boot replay of the ROM's `.data` copy, not a CPU store: bypass
    // the CPU-write policy gate and debug-watch latching (see
    // `Machine::load_firmware`).
    bus.with_debug_watch_bypass(|bus| {
        bus.with_memory_policy_bypass(|bus| {
            for (dst, bytes) in c3_rom_data_init_writes(&images.irom) {
                for (i, b) in bytes.iter().enumerate() {
                    let _ = bus.write_u8(dst as u64 + i as u64, *b);
                }
            }
        })
    });
    seed_rom_console(bus);
    bus.add_peripheral(
        "rtc_i2c_ana",
        0x6000_E000,
        0x400,
        None,
        Box::new(crate::peripherals::esp32c3::ana_i2c::Esp32c3AnaI2c::new()),
    );
    // `new_esp32c3()`, not `new()`: the latter leaves irq_source None, so the
    // CDC interrupt never reaches the matrix. A narrower, later-registered
    // window overrides the declarative stub.
    bus.add_peripheral(
        crate::console::USB_SERIAL_JTAG,
        0x6004_3000,
        0x100,
        None,
        Box::new(crate::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag::new_esp32c3()),
    );
    bus.irq_fabric.esp32c3.routing = true;
    bus.refresh_peripheral_index();
    // Peripherals added after bus assembly change the input to
    // `derive_walk_deletable`; re-derive rather than rely on these models
    // happening to be inert.
    bus.recompute_walk_deletable();
    true
}

/// The C3 mask ROM a node or machine should boot against: the caller's named
/// blobs (`esp32c3_irom` / `esp32c3_drom`, the browser's names) when supplied,
/// else [`provision_rom_images`] (a registered image, env pins, the installed
/// toolchain, or — native only — the vendored copy).
pub fn rom_images_from_blobs_or_provisioned(
    blobs: &std::collections::HashMap<String, Vec<u8>>,
) -> Option<RomImages> {
    match (blobs.get("esp32c3_irom"), blobs.get("esp32c3_drom")) {
        (Some(irom), Some(drom)) => Some(RomImages {
            irom: irom.clone(),
            drom: drom.clone(),
        }),
        _ => provision_rom_images(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c3_bus() -> crate::bus::SystemBus {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let chip =
            labwired_config::ChipDescriptor::from_file(root.join("configs/chips/esp32c3.yaml"))
                .expect("load esp32c3.yaml");
        crate::bus::SystemBus::from_config(&chip, &labwired_config::SystemManifest::default())
            .expect("C3 bus")
    }

    #[test]
    fn rom_boot_snapshot_resumes_sha_mid_block() {
        const SHA: u64 = 0x6003_b000;
        let fresh = || build_rom_boot_machine(c3_bus(), vec![], RomBootOpts::default(), |cpu| cpu);
        let mut source = fresh();
        source.bus.write_u32(SHA, 2).unwrap();
        source.bus.write_u32(SHA + 0x10, 1).unwrap(); // START a zero block
        source.bus.write_u32(SHA + 0x80, 0x1234_5678).unwrap();
        let mut snap = source.take_runtime_snapshot().unwrap();
        let mut resumed = fresh();
        resumed.apply_runtime_snapshot(&snap).unwrap();
        assert_eq!(resumed.bus.read_u32(SHA).unwrap(), 2);
        for machine in [&mut source, &mut resumed] {
            machine.bus.write_u32(SHA + 0xbc, 0x0102_0304).unwrap();
            machine.bus.write_u32(SHA + 0x14, 1).unwrap(); // CONTINUE
        }
        for word in 0..8 {
            let addr = SHA + 0x40 + word * 4;
            assert_eq!(
                source.bus.read_u32(addr).unwrap(),
                resumed.bus.read_u32(addr).unwrap()
            );
        }

        // Old captures included a declarative stub and an empty accelerator.
        snap.peripherals.push(("sha".into(), vec![]));
        assert!(resumed.apply_runtime_snapshot(&snap).is_err());
        snap.peripherals.retain(|(name, _)| name != "sha");
        assert!(resumed.apply_runtime_snapshot(&snap).is_err());
    }

    /// The `.data` replay alone leaves `g_uart_print` zero (the ROM sets it
    /// at run time, not from its copy table); the fast boot sets it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn fast_boot_sets_the_rom_uart_print_flag_the_data_replay_does_not() {
        let images = provision_rom_images().expect("vendored C3 ROM");
        let mut bus = c3_bus();
        for (dst, bytes) in c3_rom_data_init_writes(&images.irom) {
            for (i, b) in bytes.iter().enumerate() {
                let _ = bus.write_u8(dst as u64 + i as u64, *b);
            }
        }
        assert_eq!(bus.read_u8(u64::from(G_UART_PRINT)).unwrap(), 0);

        let mut bus = c3_bus();
        assert!(install_fast_boot_rom(&mut bus, &images));
        assert_eq!(bus.read_u8(u64::from(G_UART_PRINT)).unwrap(), 1);
        // The USB print flag beside it stays clear: one ROM console only.
        assert_eq!(bus.read_u8(u64::from(G_UART_PRINT - 1)).unwrap(), 0);
    }

    /// The vendored images must be exactly what the extractor produces from
    /// the toolchain's ROM ELF — including the `.data` copy sources whose
    /// last record ends exactly at the DRAM top (`ets_ops_table_ptr`). A
    /// zeroed ops table is the failure mode this pins down: boot dies in
    /// `ets_run_flash_bootloader` with a jalr to 0.
    #[test]
    fn vendored_images_match_extraction_and_ops_table_is_populated() {
        let Some(elf_path) = discover_rom_elf() else {
            eprintln!("no C3 ROM ELF installed; skipping consistency check");
            return;
        };
        let elf_bytes = std::fs::read(&elf_path).expect("read ROM ELF");
        let images = extract_rom_images(&elf_bytes).expect("extract");
        assert_eq!(images.irom.len(), IROM_SIZE);
        assert_eq!(images.drom.len(), DROM_SIZE);

        // ets_ops_table_ptr copy source (IROM 0x40059660, per the startup
        // unpack table) must hold a non-zero DRAM pointer.
        let rel = (0x4005_9660 - IROM_BASE) as usize;
        let ops = u32::from_le_bytes(images.irom[rel..rel + 4].try_into().unwrap());
        assert_ne!(ops, 0, "ets_ops_table_ptr copy source is zero");
        // The ops table itself lives in ROM constant data (DROM); accept a
        // DRAM pointer too in case a future ROM revision moves it.
        assert!(
            (0x3FC8_0000..0x3FCE_0000).contains(&ops)
                || (DROM_BASE..DROM_BASE + DROM_SIZE as u32).contains(&ops),
            "ets_ops_table_ptr copy source {ops:#010x} points at neither DRAM nor DROM"
        );

        // `.data_btdm` load image (`*_data_start_btdm_rom` = 0x4005966C):
        // `misc_msg_handler_tab` = { MISC_FREE_EM_BUF 0x0901,
        // misc_free_em_buf_handler 0x4002DDB0 }.
        let rel = (0x4005_966C - IROM_BASE) as usize;
        assert_eq!(
            &images.irom[rel + 4..rel + 12],
            &[0x01, 0x09, 0, 0, 0xB0, 0xDD, 0x02, 0x40],
            ".data_btdm load image (misc_msg_handler_tab) missing"
        );

        let vendored = vendored_rom_images().expect("vendored images");
        assert_eq!(vendored.irom, images.irom, "vendored IROM drifted");
        assert_eq!(vendored.drom, images.drom, "vendored DROM drifted");
    }
}
