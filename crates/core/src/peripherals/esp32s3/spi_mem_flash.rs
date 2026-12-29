// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP32-S3 SPIMEM1 flash-command controller (`0x6000_2000`).
//!
//! Proper-model component (replaces the auto-clear stub): the ROM /
//! bootloader / esp_flash driver issue user commands through this controller
//! and read the result out of the data buffer. We execute the command against
//! a real flash backing so reads return real data, then clear the USR trigger
//! so the firmware's completion poll exits.
//!
//! Register map (offsets from base), as used by the firmware
//! (derived from `bootloader_flash_execute_command_common`):
//!   +0x00 CMD       bit 18 = SPI_MEM_USR — set to launch, auto-clears on done
//!   +0x04 ADDR      flash byte address in bits[31:8] (24-bit addr, <<8)
//!   +0x18 USER      command/addr/dummy phase enables
//!   +0x1C USER1     addr/dummy bit lengths
//!   +0x20 USER2     bits[15:0] = command opcode, bits[31:28] = cmd bitlen-1
//!   +0x24 MOSI_DLEN write data bitlen-1
//!   +0x28 MISO_DLEN read data bitlen-1
//!   +0x58 W0..W15   data buffer (MOSI out / MISO in)

use crate::peripherals::esp32s3::flash_xip::SharedMmuTable;
use crate::peripherals::esp32s3::psram_opi::PsramDevice;
use crate::{Peripheral, SimResult};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const CMD: u64 = 0x00;
const ADDR: u64 = 0x04;
/// SPI_MEM_USER1_REG: bits[31:27] = SPI_MEM_USR_ADDR_BITLEN (address-phase
/// length minus one). The byte address is left-justified in ADDR, so the
/// right-shift to recover it depends on this width (24-bit phase → >>8,
/// 32-bit phase → >>0). The boot ROM uses a 24-bit phase; MCUboot's
/// `bootloader_flash_read` uses a 32-bit phase, so a hardcoded >>8 misreads
/// every slot0 access by a factor of 256.
const USER1: u64 = 0x1C;
const USER2: u64 = 0x20;
const MOSI_DLEN: u64 = 0x24;
const MISO_DLEN: u64 = 0x28;
/// `SPI_MEM_MISC_REG` — chip-select enables. `CS0_DIS` (bit 0) disables the
/// flash chip select, `CS1_DIS` (bit 1) disables the PSRAM one. Reset value has
/// CS1 *disabled* (`spi_mem_reg.h`: CS1_DIS default 1'b1, CS0_DIS default 1'b0),
/// which matters: a zero-initialised MISC would read as "PSRAM selected" and
/// send every flash command to the wrong chip.
const MISC: u64 = 0x34;
/// SPI_MEM_MMU_ITEM_CONTENT_REG — write programs SharedMmu[index]; read returns it.
/// C6 (and C2/H2/C5/C61) expose the flash-cache MMU through these two SPI0 regs
/// instead of a flat table at 0x600C_5000 (which is INTPRI on C6).
const MMU_ITEM_CONTENT: u64 = 0x37C;
/// SPI_MEM_MMU_ITEM_INDEX_REG — selects which MMU entry CONTENT reads/writes.
const MMU_ITEM_INDEX: u64 = 0x380;
/// Bit 0 is `CS0_DIS`. It is described above rather than declared: the model
/// routes on CS1 alone (flash is the default target), so a `CS0_DIS` constant
/// would be dead code the compiler warns about.
const CS1_DIS: u32 = 1 << 1;
/// `SPI_MEM_USER2_REG` bits[31:28] hold the command-phase length minus one.
/// OPI commands are 16 bits (field = 15); ordinary SPI NOR commands are 8.
const USER2_CMD_BITLEN_SHIFT: u32 = 28;
/// SPI_MEM_RD_STATUS_REG: holds the flash status register value captured by a
/// dedicated `FLASH_RDSR` / `FLASH_RES` command (bits[15:0]).
const RD_STATUS: u64 = 0x2C;
const W0: u64 = 0x58;
const USR_BIT: u32 = 1 << 18;
/// All command-trigger bits in `SPI_MEM_CMD_REG` (bits [31:17]): the generic
/// user command (`USR`, bit 18) plus the dedicated flash commands the ROM
/// issues directly — `FLASH_RES` (bit 20, resume-from-powerdown), `FLASH_RDSR`
/// (bit 27), `FLASH_RDID` (bit 28), `FLASH_WRDI` (bit 29), `FLASH_WREN`
/// (bit 30), `FLASH_READ` (bit 31), etc. Hardware auto-clears whichever bit
/// launched once the operation completes; firmware busy-polls `CMD == 0`.
const CMD_TRIGGER_MASK: u32 = 0xFFFE_0000;

// Dedicated `SPI_MEM_CMD_REG` flash-command bits.
const FLASH_BE: u32 = 1 << 23; // block erase
const FLASH_SE: u32 = 1 << 24; // sector erase
const FLASH_PP: u32 = 1 << 25; // page program
const FLASH_WRSR: u32 = 1 << 26; // write status register
const FLASH_RDSR: u32 = 1 << 27; // read status register
const FLASH_RDID: u32 = 1 << 28; // read JEDEC ID
const FLASH_WRDI: u32 = 1 << 29; // write disable
const FLASH_WREN: u32 = 1 << 30; // write enable

// Flash status-register bits (SPI NOR standard).
const STATUS_WIP: u16 = 1 << 0; // write-in-progress (busy)
const STATUS_WEL: u16 = 1 << 1; // write-enable latch

/// Flash command opcodes the controller emulates (USR-path `USER2` opcode).
const CMD_READ: u8 = 0x03; // READ
const CMD_FAST_READ: u8 = 0x0B; // FAST READ
const CMD_READ_DUAL_OUT: u8 = 0x3B; // Dual Output Fast Read
const CMD_READ_DUAL_IO: u8 = 0xBB; // Dual I/O Fast Read (DIOR) — MCUboot
const CMD_READ_QUAD_OUT: u8 = 0x6B; // Quad Output Fast Read
const CMD_READ_QUAD_IO: u8 = 0xEB; // Quad I/O Fast Read (QIOR)
const CMD_RDSR: u8 = 0x05; // read status register 1 (WIP/WEL)
const CMD_RDSR2: u8 = 0x35; // read status register 2 (QE/…)
const CMD_RDSR3: u8 = 0x15; // read status register 3
const CMD_WRSR: u8 = 0x01; // write status register 1
const CMD_WRSR2: u8 = 0x31; // write status register 2
const CMD_WRSR3: u8 = 0x11; // write status register 3
const CMD_WREN: u8 = 0x06; // write enable
const CMD_WRDI: u8 = 0x04; // write disable
const CMD_SFDP: u8 = 0x5A; // read SFDP
const CMD_RDUID: u8 = 0x4B; // read unique ID (64-bit)
const CMD_RDID: u8 = 0x9F; // read JEDEC id
const CMD_PAGE_PROGRAM: u8 = 0x02; // page program (≤256 B)
const CMD_SECTOR_ERASE: u8 = 0x20; // 4 KiB sector erase
const CMD_BLOCK_ERASE_32K: u8 = 0x52; // 32 KiB block erase
const CMD_BLOCK_ERASE_64K: u8 = 0xD8; // 64 KiB block erase

/// The smallest SPI flash part any board this controller serves is fitted with.
/// Every ESP32 module in the catalog carries at least 4 MB, and the pre-2026-08
/// model hardcoded exactly this value for all of them.
const MIN_PART_BYTES: usize = 4 * 1024 * 1024;

/// JEDEC RDID capacity byte — `log2` of the **part** size, which is not the
/// same thing as the length of the image we were handed to back it.
///
/// A backing vector is a merged flash image: bootloader + partition table + app,
/// and nothing after the last byte the build actually wrote. On the C3 that is
/// often under 1 MiB while the app's own image header declares a 4 MB part, and
/// `esp_flash`'s probe compares the two and aborts the boot
/// ("Detected size(1024k) smaller than the size in the binary image
/// header(4096k). Probe failed."). So the reported part is the backing rounded
/// **up** to a power of two — a 6.2 MB image is an 8 MB part, never a 4 MB one —
/// and floored at [`MIN_PART_BYTES`].
///
/// ⚠️ This controller is shared: `boot/esp32c3_rom.rs` registers the same model
/// for the C3's SPIMEM0/1 because the two chips share the register layout. A
/// change here is a change to every ESP32 chip in the workspace.
pub(crate) fn part_capacity_byte(backing_len: usize) -> u32 {
    let part = backing_len.max(MIN_PART_BYTES).next_power_of_two() as u64;
    // 4 MiB -> 0x16, 8 MiB -> 0x17, 16 MiB -> 0x18.
    (63 - part.leading_zeros() as u64) as u32
}

#[derive(Debug)]
pub struct SpiMemFlash {
    regs: HashMap<u64, u32>,
    flash: Arc<Mutex<Vec<u8>>>,
    /// Modeled flash status register 1 (WIP/WEL). The simulator has no write
    /// latency, so WIP is never set; WEL tracks WREN/WRDI so the bootloader's
    /// WREN→RDSR→check-WEL flash-driver loop makes progress.
    flash_status: u16,
    /// Status register 2 (QE/SRP1/…). Stored so a write-then-read-back matches,
    /// which esp_flash's `set_io_mode` (quad-enable) verification requires.
    sr2: u8,
    /// Status register 3.
    sr3: u8,
    /// The octal PSRAM on chip select 1, when the board has one. `None` on a
    /// module without PSRAM — then a CS1 command finds no device, exactly as it
    /// would on bare silicon.
    psram: Option<Arc<Mutex<PsramDevice>>>,
    /// Shared flash-cache MMU table, when this controller owns the C6-style
    /// MMU_ITEM_INDEX/CONTENT window (SPI0). `None` on S3/C3 SPIMEM twins.
    mmu: Option<SharedMmuTable>,
}

impl SpiMemFlash {
    pub fn new(flash: Arc<Mutex<Vec<u8>>>) -> Self {
        let mut regs = HashMap::new();
        // Reset value: PSRAM chip select disabled, flash chip select enabled.
        regs.insert(MISC, CS1_DIS);

        Self {
            regs,
            flash,
            flash_status: 0,
            sr2: 0,
            sr3: 0,
            psram: None,
            mmu: None,
        }
    }

    /// Attach the flash-cache MMU table this SPI_MEM MMU_ITEM_* window drives.
    pub fn with_mmu(mut self, mmu: SharedMmuTable) -> Self {
        self.mmu = Some(mmu);
        self
    }

    /// Shared MMU table, if this controller owns MMU_ITEM_INDEX/CONTENT.
    pub fn mmu_table(&self) -> Option<SharedMmuTable> {
        self.mmu.clone()
    }

    /// Attach the octal PSRAM that lives on chip select 1.
    pub fn attach_psram(&mut self, psram: Arc<Mutex<PsramDevice>>) {
        self.psram = Some(psram);
    }

    /// True when the firmware has selected CS1 (the PSRAM) rather than CS0.
    fn psram_selected(&self) -> bool {
        self.reg(MISC) & CS1_DIS == 0
    }

    /// Shared SPI NOR backing (same buffer SPIMEM0/1 and FlashXip use).
    pub fn flash_backing(&self) -> Arc<Mutex<Vec<u8>>> {
        self.flash.clone()
    }

    fn reg(&self, off: u64) -> u32 {
        self.regs.get(&off).copied().unwrap_or(0)
    }

    fn set_reg(&mut self, off: u64, val: u32) {
        self.regs.insert(off, val);
    }

    /// Program `data` into the flash backing at `addr` (NOR: bits only clear).
    ///
    /// Page program on silicon ANDs new bytes onto erased (`0xFF`) cells. Doing
    /// the same here keeps a second program of the same page from resurrecting
    /// bits Preferences / NVS already cleared.
    fn program_flash_bytes(&mut self, addr: usize, data: &[u8]) {
        let mut flash = self.flash.lock().unwrap();
        for (i, &b) in data.iter().enumerate() {
            let off = addr + i;
            if off < flash.len() {
                flash[off] &= b;
            }
        }
    }

    /// Fill `[addr, addr+len)` with `0xFF` (NOR erase).
    fn erase_flash_range(&mut self, addr: usize, len: usize) {
        let mut flash = self.flash.lock().unwrap();
        let end = (addr + len).min(flash.len());
        if addr < flash.len() {
            flash[addr..end].fill(0xFF);
        }
    }

    /// Bytes the current MOSI_DLEN describes (0 when the register is unset).
    fn mosi_bytes(&self) -> usize {
        ((self.reg(MOSI_DLEN) as usize) + 1) / 8
    }

    /// Pack W0.. into a byte vector of `nbytes` (little-endian words).
    fn take_mosi_bytes(&self, nbytes: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(nbytes);
        for i in 0..nbytes {
            let word = self.reg(W0 + (i as u64 / 4) * 4);
            out.push(((word >> (8 * (i % 4))) & 0xFF) as u8);
        }
        out
    }

    fn read_jedec_id(&mut self) {
        // Both command paths must report the same part size to the bootloader.
        let capacity = part_capacity_byte(self.flash.lock().unwrap().len());
        self.set_reg(W0, 0x0000_4020 | (capacity << 16));
    }

    /// Launch a user or dedicated flash command and clear the trigger on completion.
    fn launch_command(&mut self) {
        let cmd = self.reg(CMD);
        if cmd & USR_BIT != 0 {
            self.execute_user_command();
            return;
        }
        // Dedicated flash command. Drive the modeled status register so the
        // firmware's WREN→RDSR→poll-WEL / write→RDSR→poll-WIP loops progress.
        if cmd & FLASH_WREN != 0 {
            self.flash_status |= STATUS_WEL;
        }
        if cmd & FLASH_WRDI != 0 {
            self.flash_status &= !STATUS_WEL;
        }
        if cmd & FLASH_PP != 0 {
            // Dedicated page-program: W0.. holds the payload and ADDR packs
            // the byte address in [23:0] with the byte count in [31:24].
            // ESP-IDF's `spi_flash_hal_program_page` writes exactly that
            // (`(addr & 0xFFFFFF) | (len << 24)`) and never sets MOSI_DLEN, so
            // reading ADDR whole put every Preferences / NVS write past the
            // end of the array, where it vanished.
            let addr_reg = self.reg(ADDR);
            let addr = (addr_reg & 0x00FF_FFFF) as usize;
            let nbytes = match (addr_reg >> 24) as usize {
                0 => self.mosi_bytes(),
                n => n,
            };
            // Only the 16 W data words belong to the transfer payload.
            let data = self.take_mosi_bytes(nbytes.min(64));
            self.program_flash_bytes(addr, &data);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_SE != 0 {
            self.erase_flash_range((self.reg(ADDR) & 0x00FF_FFFF) as usize, 4 * 1024);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_BE != 0 {
            self.erase_flash_range((self.reg(ADDR) & 0x00FF_FFFF) as usize, 64 * 1024);
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_WRSR != 0 {
            // Write-status completes instantly; latch consumed, WIP clear.
            self.flash_status &= !(STATUS_WEL | STATUS_WIP);
        }
        if cmd & FLASH_RDID != 0 {
            self.read_jedec_id();
        }
        if cmd & FLASH_RDSR != 0 {
            // Capture the status register where the firmware reads it back.
            self.set_reg(RD_STATUS, self.flash_status as u32);
        }
        if std::env::var("LABWIRED_SPI_DEBUG").is_ok() {
            eprintln!(
                "spimem1: dedicated cmd CMD=0x{cmd:08x} ADDR=0x{:08x} status=0x{:04x} → complete",
                self.reg(ADDR),
                self.flash_status
            );
        }
        self.set_reg(CMD, 0);
    }

    /// Hand an OPI transaction to the PSRAM on CS1 and publish its answer in
    /// the W buffer, the same way the controller returns flash data.
    fn execute_psram_command(&mut self) {
        let cmd = (self.reg(USER2) & 0xFFFF) as u16;
        let addr = self.reg(ADDR);
        let read_bytes = ((self.reg(MISO_DLEN) as usize) + 1) / 8;
        // MOSI_DLEN reads as 0 when there is no data phase; (0+1)/8 == 0, so a
        // command-only transaction correctly writes nothing.
        let write_bytes = ((self.reg(MOSI_DLEN) as usize) + 1) / 8;

        let mut write_data = Vec::with_capacity(write_bytes);
        for i in 0..write_bytes {
            let word = self.reg(W0 + (i as u64 / 4) * 4);
            write_data.push(((word >> (8 * (i % 4))) & 0xFF) as u8);
        }

        let out = match &self.psram {
            Some(psram) => psram
                .lock()
                .unwrap()
                .exec(cmd, addr, &write_data, read_bytes),
            None => vec![0u8; read_bytes],
        };

        if std::env::var("LABWIRED_SPI_DEBUG").is_ok() {
            eprintln!(
                "spimem1: psram cmd=0x{cmd:04x} addr=0x{addr:08x} wr={write_data:02x?} rd={out:02x?}"
            );
        }

        for (w, chunk) in out.chunks(4).enumerate() {
            let mut word = 0u32;
            for (j, &b) in chunk.iter().enumerate() {
                word |= (b as u32) << (8 * j);
            }
            self.set_reg(W0 + (w as u64) * 4, word);
        }

        self.set_reg(CMD, 0);
    }

    /// Execute the user command currently programmed in the registers, placing
    /// any read result in the W buffer, then clear the USR trigger.
    fn execute_user_command(&mut self) {
        // A 16-bit command phase means OPI, which on this controller only ever
        // targets the PSRAM on CS1. Truncating it to 8 bits turns the PSRAM's
        // 0x4040 mode-register read into flash opcode 0x40, which reads flash
        // bytes and makes esp_psram_init report "PSRAM ID read error: 0x0".
        let cmd_bitlen = (self.reg(USER2) >> USER2_CMD_BITLEN_SHIFT) + 1;
        if cmd_bitlen == 16 && self.psram_selected() {
            self.execute_psram_command();
            return;
        }

        let cmd = (self.reg(USER2) & 0xFFFF) as u8;
        // ESP32-S3 SPI_MEM_ADDR_REG holds the flash byte address right-justified
        // (the controller sends the low USER1[31:27]+1 bits MSB-first during the
        // address phase). So the byte address is the register value as-is — NOT a
        // >>8 of a left-justified field. The boot ROM happens to probe only
        // zero-address commands (RDID/RDSR), so the earlier >>8 was never
        // exercised; MCUboot's bootloader_flash_read of slot0 (ADDR_REG=0x00010000
        // for flash 0x10000) is the first real data read and exposed it. Unused
        // high bits are already zero for in-range addresses, and an out-of-range
        // offset reads back 0xFF (flash.get bounds-checks), so no masking is
        // needed. (USER1 carries the address-phase width if a future model wants
        // to validate it.)
        let _ = USER1;
        let addr_reg = self.reg(ADDR);
        let addr = addr_reg as usize;
        // MISO_DLEN holds (bits - 1); bytes = (bits)/8.
        let read_bytes = ((self.reg(MISO_DLEN) as usize) + 1) / 8;
        let debug = std::env::var("LABWIRED_SPI_DEBUG").is_ok();
        if debug {
            let f = self.flash.lock().unwrap();
            let peek: Vec<u8> = (0..4)
                .map(|i| f.get(addr + i).copied().unwrap_or(0xFF))
                .collect();
            eprintln!(
                "spimem1: cmd=0x{cmd:02x} ADDR_REG=0x{addr_reg:08x} addr=0x{addr:06x} bytes={read_bytes} flash[addr..]={peek:02x?}"
            );
        }

        match cmd {
            CMD_READ | CMD_FAST_READ | CMD_READ_DUAL_OUT | CMD_READ_DUAL_IO | CMD_READ_QUAD_OUT
            | CMD_READ_QUAD_IO => {
                let flash = self.flash.lock().unwrap();
                // Pack the read data into W0.. little-endian, mirroring how the
                // hardware fills the buffer the firmware then reads back.
                let mut buf = vec![0u8; read_bytes];
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = flash.get(addr + i).copied().unwrap_or(0xFF);
                }
                drop(flash);
                for (w, chunk) in buf.chunks(4).enumerate() {
                    let mut word = 0u32;
                    for (j, &b) in chunk.iter().enumerate() {
                        word |= (b as u32) << (8 * j);
                    }
                    self.set_reg(W0 + (w as u64) * 4, word);
                }
            }
            // Status register 1 (WIP/WEL) — must reflect the modeled status so
            // the app's esp_flash WREN→RDSR→check-WEL and write-completion polls
            // work through the USR path (not just the dedicated CMD bits).
            CMD_RDSR => self.set_reg(W0, self.flash_status as u32),
            // Status registers 2/3 — return the stored values so a write-then-
            // read-back is coherent (esp_flash's set_io_mode quad-enable verify).
            CMD_RDSR2 => self.set_reg(W0, self.sr2 as u32),
            CMD_RDSR3 => self.set_reg(W0, self.sr3 as u32),
            CMD_RDID => self.read_jedec_id(),
            // Read 64-bit unique ID. esp_flash rejects all-zero / all-ones as
            // ESP_ERR_INVALID_RESPONSE, so return a fixed non-trivial value.
            CMD_RDUID => {
                self.set_reg(W0, 0x1716_1514);
                self.set_reg(W0 + 4, 0x1F1E_1D1C);
            }
            // SFDP: no parameter table modeled — return zeros so esp_flash falls
            // back to RDID-based detection rather than reading stale data.
            CMD_SFDP => {
                for i in 0..read_bytes.max(1) {
                    self.set_reg(W0 + (i as u64 / 4) * 4, 0);
                }
            }
            // Write-enable / disable through the USR path (mirrors the dedicated
            // bits) so WEL is coherent regardless of which path the app uses.
            CMD_WREN => self.flash_status |= STATUS_WEL,
            CMD_WRDI => self.flash_status &= !STATUS_WEL,
            // Write status register: store the written value so the read-back
            // verification matches, then complete (consume WEL, WIP clear).
            // SR1 16-bit write (0x01) carries SR2 in the 2nd byte (W0[15:8]);
            // 0x31 writes SR2 directly, 0x11 writes SR3.
            CMD_WRSR => {
                self.sr2 = ((self.reg(W0) >> 8) & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_WRSR2 => {
                self.sr2 = (self.reg(W0) & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_WRSR3 => {
                self.sr3 = (self.reg(W0) & 0xFF) as u8;
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_PAGE_PROGRAM => {
                let data = self.take_mosi_bytes(self.mosi_bytes());
                self.program_flash_bytes(addr, &data);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_SECTOR_ERASE => {
                self.erase_flash_range(addr, 4 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_BLOCK_ERASE_32K => {
                self.erase_flash_range(addr, 32 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            CMD_BLOCK_ERASE_64K => {
                self.erase_flash_range(addr, 64 * 1024);
                self.flash_status &= !(STATUS_WEL | STATUS_WIP);
            }
            _ => {
                // Unmodeled command: no data, just complete.
            }
        }
        // Clear the USR trigger (and any other command-launch bits) so the
        // firmware's "wait until CMD == 0" poll exits.
        self.set_reg(CMD, 0);
    }
}

impl Peripheral for SpiMemFlash {
    // Inert walk: flash commands execute atomically at the launching CMD write (trigger bits auto-clear there); tick() is the trait-default no-op.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = self.reg(offset & !3);
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        let mut word = self.reg(word_off);
        word &= !(0xFFu32 << byte_off);
        word |= (value as u32) << byte_off;
        self.set_reg(word_off, word);
        // Byte-wise write that sets any command-trigger bit in CMD launches it.
        if word_off == CMD && (word & CMD_TRIGGER_MASK) != 0 {
            self.launch_command();
        }
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let off = offset & !3;
        if off == MMU_ITEM_CONTENT {
            if let Some(mmu) = &self.mmu {
                let idx = self.reg(MMU_ITEM_INDEX) as usize;
                let table = mmu.entries.lock().unwrap();
                return Ok(table.get(idx).copied().unwrap_or(0));
            }
        }
        Ok(self.reg(off))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let off = offset & !3;
        self.set_reg(off, value);
        if off == MMU_ITEM_CONTENT {
            if let Some(mmu) = &self.mmu {
                let idx = self.reg(MMU_ITEM_INDEX) as usize;
                let mut table = mmu.entries.lock().unwrap();
                if idx < table.len() {
                    table[idx] = value;
                    mmu.generation.fetch_add(1, Ordering::Release);
                }
            }
            return Ok(());
        }
        if off == CMD && (value & CMD_TRIGGER_MASK) != 0 {
            self.launch_command();
        }
        Ok(())
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl_with(flash: Vec<u8>) -> SpiMemFlash {
        SpiMemFlash::new(Arc::new(Mutex::new(flash)))
    }

    /// The regression that made eight ESP32-C3 targets red: a C3 rom-boot
    /// backing is the merged image (well under 1 MiB), while the app's image
    /// header declares the module's 4 MB part. Reporting `log2(backing)` made
    /// `esp_flash` abort with "Detected size(1024k) smaller than the size in
    /// the binary image header(4096k). Probe failed." before `app_main` ran.
    #[test]
    fn a_short_c3_image_still_reports_the_modules_4mb_part() {
        assert_eq!(part_capacity_byte(700 * 1024), 0x16);
        assert_eq!(part_capacity_byte(0), 0x16);
    }

    /// And the case that motivated deriving it at all: an N16R8 image that does
    /// not fill its part must not understate the part it is flashed onto.
    #[test]
    fn a_bigger_image_rounds_up_to_the_next_part_size() {
        // The Doom merged image: 8,455,860 bytes. Flooring log2 would call
        // this an 8 MB part; the S3 backing is padded to 16 MiB upstream, and
        // an unpadded one must still not round *down* past the image itself.
        assert_eq!(part_capacity_byte(8_455_860), 0x18);
        assert_eq!(part_capacity_byte(16 * 1024 * 1024), 0x18);
        assert_eq!(part_capacity_byte(8 * 1024 * 1024), 0x17);
    }

    #[test]
    fn read_command_returns_flash_bytes() {
        // flash[0x100..] = 0x11,0x22,0x33,0x44
        let mut flash = vec![0u8; 0x200];
        flash[0x100..0x104].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        let mut c = ctrl_with(flash);
        // program: READ (0x03), addr 0x100 (right-justified byte address),
        // 32 bits (4 bytes)
        c.write_u32(USER2, 0x03).unwrap();
        c.write_u32(ADDR, 0x100).unwrap();
        c.write_u32(MISO_DLEN, 32 - 1).unwrap();
        // launch
        c.write_u32(CMD, USR_BIT).unwrap();
        // CMD auto-cleared (poll would exit)
        assert_eq!(c.read_u32(CMD).unwrap(), 0);
        // W0 holds the 4 bytes little-endian
        assert_eq!(c.read_u32(W0).unwrap(), 0x4433_2211);
    }

    #[test]
    fn dual_io_read_uses_raw_address_for_mcuboot_slot0() {
        // Regression for booting MCUboot/Zephyr: bootloader_flash_read issues a
        // Dual I/O Fast Read (0xBB) of slot0 with ADDR_REG = the raw byte address
        // 0x10000 (right-justified, NOT 0x10000<<8). The earlier model both (a)
        // right-shifted the address by 8 (reading 0x100) and (b) didn't decode
        // 0xBB at all (returning a stale W0), so MCUboot saw a bad image magic.
        let mut flash = vec![0u8; 0x10100];
        flash[0x10000..0x10004].copy_from_slice(&[0x3d, 0xb8, 0xf3, 0x96]); // MCUboot magic
        let mut c = ctrl_with(flash);
        c.write_u32(USER2, CMD_READ_DUAL_IO as u32).unwrap();
        c.write_u32(ADDR, 0x0001_0000).unwrap();
        c.write_u32(MISO_DLEN, 32 - 1).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        assert_eq!(
            c.read_u32(W0).unwrap(),
            0x96f3_b83d,
            "0xBB read of slot0 must return the real MCUboot magic, not a stale/shifted value"
        );
    }

    #[test]
    fn dedicated_rdid_replaces_stale_data_with_the_user_mode_id() {
        for capacity in [22, 23, 24] {
            let mut c = ctrl_with(vec![0; 1 << capacity]);
            c.write_u32(W0, 0x00ab_cdef).unwrap();
            c.write_u32(CMD, 1 << 28).unwrap();
            assert_eq!(c.read_u32(CMD).unwrap(), 0);
            let id = c.read_u32(W0).unwrap();
            assert_eq!(id >> 16, capacity);
            c.write_u32(USER2, CMD_RDID as u32).unwrap();
            c.write_u32(CMD, USR_BIT).unwrap();
            assert_eq!(c.read_u32(W0).unwrap(), id);
        }
    }

    #[test]
    fn dedicated_command_bits_auto_clear() {
        let mut c = ctrl_with(vec![0u8; 0x10]);
        // FLASH_RES (bit 20) — resume from power-down; no data phase. The ROM
        // writes it and polls CMD until zero.
        c.write_u32(CMD, 1 << 20).unwrap();
        assert_eq!(c.read_u32(CMD).unwrap(), 0, "FLASH_RES must auto-clear");
        // FLASH_WRDI (bit 29).
        c.write_u32(CMD, 1 << 29).unwrap();
        assert_eq!(c.read_u32(CMD).unwrap(), 0, "FLASH_WRDI must auto-clear");
    }

    #[test]
    fn wren_then_rdsr_sets_wel_and_clears_wip() {
        let mut c = ctrl_with(vec![0u8; 0x10]);
        // FLASH_WREN (bit 30): sets the write-enable latch.
        c.write_u32(CMD, FLASH_WREN).unwrap();
        // FLASH_RDSR (bit 27): captures status into RD_STATUS (0x2C).
        c.write_u32(CMD, FLASH_RDSR).unwrap();
        let status = c.read_u32(RD_STATUS).unwrap();
        assert_eq!(
            status & STATUS_WEL as u32,
            STATUS_WEL as u32,
            "WEL must be set"
        );
        assert_eq!(
            status & STATUS_WIP as u32,
            0,
            "WIP must be clear (not busy)"
        );
        // FLASH_WRDI (bit 29): clears the latch.
        c.write_u32(CMD, FLASH_WRDI).unwrap();
        c.write_u32(CMD, FLASH_RDSR).unwrap();
        assert_eq!(
            c.read_u32(RD_STATUS).unwrap() & STATUS_WEL as u32,
            0,
            "WEL cleared"
        );
    }

    #[test]
    fn program_completes_and_consumes_wel() {
        let mut c = ctrl_with(vec![0u8; 0x10]);
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(CMD, FLASH_PP).unwrap(); // page program completes instantly
        c.write_u32(CMD, FLASH_RDSR).unwrap();
        let status = c.read_u32(RD_STATUS).unwrap();
        assert_eq!(status & STATUS_WIP as u32, 0, "WIP clear after program");
        assert_eq!(status & STATUS_WEL as u32, 0, "WEL consumed by program");
    }

    #[test]
    fn rdsr_reports_not_busy() {
        let mut c = ctrl_with(vec![0u8; 0x10]);
        c.write_u32(USER2, CMD_RDSR as u32).unwrap();
        c.write_u32(MISO_DLEN, 8 - 1).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        assert_eq!(c.read_u32(W0).unwrap() & 1, 0); // WIP clear
        assert_eq!(c.read_u32(CMD).unwrap(), 0);
    }

    /// Page program must land bytes in the backing — otherwise NVS/Preferences
    /// put completes its WIP poll and still reads erased flash forever.
    #[test]
    fn page_program_writes_backing() {
        let mut c = ctrl_with(vec![0xFFu8; 0x200]);
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(USER2, CMD_PAGE_PROGRAM as u32).unwrap();
        c.write_u32(ADDR, 0x100).unwrap();
        c.write_u32(W0, 0xA1B2_C3D4).unwrap();
        c.write_u32(MOSI_DLEN, 32 - 1).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        assert_eq!(c.read_u32(CMD).unwrap(), 0);
        // Read back through READ.
        c.write_u32(USER2, CMD_READ as u32).unwrap();
        c.write_u32(ADDR, 0x100).unwrap();
        c.write_u32(MISO_DLEN, 32 - 1).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        assert_eq!(c.read_u32(W0).unwrap(), 0xA1B2_C3D4);
    }

    #[test]
    fn sector_erase_restores_ones() {
        let flash = vec![0x00u8; 0x2000];
        let mut c = ctrl_with(flash);
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(USER2, CMD_SECTOR_ERASE as u32).unwrap();
        c.write_u32(ADDR, 0x1000).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        c.write_u32(USER2, CMD_READ as u32).unwrap();
        c.write_u32(ADDR, 0x1000).unwrap();
        c.write_u32(MISO_DLEN, 32 - 1).unwrap();
        c.write_u32(CMD, USR_BIT).unwrap();
        assert_eq!(c.read_u32(W0).unwrap(), 0xFFFF_FFFF);
    }

    /// ESP-IDF's HAL issues dedicated PP with the byte count in ADDR[31:24]
    /// and dedicated SE with a 24-bit address (stock MicroPython's littlefs
    /// format goes through both). Both must land at the 24-bit address.
    #[test]
    fn dedicated_pp_and_se_use_the_24_bit_address() {
        let mut c = ctrl_with(vec![0xFFu8; 0x20_2000]);
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(ADDR, 0x20_0100 | (8 << 24)).unwrap();
        c.write_u32(W0, 0x1122_3344).unwrap();
        c.write_u32(W0 + 4, 0x5566_7788).unwrap();
        c.write_u32(CMD, FLASH_PP).unwrap();
        assert_eq!(c.read_u32(CMD).unwrap(), 0);
        {
            let f = c.flash.lock().unwrap();
            assert_eq!(
                &f[0x20_0100..0x20_0109],
                &[0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55, 0xFF]
            );
        }
        c.write_u32(CMD, FLASH_WREN).unwrap();
        // A prior PP byte count in ADDR's high byte is not an erase address.
        c.write_u32(ADDR, 0x20_0000 | (8 << 24)).unwrap();
        c.write_u32(CMD, FLASH_SE).unwrap();
        assert!(c.flash.lock().unwrap()[0x20_0000..0x20_1000]
            .iter()
            .all(|&b| b == 0xFF));
    }

    #[test]
    fn dedicated_pp_cannot_read_past_the_data_buffer() {
        let mut c = ctrl_with(vec![0xFFu8; 256]);
        for i in 0..16 {
            c.write_u32(W0 + i * 4, 0).unwrap();
        }
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(ADDR, 80 << 24).unwrap();
        c.write_u32(CMD, FLASH_PP).unwrap();
        let f = c.flash.lock().unwrap();
        assert!(f[..64].iter().all(|&b| b == 0));
        assert!(f[64..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn dedicated_block_erase_ignores_the_payload_count_byte() {
        let mut c = ctrl_with(vec![0u8; 0x20_000]);
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(ADDR, 0x1_0000 | (8 << 24)).unwrap();
        c.write_u32(CMD, FLASH_BE).unwrap();
        let f = c.flash.lock().unwrap();
        assert!(f[..0x1_0000].iter().all(|&b| b == 0));
        assert!(f[0x1_0000..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn mmu_item_content_programs_shared_table() {
        use crate::peripherals::esp32s3::flash_xip::new_mmu_table_c6;
        let flash = Arc::new(Mutex::new(vec![0xFFu8; 4096]));
        let mmu = new_mmu_table_c6();
        let mut c = SpiMemFlash::new(flash).with_mmu(mmu.clone());
        // entry 3 ← phys page 5 | VALID
        c.write_u32(MMU_ITEM_INDEX, 3).unwrap();
        c.write_u32(MMU_ITEM_CONTENT, (1 << 9) | 5).unwrap();
        assert_eq!(c.read_u32(MMU_ITEM_CONTENT).unwrap(), (1 << 9) | 5);
        assert_eq!(mmu.entries.lock().unwrap()[3], (1 << 9) | 5);
        // invalidate
        c.write_u32(MMU_ITEM_CONTENT, 0).unwrap();
        assert_eq!(mmu.entries.lock().unwrap()[3], 0);
    }

    /// The register sequence ESP-IDF 5's `spi_flash_hal_program_page` runs on
    /// the C3/S3/C6 (disassembled from a stock arduino-esp32 3.x S3 image):
    /// W0.. = payload, `ADDR = (addr & 0xFFFFFF) | (len << 24)`, then
    /// `CMD.FLASH_PP`; `MOSI_DLEN` is never written. Reading ADDR whole put
    /// every Preferences write past the end of the array.
    #[test]
    fn dedicated_page_program_decodes_the_packed_address() {
        let flash = Arc::new(Mutex::new(vec![0xFFu8; 0x1_0000]));
        let mut c = SpiMemFlash::new(flash.clone());
        c.write_u32(W0, 0x4433_2211).unwrap();
        c.write_u32(W0 + 4, 0x0000_0055).unwrap();
        c.write_u32(ADDR, 0x9060 | (5 << 24)).unwrap();
        c.write_u32(CMD, FLASH_WREN).unwrap();
        c.write_u32(CMD, FLASH_PP).unwrap();
        assert_eq!(c.read_u32(CMD).unwrap(), 0);
        let f = flash.lock().unwrap();
        assert_eq!(&f[0x9060..0x9066], &[0x11, 0x22, 0x33, 0x44, 0x55, 0xFF]);
    }
}
