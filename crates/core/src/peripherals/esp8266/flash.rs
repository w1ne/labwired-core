// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 SPI NOR flash: one shared backing, two views of it.
//!
//! * [`FlashXipWindow`] — the instruction/rodata cache window at
//!   `0x4020_0000` (IROM0). `.irom0.text` executes from here, so it must read
//!   the same bytes a flash read returns.
//! * [`SpiFlashController`] — SPI0 at `0x6000_0200`, the controller the mask
//!   ROM's `SPIRead` / `SPIWrite` / `SPIEraseSector` program (ESP8266 TRM
//!   chapter 8, `esp8266_peri.h` `SPI0*`). Each command bit in `SPI0CMD`
//!   (`SPICMDREAD`, `SPICMDPP`, `SPICMDSE`, …) runs to completion on the write
//!   and self-clears, so `while (SPI0CMD) {}` exits at once.
//!
//! The backing is NOR flash: erase sets bytes to `0xFF`, programming can only
//! clear bits (`old & new`). That is what makes the EEPROM emulation faithful —
//! `EEPROM.commit()` erases the sector and then programs it, and a program
//! without the erase reads back the AND of old and new data, as on silicon.
//!
//! The backing outlives a software reset: only volatile memory is reloaded
//! from the ELF snapshot on `ESP.restart()`.

use crate::{Peripheral, SimResult};
use std::sync::{Arc, Mutex};

/// The shared flash array. `0xFF` is the erased state.
pub type FlashBacking = Arc<Mutex<Vec<u8>>>;

/// A fully erased flash of `size` bytes.
pub fn new_flash_backing(size: usize) -> FlashBacking {
    Arc::new(Mutex::new(vec![0xFF; size]))
}

/// JEDEC ID the model answers to `RDID`: Winbond W25Q32 (manufacturer
/// `0xEF`, memory type `0x40`, capacity `0x16` = 2^22 bytes = 4 MiB), the
/// part on NodeMCU and Wemos D1 mini modules. Arduino's
/// `ESP.getFlashChipRealSize()` decodes the capacity byte from this.
pub fn jedec_id_for(size: usize) -> u32 {
    let capacity = size.max(1).trailing_zeros().min(0xFF);
    0xEF | (0x40 << 8) | (capacity << 16)
}

fn lock(flash: &FlashBacking) -> std::sync::MutexGuard<'_, Vec<u8>> {
    flash.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Erase the 4 KiB sector `sector` to `0xFF`. Out-of-range sectors are
/// ignored (the ROM returns an error for them before reaching the part).
pub fn erase_sector(flash: &FlashBacking, sector: u32) {
    let start = sector as usize * super::FLASH_SECTOR_SIZE;
    let mut f = lock(flash);
    if start < f.len() {
        let end = (start + super::FLASH_SECTOR_SIZE).min(f.len());
        f[start..end].fill(0xFF);
    }
}

/// NOR page program: each byte becomes `old & new`.
pub fn program(flash: &FlashBacking, addr: u32, data: &[u8]) {
    let mut f = lock(flash);
    for (i, b) in data.iter().enumerate() {
        if let Some(cell) = f.get_mut(addr as usize + i) {
            *cell &= *b;
        }
    }
}

/// Copy `out.len()` bytes from flash offset `addr`; bytes past the end read
/// as erased.
pub fn read(flash: &FlashBacking, addr: u32, out: &mut [u8]) {
    let f = lock(flash);
    for (i, b) in out.iter_mut().enumerate() {
        *b = f.get(addr as usize + i).copied().unwrap_or(0xFF);
    }
}

/// Flash XIP window: reads serve the shared backing.
///
/// Only the ELF loader and the SPI0 controller can change the backing.
#[derive(Debug)]
pub struct FlashXipWindow {
    flash: FlashBacking,
}

impl FlashXipWindow {
    pub fn new(flash: FlashBacking) -> Self {
        Self { flash }
    }
}

impl Peripheral for FlashXipWindow {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
    fn is_plain_memory(&self) -> bool {
        true
    }
    fn mmio_access_class(&self, _offset: u64) -> crate::MmioAccessClass {
        crate::MmioAccessClass::SideEffectFree
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        lock(&self.flash).get(offset as usize).copied()
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(lock(&self.flash)
            .get(offset as usize)
            .copied()
            .unwrap_or(0xFF))
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        let f = lock(&self.flash);
        let o = offset as usize;
        Ok(match f.get(o..o + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            None => u32::MAX,
        })
    }
    fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
        Ok(())
    }
}

// SPI0 register offsets (`esp8266_peri.h`, `SPI0CMD` = 0x6000_0200).
const CMD: u64 = 0x00;
const ADDR: u64 = 0x04;
const RD_STATUS: u64 = 0x10;
const USER2: u64 = 0x24;
const W0: u64 = 0x40;
const W_COUNT: usize = 16;

// SPI0CMD bits (`SPICMD*`).
const CMD_READ: u32 = 1 << 31;
const CMD_WREN: u32 = 1 << 30;
const CMD_WRDI: u32 = 1 << 29;
const CMD_RDID: u32 = 1 << 28;
const CMD_RDSR: u32 = 1 << 27;
const CMD_WRSR: u32 = 1 << 26;
const CMD_PP: u32 = 1 << 25;
const CMD_SE: u32 = 1 << 24;
const CMD_BE: u32 = 1 << 23;
const CMD_CE: u32 = 1 << 22;
const CMD_USR: u32 = 1 << 18;

/// Status register WEL (write-enable latch) bit.
const SR_WEL: u32 = 1 << 1;

/// SPI0 flash controller over the shared backing.
#[derive(Debug)]
pub struct SpiFlashController {
    flash: FlashBacking,
    /// Plain register storage for every offset without a side effect.
    regs: [u32; 64],
    /// Flash status register (WIP always 0: operations complete on the write).
    status: u32,
}

impl SpiFlashController {
    pub fn new(flash: FlashBacking) -> Self {
        Self {
            flash,
            regs: [0; 64],
            status: 0,
        }
    }

    fn reg(&self, off: u64) -> u32 {
        self.regs[(off as usize / 4) & 63]
    }

    fn set_reg(&mut self, off: u64, v: u32) {
        self.regs[(off as usize / 4) & 63] = v;
    }

    /// `SPI0A`: address in [23:0], data length in bytes in [31:24].
    fn addr_len(&self) -> (u32, usize) {
        let a = self.reg(ADDR);
        (a & 0x00FF_FFFF, ((a >> 24) as usize).min(W_COUNT * 4))
    }

    fn w_bytes(&self) -> [u8; W_COUNT * 4] {
        let mut out = [0u8; W_COUNT * 4];
        for i in 0..W_COUNT {
            out[i * 4..i * 4 + 4].copy_from_slice(&self.reg(W0 + i as u64 * 4).to_le_bytes());
        }
        out
    }

    fn set_w_bytes(&mut self, data: &[u8]) {
        for i in 0..W_COUNT {
            let mut word = [0u8; 4];
            for (k, b) in word.iter_mut().enumerate() {
                *b = data.get(i * 4 + k).copied().unwrap_or(0);
            }
            self.set_reg(W0 + i as u64 * 4, u32::from_le_bytes(word));
        }
    }

    fn take_write_enable(&mut self) -> bool {
        let enabled = self.status & SR_WEL != 0;
        self.status &= !SR_WEL;
        enabled
    }

    fn execute(&mut self, cmd: u32) {
        let (addr, len) = self.addr_len();
        let size = lock(&self.flash).len();
        if cmd & CMD_WREN != 0 {
            self.status |= SR_WEL;
        }
        if cmd & CMD_WRDI != 0 {
            self.status &= !SR_WEL;
        }
        if cmd & CMD_RDID != 0 {
            self.set_reg(W0, jedec_id_for(size));
        }
        if cmd & CMD_RDSR != 0 {
            self.set_reg(RD_STATUS, self.status);
        }
        if cmd & CMD_WRSR != 0 && self.take_write_enable() {
            // Keep WEL/WIP owned by the model; the protection bits are storage.
            self.status = self.reg(RD_STATUS) & !0x3;
        }
        if cmd & CMD_READ != 0 {
            let mut buf = [0xFFu8; W_COUNT * 4];
            read(&self.flash, addr, &mut buf[..len]);
            self.set_w_bytes(&buf);
        }
        if cmd & CMD_PP != 0 && self.take_write_enable() {
            let data = self.w_bytes();
            // A page program wraps inside its 256-byte page on silicon; the ROM
            // never crosses one, so the plain range is equivalent.
            program(&self.flash, addr, &data[..len]);
        }
        if cmd & CMD_SE != 0 && self.take_write_enable() {
            erase_sector(&self.flash, addr / super::FLASH_SECTOR_SIZE as u32);
        }
        if cmd & CMD_BE != 0 && self.take_write_enable() {
            let block = (addr & !0xFFFF) / super::FLASH_SECTOR_SIZE as u32;
            for s in block..block + 16 {
                erase_sector(&self.flash, s);
            }
        }
        if cmd & CMD_CE != 0 && self.take_write_enable() {
            lock(&self.flash).fill(0xFF);
        }
        if cmd & CMD_USR != 0 {
            // User command: the opcode is `SPI0U2[31:28]`-prefixed command
            // value in [7:0]. Answer the identification/status reads Arduino's
            // `SPI0Command` issues; others are accepted with no data.
            match self.reg(USER2) & 0xFF {
                0x9F => self.set_reg(W0, jedec_id_for(size)),
                0x05 => self.set_reg(W0, self.status & 0xFF),
                0x35 | 0x15 => self.set_reg(W0, 0),
                _ => {}
            }
        }
    }
}

impl Peripheral for SpiFlashController {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok((self.reg(offset & !3) >> ((offset & 3) * 8)) as u8)
    }
    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.reg(offset & !3))
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word = offset & !3;
        let shift = (offset & 3) * 8;
        let merged = (self.reg(word) & !(0xFF << shift)) | (u32::from(value) << shift);
        // Byte stores to SPI0CMD are not a thing firmware does; keep them as
        // storage so a partial word never fires a half-built command.
        self.set_reg(word, merged);
        Ok(())
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let word = offset & !3;
        if word == CMD {
            self.execute(value);
            self.set_reg(CMD, 0);
        } else {
            self.set_reg(word, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctl() -> (SpiFlashController, FlashBacking) {
        let flash = new_flash_backing(4 * 1024 * 1024);
        (SpiFlashController::new(flash.clone()), flash)
    }

    #[test]
    fn rdid_reports_4mib_winbond() {
        let (mut c, _) = ctl();
        c.write_u32(CMD, CMD_RDID).unwrap();
        assert_eq!(c.read_u32(W0).unwrap(), 0x0016_40EF);
        assert_eq!(c.read_u32(CMD).unwrap(), 0, "command self-clears");
    }

    #[test]
    fn program_needs_wren_and_only_clears_bits() {
        let (mut c, flash) = ctl();
        c.write_u32(W0, 0x0F0F_0F0F).unwrap();
        c.write_u32(ADDR, 0x1000 | (4 << 24)).unwrap();
        c.write_u32(CMD, CMD_PP).unwrap();
        assert_eq!(
            &lock(&flash)[0x1000..0x1004],
            &[0xFF; 4],
            "no WREN: ignored"
        );
        c.write_u32(CMD, CMD_WREN).unwrap();
        c.write_u32(CMD, CMD_PP).unwrap();
        assert_eq!(&lock(&flash)[0x1000..0x1004], &[0x0F; 4]);
        c.write_u32(W0, 0xF0F0_F0F0).unwrap();
        c.write_u32(CMD, CMD_WREN).unwrap();
        c.write_u32(CMD, CMD_PP).unwrap();
        assert_eq!(
            &lock(&flash)[0x1000..0x1004],
            &[0x00; 4],
            "AND, not overwrite"
        );
    }

    #[test]
    fn sector_erase_and_read_back() {
        let (mut c, flash) = ctl();
        lock(&flash)[0x3FB000..0x3FB010].fill(0x12);
        c.write_u32(ADDR, 0x3FB000 | (16 << 24)).unwrap();
        c.write_u32(CMD, CMD_READ).unwrap();
        assert_eq!(c.read_u32(W0).unwrap(), 0x1212_1212);
        c.write_u32(CMD, CMD_WREN).unwrap();
        c.write_u32(CMD, CMD_SE).unwrap();
        c.write_u32(CMD, CMD_READ).unwrap();
        assert_eq!(c.read_u32(W0).unwrap(), 0xFFFF_FFFF);
    }

    #[test]
    fn xip_window_reads_the_shared_backing() {
        let flash = new_flash_backing(0x2000);
        let mut xip = FlashXipWindow::new(flash.clone());
        program(&flash, 0x10, &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(xip.read_u32(0x10).unwrap(), 0x7856_3412);
        xip.write(0x20, 0xAB).unwrap();
        assert_eq!(lock(&flash)[0x20], 0xFF);
    }
}
