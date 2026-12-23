// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! GPIO chip select reaches STM32, classic ESP32 and ESP32-S3 SPI devices
//! (`bus/spi_cs.rs`).

use super::SystemBus;
use crate::peripherals::{
    gpio::{GpioPort, GpioRegisterLayout},
    spi::{Spi, SpiDevice, SpiRegisterLayout},
};
use crate::Bus;
use std::sync::{Arc, Mutex};

const GPIOA: u64 = 0x4001_0800;
const GPIOB: u64 = 0x4001_0C00;
const SPI1: u64 = 0x4001_3000;
// STM32F1 GPIO: CRL +0x00, CRH +0x04, BSRR +0x10.
const CRL: u64 = 0x00;
const CRH: u64 = 0x04;
const BSRR: u64 = 0x10;

type Log = Arc<Mutex<Vec<String>>>;

/// Records CS edges and every byte it is clocked, answering with its tag.
struct Probe {
    tag: &'static str,
    cs: &'static str,
    miso: u8,
    log: Log,
}

impl SpiDevice for Probe {
    fn transfer(&mut self, mosi: u8) -> u8 {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{mosi:02x}", self.tag));
        self.miso
    }
    fn cs_pin(&self) -> &str {
        self.cs
    }
    fn cs_select(&mut self) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:select", self.tag));
    }
    fn cs_release(&mut self) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:release", self.tag));
    }
}

fn bus_with_two_slaves(log: &Log) -> SystemBus {
    let mut bus = SystemBus::new();
    // `new()` pre-populates an F1 `gpioa`; start from an empty set.
    bus.peripherals.clear();
    for (name, base) in [("gpioa", GPIOA), ("gpiob", GPIOB)] {
        bus.add_peripheral(
            name,
            base,
            0x400,
            None,
            Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32F1)),
        );
    }
    bus.add_peripheral(
        "spi1",
        SPI1,
        0x400,
        None,
        Box::new(Spi::new_with_layout(SpiRegisterLayout::Stm32)),
    );
    for (tag, cs, miso) in [("a", "PA4", 0xA1), ("b", "PB12", 0xB2)] {
        bus.attach_spi_device(
            "spi1",
            Box::new(Probe {
                tag,
                cs,
                miso,
                log: log.clone(),
            }),
        )
        .unwrap();
    }
    bus
}

fn take(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().unwrap())
}

/// Clock one byte through SPI1 as a master and check what DR reads back.
///
/// The device is consulted at the DR write in both builds, so the log
/// assertions hold everywhere. The frame only completes into DR on the legacy
/// walk: under `event-scheduler` the SPI is timed by the `Machine`'s
/// scheduler, which a bare bus does not run, so the MISO check is legacy-only
/// (the STM32L151 onboarding smoke covers it end to end).
fn xfer(bus: &mut SystemBus, mosi: u8, miso: Option<u8>) {
    Bus::write_u32(bus, SPI1 + 0x0C, u32::from(mosi)).unwrap();
    if crate::cycle_clock::event_scheduler_enabled() {
        return;
    }
    for _ in 0..4096 {
        Bus::tick_peripherals(bus);
        if Bus::read_u32(bus, SPI1 + 0x08).unwrap() & 1 != 0 {
            break;
        }
    }
    let got = Bus::read_u32(bus, SPI1 + 0x0C).unwrap() as u8;
    if let Some(want) = miso {
        assert_eq!(got, want, "MISO for MOSI {mosi:#04x}");
    }
}

/// SPI1 enabled as master with both CS pins push-pull outputs idling high.
/// One frame per bus: under `event-scheduler` a second DR write would sit in
/// the TX buffer behind a frame the bare bus never completes (see [`xfer`]).
fn bus_with_cs_idle_high(log: &Log) -> SystemBus {
    let mut bus = bus_with_two_slaves(log);
    // SSM | SSI | SPE | BR=/2 | MSTR.
    Bus::write_u32(&mut bus, SPI1, 0x0344).unwrap();
    Bus::write_u32(&mut bus, GPIOA + BSRR, 1 << 4).unwrap();
    Bus::write_u32(&mut bus, GPIOB + BSRR, 1 << 12).unwrap();
    Bus::write_u32(&mut bus, GPIOA + CRL, 0x3 << 16).unwrap();
    Bus::write_u32(&mut bus, GPIOB + CRH, 0x3 << 16).unwrap();
    assert_eq!(take(log), Vec::<String>::new(), "idle-high CS is no edge");
    bus
}

#[test]
fn gpio_cs_selects_one_slave_and_delivers_its_edges() {
    // Select B only: A neither sees the byte nor drives MISO.
    let log: Log = Arc::default();
    let mut bus = bus_with_cs_idle_high(&log);
    Bus::write_u32(&mut bus, GPIOB + BSRR, 1 << (12 + 16)).unwrap();
    xfer(&mut bus, 0x5A, Some(0xB2));
    Bus::write_u32(&mut bus, GPIOB + BSRR, 1 << 12).unwrap();
    assert_eq!(take(&log), ["b:select", "b:5a", "b:release"]);

    // A only.
    let mut bus = bus_with_cs_idle_high(&log);
    Bus::write_u32(&mut bus, GPIOA + BSRR, 1 << (4 + 16)).unwrap();
    xfer(&mut bus, 0x3C, Some(0xA1));
    Bus::write_u32(&mut bus, GPIOA + BSRR, 1 << 4).unwrap();
    assert_eq!(take(&log), ["a:select", "a:3c", "a:release"]);

    // Nobody selected: no device is clocked.
    let mut bus = bus_with_cs_idle_high(&log);
    xfer(&mut bus, 0x77, None);
    assert_eq!(take(&log), Vec::<String>::new());
}

/// A CS pad that is not a GPIO output (hardware NSS in AF mode, or simply not
/// configured yet) keeps the device on the bus with no edges — the behaviour
/// every board had before CS routing.
#[test]
fn unconfigured_cs_pad_keeps_the_device_on_the_bus() {
    let log: Log = Arc::default();
    let mut bus = bus_with_two_slaves(&log);
    Bus::write_u32(&mut bus, SPI1, 0x0344).unwrap();
    // PA4 left as a reset-state input; PB12 an output driven high.
    Bus::write_u32(&mut bus, GPIOB + BSRR, 1 << 12).unwrap();
    Bus::write_u32(&mut bus, GPIOB + CRH, 0x3 << 16).unwrap();
    xfer(&mut bus, 0x11, Some(0xA1));
    assert_eq!(take(&log), ["a:11"]);

    // Leaving output mode while selected is a release.
    Bus::write_u32(&mut bus, GPIOB + BSRR, 1 << (12 + 16)).unwrap();
    Bus::write_u32(&mut bus, GPIOB + CRH, 0x4 << 16).unwrap();
    assert_eq!(take(&log), ["b:select", "b:release"]);
}

// Classic ESP32: GPIO block at 0x3FF4_4000, VSPI (SPI3) at 0x3FF6_5000.
const ESP32_GPIO: u64 = 0x3FF4_4000;
const ESP32_VSPI: u64 = 0x3FF6_5000;
// GPIO_OUT_W1TS / W1TC, GPIO_ENABLE_W1TS (ESP32 TRM, GPIO register summary).
const ESP32_OUT_W1TS: u64 = 0x08;
const ESP32_OUT_W1TC: u64 = 0x0C;
const ESP32_ENABLE_W1TS: u64 = 0x24;

fn esp32_bus_with_two_slaves(log: &Log) -> SystemBus {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.add_peripheral(
        "gpio",
        ESP32_GPIO,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32::gpio::Esp32Gpio::new()),
    );
    bus.add_peripheral(
        "spi3",
        ESP32_VSPI,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32::spi::Esp32Spi::new()),
    );
    for (tag, cs, miso) in [("a", "GPIO5", 0xA1), ("b", "GPIO17", 0xB2)] {
        bus.attach_spi_device(
            "spi3",
            Box::new(Probe {
                tag,
                cs,
                miso,
                log: log.clone(),
            }),
        )
        .unwrap();
    }
    bus
}

/// One full-duplex byte through the classic USR transaction; returns W0.
fn esp32_xfer(bus: &mut SystemBus, mosi: u8) -> u8 {
    // SPI_USER: USR_MOSI | USR_MISO; MOSI_DLEN = 7; W0 = byte; CMD.USR.
    Bus::write_u32(bus, ESP32_VSPI + 0x1C, (1 << 27) | (1 << 28)).unwrap();
    Bus::write_u32(bus, ESP32_VSPI + 0x28, 7).unwrap();
    Bus::write_u32(bus, ESP32_VSPI + 0x80, u32::from(mosi)).unwrap();
    Bus::write_u32(bus, ESP32_VSPI, 1 << 18).unwrap();
    Bus::read_u32(bus, ESP32_VSPI + 0x80).unwrap() as u8
}

#[test]
fn esp32_gpio_cs_selects_one_slave_on_vspi() {
    let log: Log = Arc::default();
    let mut bus = esp32_bus_with_two_slaves(&log);
    // Both CS pads plain GPIO outputs idling high (FUNCn_OUT_SEL resets to
    // the GPIO_OUT signal).
    let cs = (1 << 5) | (1 << 17);
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TS, cs).unwrap();
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_ENABLE_W1TS, cs).unwrap();
    assert_eq!(take(&log), Vec::<String>::new(), "idle-high CS is no edge");

    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TC, 1 << 17).unwrap();
    assert_eq!(esp32_xfer(&mut bus, 0x5A), 0xB2);
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TS, 1 << 17).unwrap();
    assert_eq!(take(&log), ["b:select", "b:5a", "b:release"]);

    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TC, 1 << 5).unwrap();
    assert_eq!(esp32_xfer(&mut bus, 0x3C), 0xA1);
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TS, 1 << 5).unwrap();
    assert_eq!(take(&log), ["a:select", "a:3c", "a:release"]);

    // Nobody selected: no device is clocked and MISO reads 0.
    assert_eq!(esp32_xfer(&mut bus, 0x77), 0x00);
    assert_eq!(take(&log), Vec::<String>::new());
}

/// A CS pad that is not a GPIO output keeps the device on the bus with no
/// edges, the classic ESP32 behaviour before CS routing.
#[test]
fn esp32_unconfigured_cs_pad_keeps_the_device_on_the_bus() {
    let log: Log = Arc::default();
    let mut bus = esp32_bus_with_two_slaves(&log);
    // GPIO17 an output driven high; GPIO5 left a reset-state input.
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_OUT_W1TS, 1 << 17).unwrap();
    Bus::write_u32(&mut bus, ESP32_GPIO + ESP32_ENABLE_W1TS, 1 << 17).unwrap();
    assert_eq!(esp32_xfer(&mut bus, 0x11), 0xA1);
    assert_eq!(take(&log), ["a:11"]);
}

// ESP32-S3: GPIO block at 0x6000_4000, GP-SPI2 (FSPI) at 0x6002_4000. The
// GPIO_OUT_W1TS / W1TC / ENABLE_W1TS offsets match the classic ESP32.
const ESP32S3_GPIO: u64 = 0x6000_4000;
const ESP32S3_SPI2: u64 = 0x6002_4000;

fn esp32s3_bus_with_two_slaves(log: &Log) -> SystemBus {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    // The chip's `low_mmio` catch-all spans the GPIO block and registers
    // first; the CS read must still reach `gpio`.
    bus.add_peripheral(
        "low_mmio",
        0x6000_0000,
        0x10_0000,
        None,
        Box::new(crate::peripherals::stub::StubPeripheral::new(0)),
    );
    bus.add_peripheral(
        "gpio",
        ESP32S3_GPIO,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32s3::gpio::Esp32s3Gpio::new()),
    );
    bus.add_peripheral(
        "spi2",
        ESP32S3_SPI2,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32s3::gpspi::Esp32s3Spi::new(21)),
    );
    for (tag, cs, miso) in [("a", "GPIO10", 0xA1), ("b", "GPIO17", 0xB2)] {
        bus.attach_spi_device(
            "spi2",
            Box::new(Probe {
                tag,
                cs,
                miso,
                log: log.clone(),
            }),
        )
        .unwrap();
    }
    bus
}

/// One full-duplex byte through a CPU (W-buffer) transaction; returns W0.
fn esp32s3_xfer(bus: &mut SystemBus, mosi: u8) -> u8 {
    // SPI_MS_DLEN = 7; W0 = byte; CMD.USR (bit 24).
    Bus::write_u32(bus, ESP32S3_SPI2 + 0x1C, 7).unwrap();
    Bus::write_u32(bus, ESP32S3_SPI2 + 0x98, u32::from(mosi)).unwrap();
    Bus::write_u32(bus, ESP32S3_SPI2, 1 << 24).unwrap();
    Bus::read_u32(bus, ESP32S3_SPI2 + 0x98).unwrap() as u8
}

#[test]
fn esp32s3_gpio_cs_selects_one_slave_on_spi2() {
    let log: Log = Arc::default();
    let mut bus = esp32s3_bus_with_two_slaves(&log);
    let cs = (1 << 10) | (1 << 17);
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TS, cs).unwrap();
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_ENABLE_W1TS, cs).unwrap();
    assert_eq!(take(&log), Vec::<String>::new(), "idle-high CS is no edge");

    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TC, 1 << 17).unwrap();
    assert_eq!(esp32s3_xfer(&mut bus, 0x5A), 0xB2);
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TS, 1 << 17).unwrap();
    assert_eq!(take(&log), ["b:select", "b:5a", "b:release"]);

    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TC, 1 << 10).unwrap();
    assert_eq!(esp32s3_xfer(&mut bus, 0x3C), 0xA1);
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TS, 1 << 10).unwrap();
    assert_eq!(take(&log), ["a:select", "a:3c", "a:release"]);

    // Nobody selected: no device is clocked and MISO floats high.
    assert_eq!(esp32s3_xfer(&mut bus, 0x77), 0xFF);
    assert_eq!(take(&log), Vec::<String>::new());
}

/// A CS pad that is not a GPIO output keeps the device on the bus with no
/// edges, the ESP32-S3 behaviour before CS routing.
#[test]
fn esp32s3_unconfigured_cs_pad_keeps_the_device_on_the_bus() {
    let log: Log = Arc::default();
    let mut bus = esp32s3_bus_with_two_slaves(&log);
    // GPIO17 an output driven high; GPIO10 left a reset-state input.
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_OUT_W1TS, 1 << 17).unwrap();
    Bus::write_u32(&mut bus, ESP32S3_GPIO + ESP32_ENABLE_W1TS, 1 << 17).unwrap();
    assert_eq!(esp32s3_xfer(&mut bus, 0x11), 0xA1);
    assert_eq!(take(&log), ["a:11"]);
}

// ESP32-C3: GPIO block at 0x6000_4000, GP-SPI2 (FSPI) at 0x6002_4000. The
// GPIO_OUT_W1TS / W1TC / ENABLE_W1TS offsets match the classic ESP32 and S3.
const ESP32C3_GPIO: u64 = 0x6000_4000;
const ESP32C3_SPI2: u64 = 0x6002_4000;

fn esp32c3_bus_with_two_slaves(log: &Log) -> SystemBus {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.add_peripheral(
        "gpio",
        ESP32C3_GPIO,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32c3::gpio::Esp32c3Gpio::new()),
    );
    bus.add_peripheral(
        "spi2",
        ESP32C3_SPI2,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32c3::spi::Esp32c3Spi::new(19)),
    );
    for (tag, cs, miso) in [("a", "GPIO5", 0xA1), ("b", "GPIO7", 0xB2)] {
        bus.attach_spi_device(
            "spi2",
            Box::new(Probe {
                tag,
                cs,
                miso,
                log: log.clone(),
            }),
        )
        .unwrap();
    }
    bus
}

/// One full-duplex byte through a CPU (W-buffer) transaction; returns W0.
fn esp32c3_xfer(bus: &mut SystemBus, mosi: u8) -> u8 {
    // SPI_MS_DLEN = 7; W0 = byte; CMD.USR (bit 24).
    Bus::write_u32(bus, ESP32C3_SPI2 + 0x1C, 7).unwrap();
    Bus::write_u32(bus, ESP32C3_SPI2 + 0x98, u32::from(mosi)).unwrap();
    Bus::write_u32(bus, ESP32C3_SPI2, 1 << 24).unwrap();
    Bus::read_u32(bus, ESP32C3_SPI2 + 0x98).unwrap() as u8
}

#[test]
fn esp32c3_gpio_cs_selects_one_slave_on_spi2() {
    let log: Log = Arc::default();
    let mut bus = esp32c3_bus_with_two_slaves(&log);
    let cs = (1 << 5) | (1 << 7);
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TS, cs).unwrap();
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_ENABLE_W1TS, cs).unwrap();
    assert_eq!(take(&log), Vec::<String>::new(), "idle-high CS is no edge");

    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TC, 1 << 7).unwrap();
    assert_eq!(esp32c3_xfer(&mut bus, 0x5A), 0xB2);
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TS, 1 << 7).unwrap();
    assert_eq!(take(&log), ["b:select", "b:5a", "b:release"]);

    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TC, 1 << 5).unwrap();
    assert_eq!(esp32c3_xfer(&mut bus, 0x3C), 0xA1);
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TS, 1 << 5).unwrap();
    assert_eq!(take(&log), ["a:select", "a:3c", "a:release"]);

    // Nobody selected: no device is clocked and MISO floats high.
    assert_eq!(esp32c3_xfer(&mut bus, 0x77), 0xFF);
    assert_eq!(take(&log), Vec::<String>::new());
}

/// A CS pad that is not a GPIO output keeps the device on the bus with no
/// edges, the ESP32-C3 behaviour before CS routing.
#[test]
fn esp32c3_unconfigured_cs_pad_keeps_the_device_on_the_bus() {
    let log: Log = Arc::default();
    let mut bus = esp32c3_bus_with_two_slaves(&log);
    // GPIO7 an output driven high; GPIO5 left a reset-state input.
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_OUT_W1TS, 1 << 7).unwrap();
    Bus::write_u32(&mut bus, ESP32C3_GPIO + ESP32_ENABLE_W1TS, 1 << 7).unwrap();
    assert_eq!(esp32c3_xfer(&mut bus, 0x11), 0xA1);
    assert_eq!(take(&log), ["a:11"]);
}

/// RP2040/RP2350 firmware (`digitalWrite`) drives CSn as a plain SIO GPIO.
/// Its rising edge must end the device's frame, and a deselected device must
/// not be clocked. Before the PL022 routed GPIO CS the probe never saw
/// `select`/`release`, so a declarative part (ADXL345) kept auto-incrementing
/// its register address across frames.
#[test]
fn rp2040_sio_cs_edges_frame_pl022_devices() {
    use crate::peripherals::rp2040::{sio::Rp2040Sio, spi::Rp2040Spi};
    const SIO: u64 = 0xD000_0000;
    const SPI0: u64 = 0x4003_C000;
    const CS: u32 = 1 << 17;
    let log: Log = Arc::default();
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.pin_map.insert("GP17".into(), ("sio".into(), 17));
    bus.add_peripheral("sio", SIO, 0x1000, None, Box::new(Rp2040Sio::new()));
    bus.add_peripheral("spi0", SPI0, 0x1000, None, Box::new(Rp2040Spi::new()));
    bus.attach_spi_device(
        "spi0",
        Box::new(Probe {
            tag: "imu",
            cs: "GP17",
            miso: 0xE5,
            log: log.clone(),
        }),
    )
    .unwrap();
    let w = |bus: &mut SystemBus, addr: u64, v: u32| Bus::write_u32(bus, addr, v).unwrap();
    w(&mut bus, SIO + 0x14, CS); // GPIO_OUT_SET: idle high
    w(&mut bus, SIO + 0x24, CS); // GPIO_OE_SET
    w(&mut bus, SPI0 + 0x04, 0x2); // SSPCR1.SSE
    take(&log);
    for _ in 0..2 {
        w(&mut bus, SIO + 0x18, CS); // CS low
        w(&mut bus, SPI0 + 0x08, 0x80);
        w(&mut bus, SIO + 0x14, CS); // CS high
    }
    w(&mut bus, SPI0 + 0x08, 0x42); // deselected: nobody is clocked
    assert_eq!(
        take(&log),
        [
            "imu:select",
            "imu:80",
            "imu:release",
            "imu:select",
            "imu:80",
            "imu:release"
        ]
    );
}
