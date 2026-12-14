// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266EX (Xtensa LX106) peripheral models.
//!
//! Only the parts the ESP8266 does differently from the ESP32 live here. The
//! UARTs are the classic-ESP32 model ([`crate::peripherals::esp32::uart`]):
//! the ESP32 UART is the ESP8266 UART with more instances, and the register
//! layout firmware touches (FIFO, INT_RAW/ST/ENA/CLR, CLKDIV, STATUS counts,
//! CONF0 FIFO resets, CONF1 thresholds) is offset- and bit-identical.
//!
//! The chip has no interrupt matrix. Each peripheral drives one fixed CPU
//! interrupt line (`ets_sys.h`), which the bus routes 1:1 through
//! [`crate::bus::InterruptFabric`]'s `esp32_classic.direct_lines`:
//!
//! | line | source | type |
//! |------|--------|------|
//! | 4    | GPIO   | level |
//! | 5    | UART0 + UART1 | level |
//! | 6    | CCOMPARE0 (core timer) | timer |
//! | 7    | software | software |
//! | 9    | FRC1 | edge |
//! | 10   | FRC2 (SDK `os_timer`) | edge |

pub mod flash;
pub mod gpio;
pub mod rom;
pub mod spi;
pub mod sys;
pub mod timer;

/// `ETS_GPIO_INUM`.
pub const GPIO_INUM: u32 = 4;
/// `ETS_UART_INUM` — UART0 and UART1 share it.
pub const UART_INUM: u32 = 5;
/// `ETS_FRC_TIMER1_INUM`.
pub const FRC1_INUM: u32 = 9;
/// The SDK's `ets_timer_init` attaches its FRC2 alarm handler here.
pub const FRC2_INUM: u32 = 10;

/// Base of the 0x6000_0000 peripheral block (`ESP8266_REG(0)`).
pub const PERIPH_BASE: u64 = 0x6000_0000;
/// Flash XIP window (IROM0). Maps the first 1 MiB per segment; the model maps
/// the whole backing flat, as Arduino's 4 MiB layouts read it.
pub const FLASH_XIP_BASE: u64 = 0x4020_0000;
/// Erase granule of the SPI NOR flash (`SPI_FLASH_SEC_SIZE`).
pub const FLASH_SECTOR_SIZE: usize = 4096;
