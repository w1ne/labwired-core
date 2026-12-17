// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

pub mod adc;
pub mod afio;
pub mod analog_comparator;
pub mod apollo4;
pub mod apollo4_adc;
pub mod arm_sp804;
pub mod armv7;
pub mod avr_adc;
pub mod avr_gpio;
pub mod ble_air;
pub mod ble_central;
pub mod bxcan;
pub mod can;
pub mod cc2538;
pub mod chip_map;
pub mod comp;
pub mod components;
pub mod crc;
pub mod crs;
pub mod dac;
pub mod dbgmcu;
pub mod declarative;
pub mod device;
pub mod dma;
pub mod dmamux;
pub mod dwt;
pub mod efm32;
pub mod efr32;
pub mod eos_s3_intr;
pub mod eos_s3_spt;
pub mod esp32;
pub mod esp32_gpio_head;
pub mod esp32c2;
pub mod esp32c3;
pub mod esp32c5;
pub mod esp32c6;
pub mod esp32c61;
pub mod esp32h2;
pub mod esp32p4;
pub mod esp32s3;
pub mod esp32s31;
pub mod esp8266;
pub(crate) mod esp_gdma;
pub mod esp_gpio_net;
pub(crate) mod esp_gpspi_net;
pub mod esp_gpspi_wire;
pub mod esp_i2c_core;
pub(crate) mod esp_i2c_net;
pub mod esp_ledc_wave;
pub mod esp_rtc_io;
pub mod esp_systimer;
pub mod esp_twai;
pub mod esp_uart;
pub mod esp_xtensa_common;
pub mod exti;
pub mod fdcan;
pub mod flash;
pub mod fmc;
pub mod ft9001_sys;
pub mod generic_factory;
pub mod gpdma;
pub mod gpio;
pub mod ieee802154_air;
pub mod stm32g0_clock;
pub mod stm32u5_hash;
pub mod stm32u5_pka;
pub mod stm32u5_saes;
// Historical timing oracle, including its former hook state; production uses GPIO schedules.
pub mod armv8m_mpu;
pub mod bkp_f1;
pub mod cortex_m7_cache;
pub mod cortex_m_fpu;
#[cfg(test)]
#[allow(dead_code)]
pub mod hc_sr04;
pub mod hsem;
pub mod i2c;
pub(crate) mod i2c_bitbus;
pub mod i2c_matrix;
pub mod i2c_temp_sensor;
pub mod i2c_waveform;
pub mod icache;
pub mod imx_ccm;
pub mod imx_iomuxc;
pub mod imxrt;
pub mod itm;
pub mod iwdg;
pub mod jpeg_baseline;
pub mod kinetis_adc16;
pub mod kinetis_rnga;
pub mod kit;
pub mod litex_control_status;
pub mod litex_spi_flash;
pub mod litex_timer;
pub mod lpc;
pub mod lptim;
pub mod mcg;
pub mod megaavr;
pub mod miv;
pub mod mpfs_i2c;
pub mod mpfs_spi;
pub mod msp430;
pub mod msp430_adc10;
pub mod msp430_port;
pub mod msp430_timer_a;
pub mod msp430_usi;
pub mod noise;
pub mod npcx_cdcg;
pub mod npcx_fiu;
pub mod npcx_gpio;
pub mod npcx_itim;
pub mod npcx_mdma;
pub mod npcx_mtc;
pub mod npcx_smbus;
pub mod npcx_spip;
pub mod npcx_twd;
pub mod nrf52;
pub mod nrf54l;
pub mod nvic;
pub mod nxp_lpadc;
pub mod pad_claims;
pub mod pad_lines;
pub mod pad_routing;
pub mod pic24_gpio;
pub mod pic32_timer;
pub mod pic32_uart;
pub mod pio;
pub mod pwr;
pub mod qingke_stk;
pub mod quadspi;
pub mod ra_adc12;
pub mod ra_agt;
pub mod ra_can;
pub mod ra_clock;
pub mod ra_dac12;
pub mod ra_gpt;
pub mod ra_icu;
pub mod ra_iic;
pub mod ra_mstp;
pub mod ra_pfs;
pub mod radio;
pub mod rcc;
pub mod rf_medium;
pub mod rng;
pub mod rp2040;
pub mod rp2040_clocks;
pub mod rp2350_bootram;
pub mod rs485;
pub mod rsim;
pub mod rtc;
pub mod rtc_f1;
pub mod rtc_v3;
pub mod rx_cmt;
pub mod rx_sysc;
pub mod s32k3;
pub mod s32k3_siul2;
pub mod sai;
pub mod sam;
pub mod sam4s;
pub mod sam_clock;
pub mod scb;
pub mod scs_debug;
pub mod sdmmc;
pub mod segger_rtt;
pub mod sifive_gpio;
pub mod simctl;
pub mod spi;
pub(crate) mod spi_bitbus;
pub mod spi_gpio;
pub mod spi_loopback;
pub mod spi_waveform;
pub mod stm32f0_adc;
pub mod stm32f4_dma;
pub mod stm32l1_adc;
pub mod stm32u5_sysmem;
pub mod stub;
pub mod syscfg;
pub mod systick;
pub mod timer;
pub mod tsc;
pub mod uart;
pub mod uart_waveform;
pub mod usb_host;
pub mod usb_otg;
pub mod virtual_ble;
pub mod wave_plan;
pub mod wch_debug_printf;
pub mod wwdg;

/// Record one CAN/CAN-FD frame into the machine's ONE bus trace.
///
/// Shared by [`fdcan::Fdcan`] (H5) and [`bxcan::BxCan`] (F1/F4) so the two
/// controller families cannot drift in how a frame is represented. They used to
/// hold a `VecDeque<FdcanTraceFrame>` each, with a hand-copied 200-entry
/// eviction rule and a private `trace_seq` — two homes for one concept, which
/// is exactly what this module's trace unification exists to end.
pub fn push_can_trace(
    trace: &crate::bus::bus_trace::BusTrace,
    bus: &str,
    direction: &'static str,
    frame: &crate::network::CanFrame,
) {
    use crate::bus::bus_trace::{BusDir, BusPayload};
    let direction = match direction {
        "tx" => BusDir::Tx,
        "rx" => BusDir::Rx,
        other => unreachable!("CAN trace direction is tx or rx, got {other:?}"),
    };
    trace.push(
        bus,
        BusPayload::Can {
            direction,
            id: frame.id,
            data: frame.data.clone(),
            extended: frame.extended,
            fd: frame.fd,
            bitrate_switch: frame.bitrate_switch,
            remote: frame.remote,
        },
    );
}

/// The frames one CAN controller recorded, projected back into the
/// [`fdcan::FdcanTraceFrame`] shape the UDS/CAN decoders already consume.
///
/// `bus` selects this controller's rows in the shared ring; `peripheral` is the
/// name stamped onto the returned rows (the caller's display id). They are
/// separate arguments because a bare controller built in a unit test has no bus
/// name yet, and must still see its own frames.
pub fn can_trace_snapshot(
    trace: &crate::bus::bus_trace::BusTrace,
    bus: &str,
    peripheral: &str,
) -> Vec<fdcan::FdcanTraceFrame> {
    use crate::bus::bus_trace::{BusDir, BusPayload};
    trace
        .snapshot()
        .into_iter()
        .filter(|e| e.bus == bus)
        .filter_map(|e| match e.payload {
            BusPayload::Can {
                direction,
                id,
                data,
                extended,
                fd,
                bitrate_switch,
                remote,
            } => Some(fdcan::FdcanTraceFrame {
                seq: e.seq,
                peripheral: peripheral.to_string(),
                direction: match direction {
                    BusDir::Tx => "tx",
                    BusDir::Rx => "rx",
                }
                .to_string(),
                id,
                data,
                extended,
                fd,
                bitrate_switch,
                remote,
            }),
            _ => None,
        })
        .collect()
}

/// Every CAN frame in a bus-trace snapshot, from every controller, in one flat
/// list — the shape the CAN/UDS instruments consume.
///
/// The browser used to build this by walking peripherals and downcasting to
/// each concrete controller type in turn, so a new CAN family was invisible
/// until someone remembered to add an arm. Reading the shared ring makes
/// membership a consequence of recording.
pub fn can_trace_snapshot_all(
    events: &[crate::bus::bus_trace::BusTraceEvent],
) -> Vec<fdcan::FdcanTraceFrame> {
    use crate::bus::bus_trace::{BusDir, BusPayload};
    events
        .iter()
        .filter_map(|e| match &e.payload {
            BusPayload::Can {
                direction,
                id,
                data,
                extended,
                fd,
                bitrate_switch,
                remote,
            } => Some(fdcan::FdcanTraceFrame {
                seq: e.seq,
                peripheral: e.bus.clone(),
                direction: match direction {
                    BusDir::Tx => "tx",
                    BusDir::Rx => "rx",
                }
                .to_string(),
                id: *id,
                data: data.clone(),
                extended: *extended,
                fd: *fd,
                bitrate_switch: *bitrate_switch,
                remote: *remote,
            }),
            _ => None,
        })
        .collect()
}

/// Notified when an LEDC (LED PWM) channel commits a new duty via the
/// `CONF1.DUTY_START` strobe (i.e. on each `ledcWrite`). Lets PWM-driven
/// actuators — a servo, an ESC, an LED dimmer — react to the live duty without
/// polling. `duty_fraction` is `duty / 2^DUTY_RES` for the channel's bound
/// timer. Chip-neutral so every ESP LEDC model can offer it.
pub trait LedcDutyObserver: Send + Sync + std::fmt::Debug {
    fn on_duty_change(&self, channel: u64, duty_fraction: f64);
}

/// Notified when an MCPWM operator commits a new compare-A (duty) value, i.e.
/// on each `mcpwm_set_duty`. Lets PWM-driven actuators react to the live duty.
/// `duty_fraction` is `compare_A / timer peak` for the operator's bound timer.
/// Chip-neutral so every ESP MCPWM model can offer it.
pub trait McpwmDutyObserver: Send + Sync + std::fmt::Debug {
    fn on_duty_change(&self, operator: u64, duty_fraction: f64);
}
