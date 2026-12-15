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
pub(crate) mod sar_adc;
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

/// Erase granule of the SPI NOR flash (`SPI_FLASH_SEC_SIZE`).
pub const FLASH_SECTOR_SIZE: usize = 4096;

/// Expose the serial wire to the logic analyzer on both construction paths.
/// LX106 has no ESP32 GPIO matrix to create the UART wire at bind time.
pub(crate) fn new_uart() -> crate::peripherals::esp32::uart::Esp32Uart {
    let mut uart = crate::peripherals::esp32::uart::Esp32Uart::new(false, UART_INUM);
    uart.pad_lines_arc();
    uart
}

/// Construct an ESP8266EX peripheral from a chip YAML entry for `SystemBus::from_config`.
pub fn try_build(
    _canonical_type: &str,
    p_cfg: &labwired_config::PeripheralConfig,
) -> Option<Box<dyn crate::Peripheral>> {
    match p_cfg.r#type.to_ascii_lowercase().as_str() {
        "esp8266_dport" => Some(Box::new(sys::Esp8266Dport::new(
            sys::EdgeIntEnable::default(),
        ))),
        "esp8266_wdev" => Some(Box::new(sys::Esp8266Wdev::new())),
        "esp8266_uart" => Some(Box::new(new_uart())),
        "esp8266_spi" => Some(Box::new(spi::Esp8266Spi::new())),
        "esp8266_spi_flash" => Some(Box::new(flash::SpiFlashController::new(
            flash::new_flash_backing(4 * 1024 * 1024),
        ))),
        "esp8266_gpio" => Some(Box::new(gpio::new_pad_windows().0)),
        "esp8266_io_mux" => Some(Box::new(gpio::new_pad_windows().1)),
        "esp8266_rtc" => Some(Box::new(gpio::new_pad_windows().2)),
        "esp8266_frc_timer" => Some(Box::new(timer::Esp8266FrcTimer::new(
            sys::EdgeIntEnable::default(),
        ))),
        "esp8266_sar_adc" => Some(Box::new(sar_adc::Esp8266SarAdc::new())),
        _ => None,
    }
}
