// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Data-driven factory for classic ESP32 (Xtensa LX6) peripheral models.
//!
//! Mirrors `peripherals::esp32s3::factory`: [`try_build`] maps a canonical
//! peripheral `type` string + its descriptor to a boxed model, so the LX6
//! peripheral set can be assembled from a table instead of hand-wired
//! `add_peripheral` calls in `system::xtensa::configure_xtensa_esp32`.
//!
//! UART takes an ESP-IDF interrupt source id (`ETS_UART{0,1,2}_INTR_SOURCE` =
//! 34/35/36) and an echo flag (UART0 echoes the console). The timer-group, LEDC
//! and MCPWM models take their register base, read from the descriptor.

use crate::Peripheral;
use labwired_config::PeripheralConfig;

/// Build a classic-ESP32 peripheral model for `canonical_type`, or `None` if
/// this family does not own that type (so the caller falls through).
pub fn try_build(canonical_type: &str, p_cfg: &PeripheralConfig) -> Option<Box<dyn Peripheral>> {
    use super::*;

    let base = p_cfg.base_address as u32;
    let dev: Box<dyn Peripheral> = match canonical_type {
        "esp32_uart" => {
            // UART0 echoes TX to the host console (source 34); UART1/2 are
            // capture-only (35/36).
            let echo = p_cfg
                .config
                .get("echo_stdout")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            Box::new(uart::Esp32Uart::new(echo, p_cfg.irq.unwrap_or(34)))
        }
        "esp32_spi" => Box::new(spi::Esp32Spi::new()),
        // The S2's own GP-SPI register file (neither the classic nor the S3's).
        "esp32s2_spi" => Box::new(spi_s2::Esp32s2Spi::new()),
        "esp32_sar_adc" => Box::new(sar_adc::Esp32SarAdc::new()),
        // I2C0 asserts source 49, I2C1 50 (`ETS_I2C_EXT{0,1}_INTR_SOURCE`).
        "esp32_i2c" => Box::new(i2c::Esp32I2c::with_intr_source(
            p_cfg.irq.unwrap_or(i2c::I2C0_INTR_SOURCE_ID),
        )),
        // Classic I2C design on the S2; I2C_EXT0 is source 52, I2C_EXT1 53.
        "esp32s2_i2c" => Box::new(i2c::Esp32I2c::new_esp32s2(
            p_cfg.irq.unwrap_or(i2c::ESP32S2_I2C0_INTR_SOURCE_ID),
        )),
        "esp32_gpio" | "gpio_esp32" => Box::new(gpio::Esp32Gpio::new()),
        "esp32_io_mux" => Box::new(io_mux::Esp32IoMux::new()),
        "esp32_dport" => Box::new(dport::Dport::new()),
        "esp32_sha" => Box::new(sha::Sha::new()),
        "esp32_rtc_cntl" => Box::new(rtc_cntl::RtcCntl::new()),
        // ESP32-classic is the only chip in this model that HAS a LACT timer
        // (the C3 path in generic_factory.rs deliberately does not opt in —
        // it put INT_ST/INT_CLR/RTCCALICFG2 at those offsets).
        //
        // `esp32_timg` is shared: `configs/chips/esp32c3.yaml` names the same
        // type for TIMG0/TIMG1 at 0x6001_F000/0x6002_0000. So the classic
        // main-system watchdog is opted into by BASE, not by type. The C3/C6
        // MWDT is offset-identical over 0x48..0x64 but latches in its own
        // INT_RAW_TIMERS (0x74, bit 1) and has no classic INT_RAW bit 2, so
        // handing it the classic layout would seed CONFIG0 with the classic
        // reset value and put the latch in a register the C3 does not have.
        "esp32_timg" => {
            let model = timg::Timg::new(base).with_lact();
            match base {
                0x3FF5_F000 => Box::new(model.with_classic_mwdt().with_alarms(14)),
                0x3FF6_0000 => Box::new(model.with_classic_mwdt().with_alarms(18)),
                _ => Box::new(model),
            }
        }
        "esp32_efuse" => Box::new(efuse::Efuse::new()),
        "esp32_syscon" => Box::new(syscon::Syscon::new()),
        "esp32_ledc" => Box::new(ledc::Ledc::new(base)),
        // ETS_CAN_INTR_SOURCE = 43; the shared SJA1000 model, classic variant.
        "esp32_twai" => Box::new(twai::Esp32Twai::new_esp32(
            p_cfg.irq.unwrap_or(twai::ETS_CAN_INTR_SOURCE),
        )),
        "esp32_mcpwm" => Box::new(mcpwm::Mcpwm::new(base)),
        "esp32_pcnt" => Box::new(pcnt::Esp32Pcnt::new()),
        "esp32_sdio" => Box::new(sdio_stub::HostSlc::new()),
        // RTC IO MUX + RTC GPIO (`DR_REG_RTCIO_BASE` 0x3FF4_8400), shared with
        // the GPIO model through the bus (`rebuild_rtc_io_link`).
        "esp32_rtc_io" => Box::new(crate::peripherals::esp_rtc_io::EspRtcIo::new_esp32()),
        // ETS_RMT_INTR_SOURCE = 47 on classic ESP32.
        "esp32_rmt" => Box::new(rmt::Esp32Rmt::new(p_cfg.irq.unwrap_or(47))),
        // The classic RMT design with 4 channels and moved offsets;
        // ETS_RMT_INTR_SOURCE is 50 on the S2.
        "esp32s2_rmt" => Box::new(rmt_s2::Esp32s2Rmt::new(p_cfg.irq.unwrap_or(50))),
        _ => return None,
    };
    Some(dev)
}

/// Canonical type strings this factory owns. Kept next to [`try_build`].
pub const SUPPORTED_TYPES: &[&str] = &[
    "esp32_uart",
    "esp32_spi",
    "esp32_sar_adc",
    "esp32_i2c",
    "esp32_io_mux",
    "esp32_gpio",
    "esp32_dport",
    "esp32_sha",
    "esp32_rtc_cntl",
    "esp32s2_rmt",
    "esp32s2_i2c",
    "esp32s2_spi",
    "esp32_timg",
    "esp32_efuse",
    "esp32_syscon",
    "esp32_ledc",
    "esp32_twai",
    "esp32_mcpwm",
    "esp32_pcnt",
    "esp32_sdio",
    "esp32_rtc_io",
    "esp32_rmt",
];
