// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266EX. Both UARTs use the existing APB UART with a shared IRQ.
//! Separate MMIO windows share the pads, interrupt gates and SPI flash.

use super::RamPeripheral;
use crate::bus::SystemBus;
use crate::cpu::XtensaLx7;
use crate::peripherals::esp8266::{flash, gpio, rom, sar_adc, spi, sys, timer};

pub const ESP8266_FLASH_SIZE: usize = 4 * 1024 * 1024;
pub const ESP8266_CPU_HZ: u64 = 80_000_000;
/// Mask ROM base (`0x4000_0000`, 64 KiB).
pub const ESP8266_ROM_BASE: u32 = 0x4000_0000;
/// Flash XIP window (IROM0). Maps the whole backing flat, as Arduino's 4 MiB layouts read it.
pub const ESP8266_FLASH_XIP_BASE: u64 = 0x4020_0000;
pub(crate) const ESP8266_SPI0_BASE: u64 = 0x6000_0200;
pub(crate) const ESP8266_GPIO_BASE: u64 = 0x6000_0300;

pub fn configure_xtensa_esp8266(bus: &mut SystemBus) -> XtensaLx7 {
    let cpu = configure_esp8266_flash(bus, flash::new_flash_backing(ESP8266_FLASH_SIZE));
    let mhz = (bus.cpu_hz / 1_000_000) as u32;
    rom::seed_data(bus, mhz, ESP8266_FLASH_SIZE).expect("ESP8266 ROM data fits internal DRAM");
    cpu
}

pub(crate) fn configure_esp8266_flash(
    bus: &mut SystemBus,
    backing: flash::FlashBacking,
) -> XtensaLx7 {
    bus.peripherals.clear();
    bus.bit_band_enabled = false;
    if bus.cpu_hz == 0 {
        bus.cpu_hz = ESP8266_CPU_HZ;
    }
    bus.irq_fabric.esp32_classic.direct_lines = true;
    for (name, addr, size) in [
        ("dram", 0x3ffe_8000, 0x18000),
        ("iram", 0x4010_0000, 0x10000),
        ("rtc_mem", 0x6000_1000, 1024),
        // CHEAT(STUB): register storage only, no watchdog expiry - real: silicon WDT resets the chip on timeout.
        ("wdt", 0x6000_0900, 256),
    ] {
        bus.add_peripheral(
            name,
            addr,
            size,
            None,
            Box::new(RamPeripheral::new(size as usize)),
        );
    }
    bus.add_peripheral(
        "sar_adc",
        0x6000_0d00,
        256,
        None,
        Box::new(sar_adc::Esp8266SarAdc::new()),
    );
    bus.add_peripheral(
        "rom",
        ESP8266_ROM_BASE.into(),
        rom::ROM_SIZE.into(),
        None,
        Box::new(rom::build_rom_bank(ESP8266_ROM_BASE)),
    );
    bus.add_peripheral(
        "flash",
        ESP8266_FLASH_XIP_BASE,
        ESP8266_FLASH_SIZE as u64,
        None,
        Box::new(flash::FlashXipWindow::new(backing.clone())),
    );
    let teie = sys::EdgeIntEnable::default();
    let (gpio, mux, rtc) = gpio::new_pad_windows();
    bus.add_peripheral(
        "dport",
        0x3ff0_0000,
        256,
        None,
        Box::new(sys::Esp8266Dport::new(teie.clone())),
    );
    bus.add_peripheral(
        "wdev",
        0x3ff2_0000,
        sys::WDEV_SIZE,
        None,
        Box::new(sys::Esp8266Wdev::new()),
    );
    for (name, addr) in [("uart0", 0x6000_0000), ("uart1", 0x6000_0f00)] {
        bus.add_peripheral(
            name,
            addr,
            256,
            None,
            Box::new(crate::peripherals::esp8266::new_uart()),
        );
    }
    bus.add_peripheral(
        "spi1",
        0x6000_0100,
        256,
        None,
        Box::new(spi::Esp8266Spi::new()),
    );
    bus.add_peripheral(
        "spi0",
        ESP8266_SPI0_BASE,
        256,
        None,
        Box::new(flash::SpiFlashController::new(backing)),
    );
    bus.add_peripheral("gpio", ESP8266_GPIO_BASE, 256, None, Box::new(gpio));
    bus.add_peripheral(
        "timer",
        0x6000_0600,
        256,
        None,
        Box::new(timer::Esp8266FrcTimer::new(teie)),
    );
    bus.add_peripheral("rtc", 0x6000_0700, 256, None, Box::new(rtc));
    bus.add_peripheral("io_mux", 0x6000_0800, 256, None, Box::new(mux));
    bus.refresh_peripheral_index();
    rom::seed_peripheral_bases(bus, ESP8266_GPIO_BASE as u32, ESP8266_SPI0_BASE as u32)
        .expect("ESP8266 ROM peripheral base cells fit internal DRAM");
    XtensaLx7::new_lx106()
}
