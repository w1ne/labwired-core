// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 SPI1 (HSPI) at `0x6000_0100`: the controller Arduino's `SPIClass`
//! drives (`esp8266_peri.h` `SPI1*`).
//!
//! A transfer is a user command: firmware loads `SPI1W0..15` (byte 0 of the
//! frame is `W0[7:0]`), sets the MOSI bit length in `SPI1U1[25:17]`, writes
//! `SPICMDUSR` (bit 18, `SPIBUSY`) to `SPI1CMD` and polls it clear. The model
//! clocks every byte through the attached devices on that write, writes the
//! MISO bytes back over the W registers (full duplex), and clears `SPI1CMD`.
//!
//! Chip select follows the classic-ESP32 rule: a device whose `cs_pin` is a
//! GPIO output driven high is off the bus, and CS edges reach it as
//! `cs_select` / `cs_release` (`bus/spi_cs.rs` calls
//! [`Peripheral::sync_gpio_chip_selects`]).

use crate::peripherals::spi::SpiDevice;
use crate::{Bus, Peripheral, SimResult};

const CMD: u64 = 0x00;
const CTRL: u64 = 0x08;
const USER: u64 = 0x1C;
const USER1: u64 = 0x20;
const W0: u64 = 0x40;
const W_BYTES: usize = 64;

const CMD_USR: u32 = 1 << 18;
/// `SPIUMOSI` / `SPIUMISO` in `SPI1U`.
const USER_MOSI: u32 = 1 << 27;
/// `SPICWBO` / `SPICRBO`: LSB-first bit order on write / read.
const CTRL_WR_LSB: u32 = 1 << 26;
const CTRL_RD_LSB: u32 = 1 << 25;

/// HSPI controller.
pub struct Esp8266Spi {
    regs: [u32; 64],
    devices: Vec<Box<dyn SpiDevice>>,
    /// Last chip-select level seen per device (`Some(true)` = selected).
    gpio_cs: Vec<Option<bool>>,
}

impl std::fmt::Debug for Esp8266Spi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Esp8266Spi")
            .field("devices", &self.devices.len())
            .finish()
    }
}

impl Default for Esp8266Spi {
    fn default() -> Self {
        Self::new()
    }
}

impl Esp8266Spi {
    pub fn new() -> Self {
        Self {
            regs: [0; 64],
            devices: Vec::new(),
            gpio_cs: Vec::new(),
        }
    }

    fn reg(&self, off: u64) -> u32 {
        self.regs[(off as usize / 4) & 63]
    }

    fn set_reg(&mut self, off: u64, v: u32) {
        self.regs[(off as usize / 4) & 63] = v;
    }

    fn w_byte(&self, i: usize) -> u8 {
        (self.reg(W0 + (i / 4) as u64 * 4) >> ((i % 4) * 8)) as u8
    }

    fn set_w_byte(&mut self, i: usize, b: u8) {
        let off = W0 + (i / 4) as u64 * 4;
        let shift = (i % 4) * 8;
        let v = (self.reg(off) & !(0xFF << shift)) | (u32::from(b) << shift);
        self.set_reg(off, v);
    }

    /// Clock one user command's bytes through the selected devices.
    fn run_user_command(&mut self) {
        let user = self.reg(USER);
        let bits = ((self.reg(USER1) >> 17) & 0x1FF) + 1;
        let bytes = if user & USER_MOSI != 0 {
            (bits as usize).div_ceil(8).min(W_BYTES)
        } else {
            0
        };
        let ctrl = self.reg(CTRL);
        self.gpio_cs.resize(self.devices.len(), None);
        for i in 0..bytes {
            let raw = self.w_byte(i);
            let mosi = if ctrl & CTRL_WR_LSB != 0 {
                raw.reverse_bits()
            } else {
                raw
            };
            let mut miso = 0xFFu8;
            let mut answered = false;
            for (index, dev) in self.devices.iter_mut().enumerate() {
                let selected = self.gpio_cs[index] != Some(false);
                if !selected && !dev.clocks_when_deselected() {
                    continue;
                }
                let resp = dev.transfer(mosi);
                if selected && !answered {
                    miso = resp;
                    answered = true;
                }
            }
            let miso = if ctrl & CTRL_RD_LSB != 0 {
                miso.reverse_bits()
            } else {
                miso
            };
            self.set_w_byte(i, miso);
        }
    }
}

impl Peripheral for Esp8266Spi {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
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
        self.write_u32(word, merged)
    }
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        let word = offset & !3;
        if word == CMD {
            if value & CMD_USR != 0 {
                self.run_user_command();
            }
            // Complete on the write: `while (SPI1CMD & SPIBUSY)` exits.
            self.set_reg(CMD, 0);
        } else {
            self.set_reg(word, value);
        }
        Ok(())
    }
    fn spi_attached_devices(&self) -> Option<&Vec<Box<dyn SpiDevice>>> {
        Some(&self.devices)
    }
    fn spi_attached_devices_mut(&mut self) -> Option<&mut Vec<Box<dyn SpiDevice>>> {
        Some(&mut self.devices)
    }
    fn gpio_chip_select_pins(&self) -> Vec<String> {
        self.devices
            .iter()
            .map(|d| d.cs_pin().to_string())
            .filter(|pin| !pin.is_empty())
            .collect()
    }
    fn sync_gpio_chip_selects(&mut self, bus: &dyn Bus) {
        self.gpio_cs.resize(self.devices.len(), None);
        for (index, device) in self.devices.iter_mut().enumerate() {
            let pin = device.cs_pin();
            if pin.is_empty() {
                continue;
            }
            let next = bus.read_gpio_output_by_label(pin).map(|high| !high);
            let was = self.gpio_cs[index] == Some(true);
            let now = next == Some(true);
            if now && !was {
                device.cs_select();
            } else if was && !now {
                device.cs_release();
            }
            self.gpio_cs[index] = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Echoes the previous byte, like a shift register loop-back.
    struct Echo(u8);
    impl SpiDevice for Echo {
        fn transfer(&mut self, mosi: u8) -> u8 {
            std::mem::replace(&mut self.0, mosi)
        }
        fn cs_pin(&self) -> &str {
            ""
        }
    }

    #[test]
    fn user_command_is_full_duplex_and_self_clears() {
        let mut spi = Esp8266Spi::new();
        spi.devices.push(Box::new(Echo(0x5A)));
        spi.write_u32(USER, USER_MOSI).unwrap();
        spi.write_u32(USER1, (15 << 17) | (15 << 8)).unwrap();
        spi.write_u32(W0, 0x0000_2211).unwrap();
        spi.write_u32(CMD, CMD_USR).unwrap();
        assert_eq!(spi.read_u32(CMD).unwrap(), 0);
        assert_eq!(spi.read_u32(W0).unwrap() & 0xFFFF, 0x115A);
    }
}
